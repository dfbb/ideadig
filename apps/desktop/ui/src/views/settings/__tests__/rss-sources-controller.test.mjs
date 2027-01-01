import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const settingsDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const {
  groupTags,
  deleteActionOf,
  overrideSelectionOf,
  dimensionLabelKey,
  tagLabelKey,
  createRssSourcesController,
} = await import(pathToFileURL(path.join(settingsDir, "rssSourcesController.ts")).href);

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeSource(overrides = {}) {
  return {
    id: "s-1",
    title: "Source 1",
    xml_url: "https://example.com/rss.xml",
    tags: [],
    status: "silent",
    reason: "default_silent",
    matched_tags: [],
    is_builtin: true,
    is_user_uploaded: false,
    profile_route: null,
    last_sync_at: null,
    last_error: null,
    ...overrides,
  };
}

test("pure helpers: groupTags orders 9 dimensions and splits on first slash only", () => {
  const grouped = groupTags([
    { tag: "未知维度/foo", total: 1, effect: "neutral" },
    { tag: "自定义/合集/精选入门包", total: 2, effect: "neutral" },
    { tag: "来源/用户上传", total: 3, effect: "neutral" },
    { tag: "语言/中文", total: 4, effect: "neutral" },
    { tag: "类型/文章", total: 5, effect: "neutral" },
    { tag: "平台/YouTube", total: 6, effect: "neutral" },
    { tag: "主题/人工智能", total: 7, effect: "enabled" },
    { tag: "优先级/高优先级", total: 8, effect: "neutral" },
    { tag: "合集/精选入门包", total: 9, effect: "enabled" },
    { tag: "无斜杠标签", total: 1, effect: "neutral" },
  ]);

  assert.deepEqual(
    grouped.map((g) => g.dimension),
    ["合集", "优先级", "主题", "平台", "类型", "语言", "来源", "自定义", "其他"]
  );
  assert.deepEqual(
    grouped.find((g) => g.dimension === "自定义")?.tags.map((t) => t.tag),
    ["自定义/合集/精选入门包"]
  );
  assert.deepEqual(
    grouped.find((g) => g.dimension === "其他")?.tags.map((t) => t.tag),
    ["未知维度/foo", "无斜杠标签"]
  );
  assert.deepEqual(groupTags([]), []);
});

test("pure helpers: dimensionLabelKey maps 9 dimensions and tagLabelKey maps 25 known tags", () => {
  const dims = [
    ["合集", "settingsSub.rss.dim.bundle"],
    ["优先级", "settingsSub.rss.dim.priority"],
    ["主题", "settingsSub.rss.dim.topic"],
    ["平台", "settingsSub.rss.dim.platform"],
    ["类型", "settingsSub.rss.dim.type"],
    ["语言", "settingsSub.rss.dim.language"],
    ["来源", "settingsSub.rss.dim.origin"],
    ["自定义", "settingsSub.rss.dim.custom"],
    ["其他", "settingsSub.rss.dim.other"],
  ];
  for (const [raw, key] of dims) {
    assert.equal(dimensionLabelKey(raw), key);
  }
  assert.equal(dimensionLabelKey("未知"), null);

  const tags = [
    ["合集/精选入门包", "settingsSub.rss.tag.bundleStarter"],
    ["优先级/高优先级", "settingsSub.rss.tag.priorityHigh"],
    ["优先级/中优先级", "settingsSub.rss.tag.priorityMedium"],
    ["优先级/普通优先级", "settingsSub.rss.tag.priorityNormal"],
    ["主题/人工智能", "settingsSub.rss.tag.topicAi"],
    ["主题/编程技术", "settingsSub.rss.tag.topicProgramming"],
    ["主题/产品设计", "settingsSub.rss.tag.topicProductDesign"],
    ["主题/商业科技", "settingsSub.rss.tag.topicBusinessTech"],
    ["主题/财经经济", "settingsSub.rss.tag.topicFinance"],
    ["主题/效率成长", "settingsSub.rss.tag.topicProductivity"],
    ["主题/媒体资讯", "settingsSub.rss.tag.topicNews"],
    ["主题/生活文化", "settingsSub.rss.tag.topicCulture"],
    ["主题/体育", "settingsSub.rss.tag.topicSports"],
    ["平台/网站与独立播客", "settingsSub.rss.tag.platformWeb"],
    ["平台/微信公众号", "settingsSub.rss.tag.platformWechat"],
    ["平台/X / Twitter", "settingsSub.rss.tag.platformX"],
    ["平台/YouTube", "settingsSub.rss.tag.platformYoutube"],
    ["平台/B 站", "settingsSub.rss.tag.platformBilibili"],
    ["平台/小宇宙", "settingsSub.rss.tag.platformXiaoyuzhou"],
    ["类型/文章", "settingsSub.rss.tag.typeArticles"],
    ["类型/播客", "settingsSub.rss.tag.typePodcasts"],
    ["类型/视频", "settingsSub.rss.tag.typeVideos"],
    ["语言/中文", "settingsSub.rss.tag.langZh"],
    ["语言/英文", "settingsSub.rss.tag.langEn"],
    ["来源/用户上传", "settingsSub.rss.tag.originUserUploaded"],
  ];
  assert.equal(tags.length, 25);
  for (const [raw, key] of tags) {
    assert.equal(tagLabelKey(raw), key);
  }
  assert.equal(tagLabelKey("主题/未定义新标签"), null);
  assert.equal(tagLabelKey("自定义/我的合集"), null);
});

