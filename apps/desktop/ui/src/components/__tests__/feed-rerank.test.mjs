import assert from "node:assert/strict";
import fs from "node:fs";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const componentsDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const logic = await import(pathToFileURL(path.join(componentsDir, "feedRerankLogic.ts")).href);

test("Slice 1: authoritative pool_order replaces stale list order and computes scroll anchor delta", () => {
  const prev = [
    { id: "a", read_state: "unread", score: 0.9 },
    { id: "b", read_state: "unread", score: 0.8 },
    { id: "c", read_state: "unread", score: 0.7 },
  ];
  const authoritativePoolOrder = [
    { id: "c", read_state: "unread", score: 0.95 },
    { id: "a", read_state: "like", score: 0.9 },
    { id: "b", read_state: "unread", score: 0.6 },
  ];

  // Must strictly follow backend authoritative order instead of locking prev order.
  const next = logic.applyAuthoritativePoolOrder(prev, authoritativePoolOrder);
  assert.deepEqual(
    next.map((item) => item.id),
    ["c", "a", "b"],
  );
  assert.equal(next[1].read_state, "like");
  // Empty pool_order keeps current list untouched (no accidental wipe on null/empty fallback).
  assert.deepEqual(
    logic.applyAuthoritativePoolOrder(prev, []).map((item) => item.id),
    ["a", "b", "c"],
  );

  // Active reading session preserves existing item order, updates states in place, and appends new items.
  const incomingWithNew = [
    { id: "c", read_state: "unread", score: 0.95 },
    { id: "d", read_state: "unread", score: 0.92 },
    { id: "a", read_state: "read", score: 0.9 },
    { id: "b", read_state: "unread", score: 0.6 },
  ];
  const preserved = logic.mergeFeedListPreservingOrder(prev, incomingWithNew, {
    pruneMissing: false,
    appendNew: true,
  });
  assert.deepEqual(
    preserved.map((item) => item.id),
    ["a", "b", "c", "d"],
  );
  assert.equal(preserved[0].read_state, "read");

  // Fresh open (empty current list) adopts backend authoritative order directly.
  assert.deepEqual(
    logic.mergeFeedListPreservingOrder([], incomingWithNew, { pruneMissing: true, appendNew: true }).map((item) => item.id),
    ["c", "d", "a", "b"],
  );

  // pruneMissing drops blocked/removed items while preserving remaining order and appending new items.
  const afterBlock = logic.mergeFeedListPreservingOrder(
    prev,
    [
      { id: "c", read_state: "unread", score: 0.95 },
      { id: "e", read_state: "unread", score: 0.85 },
      { id: "a", read_state: "read", score: 0.9 },
    ],
    { pruneMissing: true, appendNew: true },
  );
  assert.deepEqual(
    afterBlock.map((item) => item.id),
    ["a", "c", "e"],
  );
  assert.deepEqual(
    logic.mergeFeedListPreservingOrder(prev, [], { pruneMissing: true }),
    [],
  );
  assert.deepEqual(
    logic.mergeFeedListPreservingOrder(prev, [], { pruneMissing: false }).map((item) => item.id),
    ["a", "b", "c"],
  );

  // If focused row shifted down by 72px (from top=120 to top=192), scrollTop increases by 72.
  assert.equal(logic.computeAnchorScrollTop(200, 120, 192), 272);
  // If focused row shifted up past top of container, clamp scrollTop at 0.
  assert.equal(logic.computeAnchorScrollTop(30, 120, 40), 0);
  // Missing rect measurements leave scrollTop unchanged.
  assert.equal(logic.computeAnchorScrollTop(200, null, 192), 200);
  assert.equal(logic.computeAnchorScrollTop(200, 120, null), 200);

  // Vote toggle/switch semantics.
  assert.equal(logic.resolveVoteAction(null, "like"), "like");
  assert.equal(logic.resolveVoteAction("like", "like"), "clear_vote");
  assert.equal(logic.resolveVoteAction("like", "dislike"), "dislike");
  assert.equal(logic.resolveVoteAction("disagree", "not_interested"), "not_interested");
  assert.equal(logic.resolveVoteAction("not_interested", "not_interested"), "clear_vote");

  // GLOSSARY labels only (no legacy 赞同/没用/agreed/useless).
  assert.deepEqual(logic.formatFeedbackLabel("like"), { text: "已点赞", tone: "success" });
  assert.deepEqual(logic.formatFeedbackLabel("dislike"), { text: "已点踩", tone: "muted" });
  assert.deepEqual(logic.formatFeedbackLabel("not_interested"), { text: "不感兴趣", tone: "danger" });
  assert.deepEqual(logic.formatFeedbackLabel("disagree"), { text: "已反对", tone: "warning" });
  assert.deepEqual(logic.formatFeedbackLabel("read"), { text: "已读", tone: "muted" });
  assert.equal(logic.formatFeedbackLabel("unread"), null);
});

