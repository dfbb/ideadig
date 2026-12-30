import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "./ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const libDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const { createReadingFlowSession, findLatestAvailableDate } = await import(
  pathToFileURL(path.join(libDir, "readingFlowSession.ts")).href
);

function makeItem(id, overrides = {}) {
  return {
    id,
    title: `Title ${id}`,
    translated_title: null,
    summary_md: "",
    recommend_reason: null,
    raw_text: `Body for ${id}`,
    translated_text: null,
    full_text_fetched: false,
    can_translate: true,
    platform: "rss",
    source_id: `src-${id}`,
    source_title: `Source ${id}`,
    author: `Author ${id}`,
    canonical_url: `https://example.com/${id}`,
    published_at: "2026-12-30T00:00:00Z",
    fetched_at: "2026-12-30T00:00:00Z",
    feed_date: "2026-12-30",
    read_state: "unread",
    vote_state: null,
    bookmarked_in_app: false,
    is_bookmark: false,
    effective_read: false,
    in_pool: true,
    profile_id: "tech",
    rank_score: 0.8,
    score_info_gain: 0.7,
    info_gain_score_10: 7,
    cluster_related: [],
    dwell_secs: 0,
    scroll_progress: 0,
    ...overrides,
  };
}

function createFakePorts(overrides = {}) {
  let clock = 1_000;
  let active = true;
  const calls = {
    listFeed: [],
    getFeedItemDetail: [],
    submitFeedback: [],
    recordReadingProgress: [],
    recordFeedExposure: [],
    hydrateItem: [],
    translateItem: [],
    loadComments: [],
    addBlockRule: [],
    removeBlockRule: [],
  };

  const ports = {
    listFeed: async (filter) => {
      calls.listFeed.push(filter);
      return [];
    },
    getFeedItemDetail: async (req) => {
      calls.getFeedItemDetail.push(req);
      return makeItem(req.item_id);
    },
    submitFeedback: async (req) => {
      calls.submitFeedback.push(req);
      return {
        item_id: req.item_id,
        read_state: req.action === "click" ? "read" : req.action === "clear_vote" ? "read" : req.action,
        vote_state:
          req.action === "like" ||
          req.action === "dislike" ||
          req.action === "not_interested" ||
          req.action === "disagree"
            ? req.action
            : null,
        bookmarked_in_app: req.action === "bookmark",
        effective_read: false,
        pool_order: [],
        model_updated: false,
        dwell_secs: 0,
        scroll_progress: 0,
      };
    },
    recordReadingProgress: async (req) => {
      calls.recordReadingProgress.push(req);
      return {
        item_id: req.item_id,
        read_state: "read",
        vote_state: null,
        bookmarked_in_app: false,
        effective_read: true,
        pool_order: [],
        model_updated: true,
        dwell_secs: req.dwell_secs,
        scroll_progress: req.scroll_progress,
      };
    },
    recordFeedExposure: async (req) => {
      calls.recordFeedExposure.push(req);
      return { recorded: true };
    },
    hydrateItem: async (req) => {
      calls.hydrateItem.push(req);
      return {
        item_id: req.item_id,
        full_text: `Hydrated ${req.item_id}`,
        full_text_fetched: true,
        can_translate: true,
        translated_title: `译文 ${req.item_id}`,
        translated_text: `正文 ${req.item_id}`,
      };
    },
    translateItem: async (req) => {
      calls.translateItem.push(req);
      return {
        item_id: req.item_id,
        full_text: `Body for ${req.item_id}`,
        full_text_fetched: true,
        translated_title: `翻译标题 ${req.item_id}`,
        translated_text: `翻译正文 ${req.item_id}`,
      };
    },
    loadComments: async (req) => {
      calls.loadComments.push(req);
      return [{ id: "c1", author: "bob", body: "nice", created_at: "2026-12-30T01:00:00Z" }];
    },
    addBlockRule: async (req) => {
      calls.addBlockRule.push(req);
      return { id: `rule-${calls.addBlockRule.length}`, kind: req.kind, value: req.value, label: req.label };
    },
    removeBlockRule: async (id) => {
      calls.removeBlockRule.push(id);
      return true;
    },
    now: () => clock,
    getTodayLocalDate: () => "2026-12-30",
    shiftLocalDate: (date, deltaDays) => {
      const [y, m, d] = date.split("-").map(Number);
      const dt = new Date(Date.UTC(y, m - 1, d + deltaDays));
      return dt.toISOString().slice(0, 10);
    },
    isPageActive: () => active,
    ...overrides,
  };

  return {
    ports,
    calls,
    advanceClock(ms) {
      clock += ms;
    },
    setActive(next) {
      active = next;
    },
  };
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test("switchScope blocks on new scope while same-scope refresh stays silent and reopen adopts fresh order", async () => {
  const initialRows = [makeItem("a"), makeItem("b")];
  const reorderedRows = [makeItem("b"), makeItem("a")];
  let listCalls = 0;
  const loadingStates = [];
  const nextRefresh = deferred();

  const { ports } = createFakePorts({
    listFeed: async () => {
      listCalls += 1;
      if (listCalls === 1) return initialRows;
      if (listCalls === 2) return nextRefresh.promise;
      return reorderedRows;
    },
  });

  const session = createReadingFlowSession(ports);
  session.subscribe(() => loadingStates.push(session.getSnapshot().loading));

  await session.switchScope({
    feedDate: "2026-12-30",
    tab: "recommended",
    recScope: "today",
    query: "",
  });
  assert.equal(loadingStates[0], true);
  assert.deepEqual(session.getSnapshot().items.map((i) => i.id), ["a", "b"]);
  assert.equal(session.getSnapshot().selectedId, "a");

  // Same-scope silent refresh preserves existing order and never flips loading=true.
  loadingStates.length = 0;
  const silentPromise = session.refresh({ silent: true, adoptFreshOrder: false });
  assert.equal(session.getSnapshot().loading, false);
  nextRefresh.resolve(reorderedRows);
  await silentPromise;
  assert.equal(loadingStates.includes(true), false);
  assert.deepEqual(session.getSnapshot().items.map((i) => i.id), ["a", "b"]);

  // Reopen recommended with adoptFreshOrder=true adopts backend order.
  await session.refresh({ silent: true, adoptFreshOrder: true });
  assert.deepEqual(session.getSnapshot().items.map((i) => i.id), ["b", "a"]);
  session.dispose();
});

test("selectItem, markAllRead, submitVote with note, hydrate(parseArxivPdf), and translate sync itemPatches atomically", async () => {
  const { ports, calls } = createFakePorts({
    listFeed: async () => [makeItem("a"), makeItem("b"), makeItem("c")],
  });
  const session = createReadingFlowSession(ports);

  await session.switchScope({
    feedDate: "2026-12-30",
    tab: "recommended",
    recScope: "today",
    query: "",
  });

  await session.selectItem("a", { markRead: true });
  assert.equal(session.getSnapshot().itemPatches.a.read_state, "read");
  assert.equal(calls.submitFeedback[0].item_id, "a");
  assert.equal(calls.submitFeedback[0].action, "click");
  assert.equal(session.getSnapshot().detail.id, "a");

  const voteRes = await session.submitVote("a", "disagree", "Premise ignores base rate");
  assert.equal(voteRes.ok, true);
  assert.deepEqual(calls.submitFeedback[1], {
    item_id: "a",
    action: "disagree",
    note: "Premise ignores base rate",
  });
  assert.equal(session.getSnapshot().detail.vote_state, "disagree");
  assert.equal(session.getSnapshot().itemPatches.a.read_state, "disagree");

  const hydrateRes = await session.hydrate("a", true);
  assert.equal(hydrateRes.ok, true);
  assert.deepEqual(calls.hydrateItem[0], { item_id: "a", parse_arxiv_pdf: true });
  assert.equal(session.getSnapshot().detail.raw_text, "Hydrated a");
  assert.equal(session.getSnapshot().itemPatches.a.translated_title, "译文 a");

  const translateRes = await session.translate("a");
  assert.equal(translateRes.ok, true);
  assert.deepEqual(calls.translateItem[0], { item_id: "a" });
  assert.equal(session.getSnapshot().detail.translated_text, "翻译正文 a");
  assert.equal(session.getSnapshot().itemPatches.a.translated_title, "翻译标题 a");

  await session.markAllRead(["b", "c"]);
  assert.equal(session.getSnapshot().itemPatches.b.read_state, "read");
  assert.equal(session.getSnapshot().itemPatches.c.read_state, "read");
  assert.equal(session.getSnapshot().items.find((i) => i.id === "b").read_state, "read");
  assert.equal(session.getSnapshot().items.find((i) => i.id === "c").read_state, "read");
  session.dispose();
});

test("out-of-order concurrent feedback ignores stale pool_order and preserves newer item state", async () => {
  const firstDef = deferred();
  const secondDef = deferred();
  let fbCount = 0;

  const { ports } = createFakePorts({
    listFeed: async () => [makeItem("a"), makeItem("b"), makeItem("c")],
    submitFeedback: async () => {
      fbCount += 1;
      return fbCount === 1 ? firstDef.promise : secondDef.promise;
    },
  });

  const session = createReadingFlowSession(ports);
  await session.switchScope({
    feedDate: "2026-12-30",
    tab: "recommended",
    recScope: "today",
    query: "",
  });

  // Fire feedback #1 on "a", then feedback #2 on "b" BEFORE #1 resolves.
  const p1 = session.submitVote("a", "like");
  const p2 = session.submitVote("b", "dislike");

  // Feedback #2 resolves first with newer authoritative state.
  secondDef.resolve({
    item_id: "b",
    read_state: "dislike",
    vote_state: "dislike",
    bookmarked_in_app: false,
    effective_read: false,
    pool_order: [makeItem("a"), makeItem("c"), makeItem("b", { read_state: "dislike", vote_state: "dislike" })],
    model_updated: true,
    dwell_secs: 0,
    scroll_progress: 0,
  });
  await p2;
  assert.equal(session.getSnapshot().itemPatches.b.read_state, "dislike");

  // Stale feedback #1 resolves later with an obsolete pool_order containing a new row "stale-x".
  firstDef.resolve({
    item_id: "a",
    read_state: "like",
    vote_state: "like",
    bookmarked_in_app: false,
    effective_read: false,
    pool_order: [makeItem("stale-x"), makeItem("a", { read_state: "like", vote_state: "like" })],
    model_updated: false,
    dwell_secs: 0,
    scroll_progress: 0,
  });
  await p1;

  // Stale pool_order must NOT overwrite items (no "stale-x"), while item "a" & "b" keep their own states.
  assert.equal(session.getSnapshot().items.some((i) => i.id === "stale-x"), false);
  assert.equal(session.getSnapshot().itemPatches.b.read_state, "dislike");
  assert.equal(session.getSnapshot().itemPatches.a.read_state, "like");
  session.dispose();
});

test("ReadingTracker counts dwell only while active and reports on scroll >= 0.6 or dispose flush", async () => {
  const fake = createFakePorts({
    listFeed: async () => [makeItem("r1", { raw_text: "中".repeat(667) })],
  });
  const session = createReadingFlowSession(fake.ports);
  await session.switchScope({
    feedDate: "2026-12-30",
    tab: "recommended",
    recScope: "today",
    query: "",
  });

  await session.selectItem("r1", { markRead: false });

  // Active 10s then inactive 120s -> only 10s dwell accumulated, no threshold report yet.
  fake.advanceClock(10_000);
  session.tick();
  fake.setActive(false);
  session.onVisibilityOrFocusChange();
  fake.advanceClock(120_000);
  session.tick();
  assert.equal(fake.calls.recordReadingProgress.length, 0);

  // Resume active and scroll to 60% -> immediate effective-read report with 10s dwell.
  fake.setActive(true);
  session.onVisibilityOrFocusChange();
  session.onScroll(350, 250, 1000);
  await Promise.resolve();
  assert.equal(fake.calls.recordReadingProgress.length, 1);
  assert.equal(fake.calls.recordReadingProgress[0].dwell_secs, 10);
  assert.equal(fake.calls.recordReadingProgress[0].scroll_progress, 0.6);

  // Further active reading flushed on dispose().
  fake.advanceClock(5_000);
  session.dispose();
  await Promise.resolve();
  assert.equal(fake.calls.recordReadingProgress.length, 2);
  assert.equal(fake.calls.recordReadingProgress[1].dwell_secs, 15);
});

test("consumeFocusRequest fetches missing item detail, prepends it, and selects it", async () => {
  const consumed = [];
  const { ports, calls } = createFakePorts({
    listFeed: async () => [makeItem("a")],
  });
  const session = createReadingFlowSession(ports, {
    onConsumeFocusRequest: (seq) => consumed.push(seq),
  });

  await session.switchScope({
    feedDate: "2026-12-30",
    tab: "recommended",
    recScope: "today",
    query: "",
  });

  await session.consumeFocusRequest({
    seq: 42,
    item_id: "missing-99",
    platform: "rss",
    target_tab: "recommended",
    feed_date: "2026-12-30",
  });

  assert.deepEqual(consumed, [42]);
  assert.equal(session.getSnapshot().items[0].id, "missing-99");
  assert.equal(session.getSnapshot().selectedId, "missing-99");
  assert.equal(session.getSnapshot().detail.id, "missing-99");
  assert.equal(calls.getFeedItemDetail.some((r) => r.item_id === "missing-99"), true);
  session.dispose();
});

test("findLatestAvailableDate looks back up to 7 days, ignores errors, and stops on first hit", async () => {
  const probed = [];
  const found = await findLatestAvailableDate(
    "2026-12-30",
    async (date) => {
      probed.push(date);
      if (date === "2026-12-28") throw new Error("transient sqlite busy");
      return date === "2026-12-27";
    },
    7
  );
  assert.equal(found, "2026-12-27");
  assert.deepEqual(probed, ["2026-12-29", "2026-12-28", "2026-12-27"]);

  const allProbed = [];
  const none = await findLatestAvailableDate(
    "2026-12-30",
    async (date) => {
      allProbed.push(date);
      return false;
    },
    7
  );
  assert.equal(none, null);
  assert.equal(allProbed.length, 7);
  assert.equal(allProbed[6], "2026-12-23");
});

test("blockSource and blockTopic support undo and refresh with fresh order", async () => {
  const blockedItem = makeItem("b1", { source_id: "src-bad", source_title: "Bad Feed" });
  const { ports, calls } = createFakePorts({
    listFeed: async (filter) => {
      calls.listFeed.push(filter);
      return [blockedItem];
    },
    getFeedItemDetail: async (req) => (req.item_id === "b1" ? blockedItem : makeItem(req.item_id)),
  });
  const session = createReadingFlowSession(ports);
  await session.switchScope({
    feedDate: "2026-12-30",
    tab: "recommended",
    recScope: "today",
    query: "",
  });

  const blockRes = await session.blockSource("b1");
  assert.equal(blockRes.ok, true);
  assert.deepEqual(calls.addBlockRule[0], { kind: "source", value: "src-bad", label: "Bad Feed" });
  const listCallsBeforeUndo = calls.listFeed.length;

  const undoRes = await blockRes.value.undo();
  assert.equal(undoRes.ok, true);
  assert.deepEqual(calls.removeBlockRule, ["rule-1"]);
  assert.equal(calls.listFeed.length, listCallsBeforeUndo + 1);

  const topicRes = await session.blockTopic("b1", "crypto");
  assert.equal(topicRes.ok, true);
  assert.deepEqual(calls.addBlockRule[1], { kind: "topic", value: "crypto", label: "crypto" });
  session.dispose();
});

test("re-subscribing after dispose() restarts ReadingTracker for the still-open article across Activity hide/show", async () => {
  const article = makeItem("r1", { raw_text: "中".repeat(667) });
  const fake = createFakePorts({
    listFeed: async () => [article],
    getFeedItemDetail: async () => article,
  });
  const session = createReadingFlowSession(fake.ports);
  const unsub1 = session.subscribe(() => {});
  await session.switchScope({
    feedDate: "2026-12-30",
    tab: "recommended",
    recScope: "today",
    query: "",
  });
  await session.selectItem("r1", { markRead: false });

  // Simulate Activity mode="hidden"
  unsub1();
  session.dispose();
  assert.equal(fake.calls.recordReadingProgress.length, 0);

  // Simulate Activity mode="visible" + DailyList silent refresh (skips fetchDetail when selectedId === detail.id)
  const unsub2 = session.subscribe(() => {});
  await session.refresh({ silent: true, adoptFreshOrder: true });

  fake.advanceClock(30_000);
  session.onScroll(350, 250, 1000);
  session.tick();
  await Promise.resolve();

  assert.equal(fake.calls.recordReadingProgress.length, 1);
  assert.equal(fake.calls.recordReadingProgress[0].item_id, "r1");
  assert.equal(fake.calls.recordReadingProgress[0].dwell_secs, 30);
  assert.equal(fake.calls.recordReadingProgress[0].scroll_progress, 0.6);

  unsub2();
  session.dispose();
});