test("pure helpers: deleteActionOf and overrideSelectionOf cover all states", () => {
  assert.equal(deleteActionOf(makeSource({ is_builtin: true, is_user_uploaded: false })), null);
  assert.equal(deleteActionOf(makeSource({ is_builtin: true, is_user_uploaded: true })), "revert");
  assert.equal(deleteActionOf(makeSource({ is_builtin: false, is_user_uploaded: true })), "delete");
  assert.equal(deleteActionOf(makeSource({ is_builtin: false, is_user_uploaded: false })), "delete");

  assert.equal(overrideSelectionOf("single_block"), "block");
  assert.equal(overrideSelectionOf("single_allow"), "allow");
  assert.equal(overrideSelectionOf("blocked_tag"), "follow");
  assert.equal(overrideSelectionOf("enabled_tag"), "follow");
  assert.equal(overrideSelectionOf("default_silent"), "follow");
  assert.equal(overrideSelectionOf("upload_allow"), null);
});

function makeOverview(overrides = {}) {
  return {
    total: 60,
    enabled: 20,
    blocked: 5,
    silent: 35,
    user_uploaded: 2,
    tags: [{ tag: "来源/用户上传", total: 2, effect: "neutral" }],
    ...overrides,
  };
}

function makePage(total, items = [makeSource()]) {
  return { total, items };
}

function makePorts(overrides = {}) {
  const calls = { overview: 0, list: [], mutations: [] };
  const ports = {
    getOverview: async () => {
      calls.overview += 1;
      return makeOverview();
    },
    listSources: async (req) => {
      calls.list.push(req);
      return makePage(60);
    },
    setTagRule: async (req) => {
      calls.mutations.push(["setTagRule", req]);
    },
    setOverride: async (req) => {
      calls.mutations.push(["setOverride", req]);
      return { affected: 1 };
    },
    setRoute: async (id, route) => {
      calls.mutations.push(["setRoute", id, route]);
    },
    deleteSource: async (id) => {
      calls.mutations.push(["deleteSource", id]);
      return { outcome: "deleted" };
    },
    importOpml: async (req) => {
      calls.mutations.push(["importOpml", req]);
      return {
        added: 1,
        merged: 0,
        already_uploaded: 0,
        invalid: 0,
        auto_allowed: 1,
        still_blocked: 0,
        silent: 0,
        total_sources: 61,
      };
    },
    ...overrides,
  };
  return { ports, calls };
}

test("controller: filter changes reset pageIndex to 0 with limit 50 and debounce cancels on clear/reload", async () => {
  const { ports, calls } = makePorts();
  const ctrl = createRssSourcesController(ports, { searchDebounceMs: 30 });
  await ctrl.load();
  await ctrl.setPage(1);
  assert.equal(ctrl.getSnapshot().pageIndex, 1);
  assert.deepEqual(calls.list.at(-1), {
    filter: { query: null, tags: [], status: null },
    offset: 50,
    limit: 50,
  });

  await ctrl.toggleTag("主题/人工智能");
  assert.equal(ctrl.getSnapshot().pageIndex, 0);
  assert.deepEqual(calls.list.at(-1), {
    filter: { query: null, tags: ["主题/人工智能"], status: null },
    offset: 0,
    limit: 50,
  });

  await ctrl.setPage(1);
  await ctrl.setStatus("enabled");
  assert.equal(ctrl.getSnapshot().pageIndex, 0);
  assert.deepEqual(calls.list.at(-1), {
    filter: { query: null, tags: ["主题/人工智能"], status: "enabled" },
    offset: 0,
    limit: 50,
  });

  // Debounced query fires once after delay and resets pageIndex to 0
  await ctrl.setPage(1);
  const beforeQuery = calls.list.length;
  ctrl.setQuery("h");
  ctrl.setQuery("hn");
  assert.equal(calls.list.length, beforeQuery);
  assert.equal(ctrl.getSnapshot().pageIndex, 0);
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(calls.list.length, beforeQuery + 1);
  assert.deepEqual(calls.list.at(-1), {
    filter: { query: "hn", tags: ["主题/人工智能"], status: "enabled" },
    offset: 0,
    limit: 50,
  });

  // clearFilters cancels pending debounce so stale query never fires
  ctrl.setQuery("stale");
  await ctrl.clearFilters();
  const afterClear = calls.list.length;
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(calls.list.length, afterClear);
  assert.deepEqual(calls.list.at(-1), {
    filter: { query: null, tags: [], status: null },
    offset: 0,
    limit: 50,
  });
  ctrl.dispose();
});