test("Slice 2: ExposureTracker requires 1s continuous stay, dedupes daily per item, and retries on failure", async () => {
  const scheduled = new Map();
  let nextTimerId = 1;
  const fakeTimers = {
    setTimeout(fn, ms) {
      const id = nextTimerId++;
      scheduled.set(id, { fn, ms });
      return id;
    },
    clearTimeout(id) {
      scheduled.delete(id);
    },
  };
  const flushAll = async () => {
    const entries = Array.from(scheduled.entries());
    scheduled.clear();
    for (const [, entry] of entries) {
      entry.fn();
    }
    await Promise.resolve();
    await Promise.resolve();
  };

  let shouldFail = false;
  const events = [];
  const tracker = new logic.ExposureTracker(
    async (itemId, date, visibleSecs) => {
      events.push({ itemId, date, visibleSecs });
      if (shouldFail) throw new Error("network");
    },
    fakeTimers,
  );

  // Brief stay (< 1s): enter then leave cancels the pending timer.
  tracker.setVisible("2026-12-25", "a1", true);
  assert.equal(scheduled.size, 1);
  assert.equal(Array.from(scheduled.values())[0].ms, 1000);
  tracker.setVisible("2026-12-25", "a1", false);
  assert.equal(scheduled.size, 0);
  await flushAll();
  assert.equal(events.length, 0);

  // Continuous 1s stay fires once and dedupes subsequent views on the same day.
  tracker.setVisible("2026-12-25", "a1", true);
  await flushAll();
  assert.deepEqual(events, [{ itemId: "a1", date: "2026-12-25", visibleSecs: 1 }]);
  tracker.setVisible("2026-12-25", "a1", false);
  tracker.setVisible("2026-12-25", "a1", true);
  assert.equal(scheduled.size, 0);

  // Next day allows one exposure again for the same article.
  tracker.setVisible("2026-12-26", "a1", true);
  await flushAll();
  assert.equal(events.length, 2);
  assert.equal(events[1].date, "2026-12-26");

  // Failed exposure clears local dedupe key so next visible stay retries cleanly.
  shouldFail = true;
  tracker.setVisible("2026-12-26", "a2", true);
  await flushAll();
  assert.equal(events.length, 3);
  shouldFail = false;
  tracker.setVisible("2026-12-26", "a2", true);
  await flushAll();
  assert.equal(events.length, 4);
  assert.equal(events[3].itemId, "a2");

  // dispose cancels any pending timers without firing.
  tracker.setVisible("2026-12-26", "a3", true);
  assert.equal(scheduled.size, 1);
  tracker.dispose();
  assert.equal(scheduled.size, 0);
});