test("controller: discards stale out-of-order listSources responses", async () => {
  const first = createDeferred();
  const second = createDeferred();
  let listIdx = 0;
  const { ports } = makePorts({
    listSources: () => {
      listIdx += 1;
      return listIdx === 1 ? first.promise : second.promise;
    },
  });
  const ctrl = createRssSourcesController(ports);

  const p1 = ctrl.setStatus("silent");
  const p2 = ctrl.setStatus("blocked");

  second.resolve(makePage(1, [makeSource({ id: "fresh", status: "blocked" })]));
  await p2;
  first.resolve(makePage(10, [makeSource({ id: "stale", status: "silent" })]));
  await p1;

  assert.equal(ctrl.getSnapshot().page?.total, 1);
  assert.equal(ctrl.getSnapshot().page?.items[0].id, "fresh");
  ctrl.dispose();
});

test("controller: serializes mutations and reloads overview + current page on success", async () => {
  const order = [];
  const firstWrite = createDeferred();
  const { ports, calls } = makePorts({
    setTagRule: async () => {
      order.push("tag:start");
      await firstWrite.promise;
      order.push("tag:end");
    },
    setRoute: async () => {
      order.push("route:start");
      order.push("route:end");
    },
  });
  const ctrl = createRssSourcesController(ports);
  await ctrl.load();
  calls.overview = 0;
  calls.list.length = 0;

  const p1 = ctrl.setTagRule({ tag: "主题/人工智能", effect: "enabled" });
  const p2 = ctrl.setRoute("s-1", "tech-news");
  assert.equal(ctrl.getSnapshot().mutating, true);
  await Promise.resolve();
  assert.deepEqual(order, ["tag:start"]);

  firstWrite.resolve();
  const [ok1, ok2] = await Promise.all([p1, p2]);
  assert.equal(ok1, true);
  assert.equal(ok2, true);
  assert.equal(ctrl.getSnapshot().mutating, false);
  assert.deepEqual(order, ["tag:start", "tag:end", "route:start", "route:end"]);
  assert.equal(calls.overview, 2);
  assert.equal(calls.list.length, 2);
  ctrl.dispose();
});

test("controller: clamps empty page back to last non-empty page after mutation reload", async () => {
  let total = 51;
  const { ports, calls } = makePorts({
    getOverview: async () => makeOverview({ total }),
    listSources: async (req) => {
      calls.list.push(req);
      const items = req.offset >= total ? [] : [makeSource({ id: `row-${req.offset}` })];
      return makePage(total, items);
    },
    deleteSource: async () => {
      total = 50;
      return { outcome: "deleted" };
    },
  });
  const ctrl = createRssSourcesController(ports);
  await ctrl.load();
  await ctrl.setPage(1);
  assert.equal(ctrl.getSnapshot().pageIndex, 1);

  const res = await ctrl.deleteSource("row-50");
  assert.deepEqual(res, { outcome: "deleted" });
  assert.equal(ctrl.getSnapshot().pageIndex, 0);
  assert.equal(ctrl.getSnapshot().page?.items[0].id, "row-0");
  assert.equal(calls.list.at(-1)?.offset, 0);
  ctrl.dispose();
});

test("controller: preserves data on mutation error and reloads on failed bulk filter override", async () => {
  let serverOverview = makeOverview({ total: 60 });
  let serverPage = makePage(60, [makeSource({ id: "keep-me" })]);
  const { ports, calls } = makePorts({
    getOverview: async () => {
      calls.overview += 1;
      return serverOverview;
    },
    listSources: async (req) => {
      calls.list.push(req);
      return serverPage;
    },
    setTagRule: async () => {
      throw new Error("tag write failed");
    },
    setOverride: async () => {
      serverOverview = makeOverview({ total: 42 });
      serverPage = makePage(42, [makeSource({ id: "refreshed" })]);
      throw new Error("expected_count mismatch");
    },
  });
  const ctrl = createRssSourcesController(ports);
  await ctrl.load();

  // Single mutation error preserves existing data without reload
  calls.overview = 0;
  calls.list.length = 0;
  const tagOk = await ctrl.setTagRule({ tag: "主题/人工智能", effect: "blocked" });
  assert.equal(tagOk, false);
  assert.match(ctrl.getSnapshot().error ?? "", /tag write failed/);
  assert.equal(ctrl.getSnapshot().page?.items[0].id, "keep-me");
  assert.equal(calls.overview, 0);
  assert.equal(calls.list.length, 0);

  // Failed bulk filter override reloads overview + page and preserves error message
  const bulkRes = await ctrl.setOverride({
    target: { filter: { filter: { query: null, tags: [], status: null }, expected_count: 60 } },
    action: "block",
  });
  assert.equal(bulkRes, null);
  assert.match(ctrl.getSnapshot().error ?? "", /expected_count mismatch/);
  assert.equal(calls.overview, 1);
  assert.equal(calls.list.length, 1);
  assert.equal(ctrl.getSnapshot().overview?.total, 42);
  assert.equal(ctrl.getSnapshot().page?.items[0].id, "refreshed");
  ctrl.dispose();
});

test("controller: recovers cleanly when re-subscribed after dispose()", async () => {
  const { ports, calls } = makePorts();
  const ctrl = createRssSourcesController(ports, { searchDebounceMs: 20 });
  const unsub1 = ctrl.subscribe(() => {});
  await ctrl.load();
  ctrl.setQuery("ignored-after-dispose");
  unsub1();
  ctrl.dispose();
  const callsAfterDispose = calls.list.length;
  await new Promise((r) => setTimeout(r, 40));
  assert.equal(calls.list.length, callsAfterDispose);

  let notified = 0;
  const unsub2 = ctrl.subscribe(() => {
    notified += 1;
  });
  await ctrl.load();
  assert.ok(notified > 0);
  assert.equal(calls.list.length, callsAfterDispose + 1);
  unsub2();
  ctrl.dispose();
});

test("controller (S9): resets pageIndex to 0 when mutation reload empties filtered set (total === 0)", async () => {
  let total = 60;
  const { ports } = makePorts({
    getOverview: async () => makeOverview({ total }),
    listSources: async (req) => makePage(total, total === 0 ? [] : [makeSource({ id: `p-${req.offset}` })]),
    setOverride: async () => {
      total = 0;
      return { affected: 60 };
    },
  });
  const ctrl = createRssSourcesController(ports);
  await ctrl.load();
  await ctrl.setPage(2);
  assert.equal(ctrl.getSnapshot().pageIndex, 2);

  await ctrl.setOverride({
    target: { filter: { filter: { query: null, tags: [], status: "silent" }, expected_count: 60 } },
    action: "block",
  });
  assert.equal(ctrl.getSnapshot().page?.total, 0);
  assert.equal(ctrl.getSnapshot().pageIndex, 0);
  ctrl.dispose();
});

test("controller (S7): reports loading=true immediately during setQuery debounce until page resolves", async () => {
  const deferred = createDeferred();
  let callCount = 0;
  const { ports } = makePorts({
    listSources: () => {
      callCount += 1;
      return callCount === 1 ? Promise.resolve(makePage(60)) : deferred.promise;
    },
  });
  const ctrl = createRssSourcesController(ports, { searchDebounceMs: 25 });
  await ctrl.load();
  assert.equal(ctrl.getSnapshot().loading, false);

  ctrl.setQuery("ai");
  assert.equal(ctrl.getSnapshot().loading, true);
  await new Promise((r) => setTimeout(r, 40));
  assert.equal(ctrl.getSnapshot().loading, true);

  deferred.resolve(makePage(2));
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(ctrl.getSnapshot().loading, false);
  assert.equal(ctrl.getSnapshot().page?.total, 2);
  ctrl.dispose();
});

test("controller (S8): preserves sibling fetchOverview error when fetchPage succeeds in reloadAll", async () => {
  const { ports } = makePorts({
    getOverview: async () => {
      throw new Error("overview down");
    },
    listSources: async () => makePage(5),
  });
  const ctrl = createRssSourcesController(ports);
  await ctrl.load();
  assert.match(ctrl.getSnapshot().error ?? "", /overview down/);
  assert.equal(ctrl.getSnapshot().page?.total, 5);
  ctrl.dispose();
});