test("Slice 3: ReadingTracker counts only focused+visible dwell, tracks max scroll_progress [0,1], and reports on threshold or flush", () => {
  // Short article (< 50s est) floors at 15s threshold; long article scales by 0.3.
  assert.equal(logic.computeEffectiveReadThreshold(20), 15);
  assert.equal(logic.computeEffectiveReadThreshold(120), 36);
  assert.equal(logic.estimateReadingSecs("short"), 15);
  assert.ok(logic.estimateReadingSecs("中".repeat(667)) >= 99);

  // Start hidden/unfocused -> idle time away MUST NOT count.
  const tracker = new logic.ReadingTracker(100, 1000, false);
  assert.equal(tracker.tick(61_000, false), null);
  assert.equal(tracker.snapshot().dwellSecs, 0);
  assert.equal(tracker.flush(61_000), null);

  // Focus + visible for 10s, then blur for 5 minutes -> only 10s counted.
  tracker.setActive(true, 61_000);
  assert.equal(tracker.tick(71_000, true), null);
  assert.equal(tracker.snapshot().dwellSecs, 10);
  tracker.setActive(false, 71_000);
  assert.equal(tracker.tick(371_000, false), null);
  assert.equal(tracker.snapshot().dwellSecs, 10);

  // Non-scrollable content stays at 0 progress rather than faking instant 100% scroll.
  assert.equal(tracker.updateScroll(0, 500, 500, 371_000), null);
  assert.equal(tracker.snapshot().scrollProgress, 0);

  // Scroll to 45% (below 0.60) -> max updates, no threshold report yet.
  assert.equal(tracker.updateScroll(200, 250, 1000, 372_000), null);
  assert.equal(tracker.snapshot().scrollProgress, 0.45);
  // Scrolling back up never decreases max scroll_progress.
  assert.equal(tracker.updateScroll(0, 250, 1000, 373_000), null);
  assert.equal(tracker.snapshot().scrollProgress, 0.45);

  // Scroll to 60% crosses EFFECTIVE_READ_SCROLL_THRESHOLD -> emits report immediately.
  const scrollReport = tracker.updateScroll(350, 250, 1000, 374_000);
  assert.deepEqual(scrollReport, {
    dwell_secs: 10,
    scroll_progress: 0.6,
    estimated_read_secs: 100,
    window_focused: true,
    page_visible: true,
  });

  // Subsequent resume adds active dwell and flush emits the new delta once.
  tracker.setActive(true, 380_000);
  assert.equal(tracker.tick(402_000, true), null);
  const flushed = tracker.flush(402_000);
  assert.deepEqual(flushed, {
    dwell_secs: 32,
    scroll_progress: 0.6,
    estimated_read_secs: 100,
    window_focused: true,
    page_visible: true,
  });
  // Second flush with no new progress returns null.
  assert.equal(tracker.flush(402_000), null);

  // Separate duration-threshold case: 15s floor on short text triggers without scrolling.
  const shortTracker = new logic.ReadingTracker(20, 0, true);
  assert.equal(shortTracker.tick(14_999, true), null);
  const dwellReport = shortTracker.tick(15_000, true);
  assert.deepEqual(dwellReport, {
    dwell_secs: 15,
    scroll_progress: 0,
    estimated_read_secs: 20,
    window_focused: true,
    page_visible: true,
  });
});

test("Slice 4: filter log stage overview maps 7 pipeline stages and 2 bookmark stages", () => {
  const pipelineOverview = logic.buildFilterStageOverview("rss", [
    { stage: "dedupe_cluster", outcome: "passed" },
    { stage: "vector_prefilter", outcome: "passed" },
    { stage: "understand_score", outcome: "passed" },
    { stage: "coarse_rank", outcome: "filtered" },
  ]);
  assert.equal(pipelineOverview.length, 7);
  assert.deepEqual(
    pipelineOverview.map((s) => s.stage),
    [
      "dedupe_cluster",
      "vector_prefilter",
      "understand_score",
      "coarse_rank",
      "llm_rerank",
      "select_quota_mmr",
      "deep_analysis",
    ],
  );
  assert.equal(pipelineOverview[3].outcome, "filtered");
  assert.equal(pipelineOverview[4].outcome, null);
  assert.equal(logic.getFilterStageLabel("understand_score"), "理解与评分");
  assert.equal(logic.getFilterStageLabel("select_quota_mmr"), "筛选、配额与 MMR");

  const bookmarkOverview = logic.buildFilterStageOverview("bookmarks", [
    { stage: "bookmark_ingest", outcome: "passed" },
    { stage: "bookmark_positive_sample", outcome: "passed" },
  ]);
  assert.equal(bookmarkOverview.length, 2);
  assert.deepEqual(
    bookmarkOverview.map((s) => s.stage),
    ["bookmark_ingest", "bookmark_positive_sample"],
  );
  assert.equal(bookmarkOverview[1].label, "正样本注入");
});

test("Slice 5: background feed refreshes never flicker already-loaded article or re-trigger list fetch on parent re-render", () => {
  // Blocking list loading is ONLY true when entering a new (date/tab/query) scope.
  assert.equal(logic.shouldShowBlockingListLoading(null, "2026-12-28\0recommended\0"), true);
  assert.equal(
    logic.shouldShowBlockingListLoading("2026-12-28\0recommended\0", "2026-12-28\0recommended\0"),
    false,
  );
  assert.equal(
    logic.shouldShowBlockingListLoading("2026-12-28\0recommended\0", "2026-12-27\0recommended\0"),
    true,
  );

  // Reader never dims (opacity 0.65) or tears down ReadingTracker while an article is already loaded.
  assert.equal(
    logic.shouldShowReaderLoading({ listLoading: true, selectedId: "a1", hasLoadedItem: true }),
    false,
  );
  // Switching to a newly selected article before its detail arrives DOES show reader loading.
  assert.equal(
    logic.shouldShowReaderLoading({ listLoading: false, selectedId: "a2", hasLoadedItem: false }),
    true,
  );
  // Initial empty list load shows reader loading.
  assert.equal(
    logic.shouldShowReaderLoading({ listLoading: true, selectedId: undefined, hasLoadedItem: false }),
    true,
  );
  // Idle empty state does not show loading.
  assert.equal(
    logic.shouldShowReaderLoading({ listLoading: false, selectedId: undefined, hasLoadedItem: false }),
    false,
  );

  // Regression guard: FeedView/DailyList must not put unstable callback props in listFeed effect deps,
  // and App must not defeat memo(FeedView) with inline arrow props.
  const uiSrcDir = path.resolve(componentsDir, "..");
  const feedViewSrc = fs.readFileSync(path.join(uiSrcDir, "views", "FeedView.tsx"), "utf8");
  const dailyListSrc = fs.readFileSync(path.join(uiSrcDir, "components", "DailyList.tsx"), "utf8");
  const appSrc = fs.readFileSync(path.join(uiSrcDir, "App.tsx"), "utf8");

  assert.equal(
    /onAutoFallback=\{\(\s*fromDate\s*,\s*toDate\s*\)\s*=>/.test(feedViewSrc),
    false,
    "FeedView must pass a stable useCallback for onAutoFallback instead of an inline arrow",
  );
  const listFeedBlock = dailyListSrc.slice(
    dailyListSrc.indexOf("listFeed("),
    dailyListSrc.indexOf("const handlePoolOrder"),
  );
  const depsMatch = listFeedBlock.match(/},\s*\[([^\]]+)\]\);/);
  assert.ok(depsMatch, "DailyList listFeed useEffect must have an explicit dependency array");
  assert.equal(
    /\bonAutoFallback\b|\bonChangeFeedDate\b/.test(depsMatch[1]),
    false,
    "DailyList listFeed effect deps must not include callback props (onAutoFallback / onChangeFeedDate)",
  );
  const feedViewJsx = appSrc.slice(appSrc.indexOf("<FeedView"), appSrc.indexOf("</Activity>", appSrc.indexOf("<FeedView")));
  assert.equal(
    /onConsumeFocusRequest=\{\(/.test(feedViewJsx),
    false,
    "App must not pass an inline arrow for onConsumeFocusRequest (defeats memo(FeedView))",
  );
  assert.equal(
    /onTriggerSync=\{\(\)\s*=>/.test(feedViewJsx),
    false,
    "App must not pass an inline arrow for onTriggerSync (defeats memo(FeedView))",
  );
});

test("Slice 6: pure reader helpers accept custom TranslateFn while defaulting to zh-CN", () => {
  const dict = {
    "reader.rerank.feedback.like": "Liked",
    "reader.rerank.feedback.dislike": "Disliked",
    "reader.rerank.feedback.not_interested": "Not interested",
    "reader.rerank.feedback.disagree": "Disagreed",
    "reader.rerank.feedback.read": "Read",
    "shell.pipeline.stage.understand_score": "Understand & Score",
    "shell.pipeline.stage.select_quota_mmr": "Select, Quota & MMR",
    "shell.pipeline.stage.bookmark_positive_sample": "Positive Sample Injection",
  };
  const customT = (key) => dict[key] ?? key;

  assert.deepEqual(logic.formatFeedbackLabel("like", customT), { text: "Liked", tone: "success" });
  assert.deepEqual(logic.formatFeedbackLabel("disagree", customT), { text: "Disagreed", tone: "warning" });
  assert.equal(logic.formatFeedbackLabel("unread", customT), null);
  assert.equal(logic.feedbackToneColor("success"), "var(--success)");
  assert.equal(logic.feedbackToneColor("warning"), "var(--warning)");
  assert.equal(logic.feedbackToneColor("danger"), "var(--danger)");
  assert.equal(logic.feedbackToneColor("muted"), "var(--ink-muted)");

  assert.equal(logic.getFilterStageLabel("understand_score", undefined, customT), "Understand & Score");
  assert.equal(logic.getFilterStageLabel("select_quota_mmr", "fallback", customT), "Select, Quota & MMR");
  assert.equal(logic.getFilterStageLabel("legacy_stage", "Legacy Label", customT), "Legacy Label");

  const bmOverview = logic.buildFilterStageOverview(
    "bookmarks",
    [{ stage: "bookmark_positive_sample", outcome: "passed" }],
    customT,
  );
  assert.equal(bmOverview[1].label, "Positive Sample Injection");
});
