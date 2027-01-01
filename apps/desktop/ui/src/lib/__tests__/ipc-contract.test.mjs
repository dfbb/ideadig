import assert from "node:assert/strict";
import fs from "node:fs";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "./ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const libDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const ipc = await import(pathToFileURL(path.join(libDir, "ipc.ts")).href);

function withTauriMock(fn) {
  const calls = [];
  const prevWindow = globalThis.window;
  const mockWindow = {
    __TAURI_INTERNALS__: {
      invoke: async (cmd, args) => {
        calls.push({ cmd, args });
        return { mocked: cmd };
      },
      transformCallback: () => 1,
      unregisterCallback: () => {},
    },
  };
  globalThis.window = mockWindow;
  return Promise.resolve()
    .then(() => fn(calls))
    .finally(() => {
      if (prevWindow === undefined) delete globalThis.window;
      else globalThis.window = prevWindow;
    });
}

test("Slice 1: ipc dispatches getAppStatus, recordWidgetClick, and all 14 new commands directly to bindings command names in Tauri runtime", async () => {
  await withTauriMock(async (calls) => {
    await ipc.getAppStatus();
    await ipc.recordFeedExposure({ item_id: "a1", visible_secs: 2.5, date: "2026-12-25" });
    await ipc.recordWidgetClick("a1");
    await ipc.recordReadingProgress({
      item_id: "a1",
      dwell_secs: 20,
      scroll_progress: 0.7,
      estimated_read_secs: 60,
      window_focused: true,
      page_visible: true,
    });
    await ipc.listBlockRules("source");
    await ipc.addBlockRule({ kind: "topic", value: "crypto", label: "Crypto" });
    await ipc.removeBlockRule("rule-1");
    await ipc.listPersonaVersions(30);
    await ipc.diffPersonaVersions(1, 2);
    await ipc.rollbackPersonaVersion(1);
    await ipc.listProfileRuleVersions("tech-news", 10);
    await ipc.diffProfileRuleVersions("tech-news", 1, 2);
    await ipc.rollbackProfileRuleVersion("tech-news", 1);
    await ipc.triggerPersonaEvolution();
    await ipc.getRecommenderEffectiveness("2026-12-25");

    assert.deepEqual(calls, [
      { cmd: "get_app_status", args: {} },
      {
        cmd: "record_feed_exposure",
        args: { req: { item_id: "a1", visible_secs: 2.5, date: "2026-12-25" } },
      },
      { cmd: "record_widget_click", args: { item_id: "a1" } },
      {
        cmd: "record_reading_progress",
        args: {
          req: {
            item_id: "a1",
            dwell_secs: 20,
            scroll_progress: 0.7,
            estimated_read_secs: 60,
            window_focused: true,
            page_visible: true,
          },
        },
      },
      { cmd: "list_block_rules", args: { kind: "source" } },
      {
        cmd: "add_block_rule",
        args: { req: { kind: "topic", value: "crypto", label: "Crypto" } },
      },
      { cmd: "remove_block_rule", args: { id: "rule-1" } },
      { cmd: "list_persona_versions", args: { limit: 30 } },
      { cmd: "diff_persona_versions", args: { from_version: 1, to_version: 2 } },
      { cmd: "rollback_persona_version", args: { version: 1 } },
      {
        cmd: "list_profile_rule_versions",
        args: { profile_id: "tech-news", limit: 10 },
      },
      {
        cmd: "diff_profile_rule_versions",
        args: { profile_id: "tech-news", from_version: 1, to_version: 2 },
      },
      {
        cmd: "rollback_profile_rule_version",
        args: { profile_id: "tech-news", version: 1 },
      },
      { cmd: "trigger_persona_evolution", args: {} },
      { cmd: "get_recommender_effectiveness", args: { end_date: "2026-12-25" } },
    ]);
  });
});

const { createPreviewAdapter } = await import(
  pathToFileURL(path.join(libDir, "previewAdapter.ts")).href
);

function collectKeys(obj, prefix = "", out = []) {
  if (!obj || typeof obj !== "object") return out;
  if (Array.isArray(obj)) {
    obj.forEach((v, i) => collectKeys(v, `${prefix}[${i}]`, out));
    return out;
  }
  for (const [k, v] of Object.entries(obj)) {
    const p = prefix ? `${prefix}.${k}` : k;
    out.push(p);
    collectKeys(v, p, out);
  }
  return out;
}

test("Slice 2: previewAdapter enforces pool membership invariance, 5 feedbacks, widget isolation, effective-read gate, exposure dedupe, and block rules", async () => {
  const events = [];
  const adapter = createPreviewAdapter((event, payload) => events.push({ event, payload }));

  const initialPool = await adapter.listFeed({ tab: "recommended" });
  assert.equal(initialPool.length, 3);
  assert.ok(initialPool.every((item) => item.in_pool && !item.is_bookmark));
  const initialIds = initialPool.map((i) => i.id).sort();

  const bookmarksOnly = await adapter.listFeed({ tab: "bookmarks" });
  assert.equal(bookmarksOnly.length, 1);
  assert.equal(bookmarksOnly[0].is_bookmark, true);

  const highGain = await adapter.listFeed({ tab: "high_gain" });
  assert.ok(highGain.every((i) => (i.score_info_gain ?? 0) >= 0.75));

  // Widget click isolates widget_clicked from main-window read_state.
  const firstClick = await adapter.recordWidgetClick("feed-2");
  const secondClick = await adapter.recordWidgetClick("feed-2");
  assert.equal(firstClick, true);
  assert.equal(secondClick, false);
  const feed2AfterWidget = await adapter.getFeedItemDetail({ item_id: "feed-2" });
  assert.equal(feed2AfterWidget.widget_clicked, true);
  assert.equal(feed2AfterWidget.read_state, "unread");
  assert.equal(events.filter((e) => e.event === "gui_feed_read_state").length, 0);

  // Exposure requires >= 1s visible and deduplicates per day/item.
  assert.equal(
    (await adapter.recordFeedExposure({ item_id: "feed-1", visible_secs: 0.5, date: "2026-12-25" }))
      .recorded,
    false
  );
  assert.equal(
    (await adapter.recordFeedExposure({ item_id: "feed-1", visible_secs: 1.2, date: "2026-12-25" }))
      .recorded,
    true
  );
  assert.equal(
    (await adapter.recordFeedExposure({ item_id: "feed-1", visible_secs: 2.0, date: "2026-12-25" }))
      .recorded,
    false
  );

  // Effective read requires focused+visible AND dwell >= max(15, est*0.3) or scroll >= 60.
  const unfocused = await adapter.recordReadingProgress({
    item_id: "feed-3",
    dwell_secs: 120,
    scroll_progress: 0.9,
    estimated_read_secs: 60,
    window_focused: false,
    page_visible: true,
  });
  assert.equal(unfocused.recorded, false);
  assert.equal(unfocused.effective_read, false);

  const tooShort = await adapter.recordReadingProgress({
    item_id: "feed-3",
    dwell_secs: 10,
    scroll_progress: 0.3,
    estimated_read_secs: 60,
    window_focused: true,
    page_visible: true,
  });
  assert.equal(tooShort.recorded, true);
  assert.equal(tooShort.effective_read, false);

  const effective = await adapter.recordReadingProgress({
    item_id: "feed-3",
    dwell_secs: 12,
    scroll_progress: 0.6,
    estimated_read_secs: 60,
    window_focused: true,
    page_visible: true,
  });
  assert.equal(effective.effective_read, true);
  assert.equal(effective.model_updated, true);
  assert.equal(effective.reordered, true);
  assert.deepEqual(
    effective.pool_order?.map((i) => i.id).sort(),
    initialIds
  );

  // Explicit feedbacks preserve exact pool membership and wiki routing.
  const likeRes = await adapter.submitFeedback({ item_id: "feed-1", action: "like" });
  assert.equal(likeRes.vote_state, "like");
  assert.equal(likeRes.wiki_enqueued, true);
  assert.deepEqual(
    likeRes.pool_order?.map((i) => i.id).sort(),
    initialIds
  );

  const disagreeRes = await adapter.submitFeedback({ item_id: "feed-1", action: "disagree" });
  assert.equal(disagreeRes.vote_state, "disagree");
  assert.equal(disagreeRes.wiki_enqueued, true);

  const dislikeRes = await adapter.submitFeedback({ item_id: "feed-1", action: "dislike" });
  assert.equal(dislikeRes.vote_state, "dislike");
  assert.equal(dislikeRes.wiki_enqueued, false);
  assert.equal(dislikeRes.pool_order?.[0].id, "feed-2");
  assert.deepEqual(
    dislikeRes.pool_order?.map((i) => i.id).sort(),
    initialIds
  );

  const notInterestedRes = await adapter.submitFeedback({
    item_id: "feed-2",
    action: "not_interested",
  });
  assert.equal(notInterestedRes.vote_state, "not_interested");
  assert.equal(notInterestedRes.wiki_enqueued, false);

  const clearedRes = await adapter.submitFeedback({ item_id: "feed-2", action: "clear_vote" });
  assert.equal(clearedRes.vote_state, null);

  await adapter.submitFeedback({ item_id: "feed-1", action: "bookmark" });
  assert.equal((await adapter.listFeed({ tab: "bookmarks" })).length, 2);
  await adapter.submitFeedback({ item_id: "feed-1", action: "unbookmark" });
  assert.equal((await adapter.listFeed({ tab: "bookmarks" })).length, 1);

  // Block rules hard-filter listFeed and restore once removed.
  const srcRule = await adapter.addBlockRule({ kind: "source", value: "src-hn", label: "HN" });
  const topicRule = await adapter.addBlockRule({
    kind: "topic",
    value: "online-learning",
    label: "Online Learning",
  });
  assert.equal((await adapter.listBlockRules("source")).length, 1);
  assert.equal((await adapter.listBlockRules("topic")).length, 1);
  const afterBlock = await adapter.listFeed({ tab: "all" });
  assert.deepEqual(
    afterBlock.map((i) => i.id),
    ["feed-1"]
  );
  assert.equal(await adapter.removeBlockRule(srcRule.id), true);
  assert.equal(await adapter.removeBlockRule(topicRule.id), true);
  assert.equal((await adapter.listFeed({ tab: "all" })).length, 3);
});

test("Slice 3: previewAdapter retains 30 persona/rule versions, computes diffs/rollbacks, reports 7d/30d effectiveness, and emits zero jev_* fields", async () => {
  const adapter = createPreviewAdapter(() => {});

  const diff = await adapter.diffPersonaVersions(1, 2);
  assert.equal(diff.from_version, 1);
  assert.equal(diff.to_version, 2);
  assert.ok(diff.lines.some((l) => l.kind === "added"));

  const rolled = await adapter.rollbackPersonaVersion(1);
  assert.equal(rolled.version, 1);
  assert.equal(rolled.is_active, true);
  assert.equal((await adapter.getAppStatus()).active_persona_version, 1);

  const ruleDiff = await adapter.diffProfileRuleVersions("tech-news", 1, 2);
  assert.ok(ruleDiff.lines.some((l) => l.kind === "added"));
  const rolledRule = await adapter.rollbackProfileRuleVersion("tech-news", 1);
  assert.equal(rolledRule.is_active, true);

  for (let i = 0; i < 32; i += 1) {
    await adapter.triggerPersonaEvolution();
  }
  const personaVersions = await adapter.listPersonaVersions(50);
  const ruleVersions = await adapter.listProfileRuleVersions("tech-news", 50);
  assert.equal(personaVersions.length, 30);
  assert.equal(ruleVersions.length, 30);
  assert.equal(personaVersions[0].is_active, true);
  assert.equal(ruleVersions[0].is_active, true);

  const eff = await adapter.getRecommenderEffectiveness("2026-12-25");
  assert.equal(eff.last_7_days.days, 7);
  assert.equal(eff.last_7_days.daily.length, 7);
  assert.equal(eff.last_7_days.end_date, "2026-12-25");
  assert.equal(eff.last_30_days.days, 30);
  assert.equal(eff.last_30_days.daily.length, 30);
  assert.equal(eff.last_7_days.like_rate, eff.last_7_days.likes / eff.last_7_days.exposures);
  assert.equal(
    eff.last_7_days.dislike_rate,
    (eff.last_7_days.dislikes + eff.last_7_days.not_interested) / eff.last_7_days.exposures
  );
  assert.equal(
    eff.last_7_days.effective_read_rate,
    eff.last_7_days.effective_reads / eff.last_7_days.exposures
  );

  const snapshots = [
    await adapter.getAppStatus(),
    await adapter.listFeed({ tab: "recommended" }),
    await adapter.testApiConnectivity(null),
    await adapter.getSettings(),
    await adapter.listContentProfiles(),
    await adapter.getItemFilterLog({ item_id: "feed-1" }),
  ];
  const jevKeys = snapshots.flatMap((s) => collectKeys(s)).filter((k) => /jev/i.test(k));
  assert.deepEqual(jevKeys, []);
});

test("Slice 4: ipc exposes and dispatches all 98 bindings.ts commands with exact Rust invoke names", async () => {
  const bindingsSrc = fs.readFileSync(path.join(libDir, "bindings.ts"), "utf8");
  const start = bindingsSrc.indexOf("export const commands = {");
  const end = bindingsSrc.indexOf("\n};", start);
  const block = bindingsSrc.slice(start, end);
  const entries = [...block.matchAll(/^\t(\w+): .*?__TAURI_INVOKE<[^>]+>\("([^"]+)"/gm)].map(
    (m) => ({ fnName: m[1], rustCmd: m[2] })
  );
  assert.equal(entries.length, 98);
  assert.equal("markWidgetItemClicked" in ipc, false);

  await withTauriMock(async (calls) => {
    for (const { fnName } of entries) {
      assert.equal(typeof ipc[fnName], "function", `ipc.${fnName} must be exported`);
      // Supply minimal benign arguments for functions that inspect or spread parameters.
      if (fnName === "saveSettings") {
        await ipc.saveSettings({ max_bookmarks_per_platform: 50 });
      } else if (fnName === "cloneContentProfile") {
        await ipc.cloneContentProfile("a", "b", "B");
      } else if (fnName === "diffPersonaVersions") {
        await ipc.diffPersonaVersions(1, 2);
      } else if (fnName === "diffProfileRuleVersions") {
        await ipc.diffProfileRuleVersions("p", 1, 2);
      } else if (fnName === "rollbackProfileRuleVersion") {
        await ipc.rollbackProfileRuleVersion("p", 1);
      } else if (fnName === "listProfileRuleVersions") {
        await ipc.listProfileRuleVersions("p", 10);
      } else {
        await ipc[fnName]({});
      }
    }
    assert.deepEqual(
      calls.map((c) => c.cmd),
      entries.map((e) => e.rustCmd)
    );
  });
});

test("Slice 5: previewAdapter effective_read triggers at scroll_progress >= 0.6 (not 60) matching [0, 1] backend contract", async () => {
  const { createPreviewAdapter } = await import(
    pathToFileURL(path.join(libDir, "previewAdapter.ts")).href
  );
  const adapter = createPreviewAdapter(() => {});
  const items = await adapter.listFeed({ tab: "recommended" });
  const target = items.find((i) => !i.effective_read);
  assert.ok(target, "expected an unread non-effective-read preview item");

  const below = await adapter.recordReadingProgress({
    item_id: target.id,
    dwell_secs: 2,
    scroll_progress: 0.59,
    estimated_read_secs: 120,
    window_focused: true,
    page_visible: true,
  });
  assert.equal(below.effective_read, false);

  const atThreshold = await adapter.recordReadingProgress({
    item_id: target.id,
    dwell_secs: 2,
    scroll_progress: 0.6,
    estimated_read_secs: 120,
    window_focused: true,
    page_visible: true,
  });
  assert.equal(atThreshold.effective_read, true);
});

test("Slice 6: free services IPC, previewAdapter origin-isolated DeepLX draft, anomaly subscription, and zero legacy translate fields", async () => {
  await withTauriMock(async (calls) => {
    await ipc.testFreeServices({ deeplx_urls: ["https://dlx.example/translate"], deeplx_token_input: "tok" });
    await ipc.discoverFreeLlmEndpoints();
    await ipc.resetFreeServiceCooldowns();
    assert.deepEqual(calls, [
      {
        cmd: "test_free_services",
        args: {
          req: { deeplx_urls: ["https://dlx.example/translate"], deeplx_token_input: "tok" },
        },
      },
      { cmd: "discover_free_llm_endpoints", args: {} },
      { cmd: "reset_free_service_cooldowns", args: {} },
    ]);
  });

  assert.equal(typeof ipc.onAnomalyNotification, "function");
  const unlisten = await ipc.onAnomalyNotification(() => {});
  assert.equal(typeof unlisten, "function");
  unlisten();

  const adapter = createPreviewAdapter(() => {});
  const initialSettings = await adapter.getSettings();
  assert.equal(initialSettings.free_llm_fallback_enabled, true);
  assert.equal(initialSettings.free_llm_auto_discover, true);
  assert.deepEqual(initialSettings.deeplx_urls, []);
  assert.equal(initialSettings.deeplx_token_configured, false);
  assert.equal(typeof initialSettings.free_service_health.free_translate_available_count, "number");
  assert.equal(typeof initialSettings.free_service_health.free_llm_available_count, "number");
  assert.equal(typeof initialSettings.free_service_health.free_llm_discovered_count, "number");

  const conn = await adapter.testApiConnectivity(null);
  assert.equal("translate_ok" in conn, false);
  assert.equal("translate_latency_ms" in conn, false);
  assert.equal("translate_message" in conn, false);

  const legacyKeys = [
    ...collectKeys(initialSettings),
    ...collectKeys(conn),
  ].filter((k) => /^(translate_base_url|translate_model|translate_api_key_|local_translate_)/.test(k));
  assert.deepEqual(legacyKeys, []);

  // Draft test uses unsaved DeepLX URL without mutating persisted settings.
  const draftRes = await adapter.testFreeServices({
    deeplx_urls: ["https://draft.deeplx.local/translate"],
    deeplx_token_input: "draft-token",
  });
  assert.equal(draftRes.translate_ok, true);
  assert.equal(draftRes.translate_tier, "tier1");
  assert.equal(draftRes.llm_ok, true);
  assert.equal((await adapter.getSettings()).deeplx_urls.length, 0);

  // saveSettings splits DeepLX URLs, sets token flag, preserves on same-origin, clears on cross-origin or empty.
  const savedWithToken = await adapter.saveSettings({
    ...initialSettings,
    deeplx_urls: [" https://a.example/v1 , https://a.example/v2 \n "],
    deeplx_token_input: "secret-123",
  });
  assert.deepEqual(savedWithToken.deeplx_urls, ["https://a.example/v1", "https://a.example/v2"]);
  assert.equal(savedWithToken.deeplx_token_configured, true);
  assert.equal(savedWithToken.deeplx_token_input, undefined);
  assert.equal(savedWithToken.free_service_health.deeplx_active, true);

  const savedSameOrigin = await adapter.saveSettings({
    ...savedWithToken,
    deeplx_urls: ["https://a.example/v3"],
  });
  assert.equal(savedSameOrigin.deeplx_token_configured, true);

  const savedCrossOrigin = await adapter.saveSettings({
    ...savedSameOrigin,
    deeplx_urls: ["https://evil.example/v1"],
  });
  assert.equal(savedCrossOrigin.deeplx_token_configured, false);

  const savedDisabledFallback = await adapter.saveSettings({
    ...savedCrossOrigin,
    free_llm_fallback_enabled: false,
    deeplx_urls: [],
  });
  assert.equal(savedDisabledFallback.free_service_health.deeplx_active, false);
  const disabledTest = await adapter.testFreeServices(null);
  assert.equal(disabledTest.translate_tier, "tier2");
  assert.equal(disabledTest.llm_ok, false);

  const discovered = await adapter.discoverFreeLlmEndpoints();
  assert.equal(typeof discovered.candidates_found, "number");
  assert.equal(typeof discovered.health.free_llm_discovered_count, "number");

  const resetHealth = await adapter.resetFreeServiceCooldowns();
  assert.equal(resetHealth.free_translate_cooling_count, 0);
  assert.equal(resetHealth.free_llm_cooling_count, 0);
});

test("Slice 7: content translation IPC subscriptions, AppStatus default, and previewAdapter events", async () => {
  await withTauriMock(async (calls) => {
    await ipc.triggerContentTranslation();
    await ipc.pauseContentTranslation();
    assert.deepEqual(calls, [
      { cmd: "trigger_content_translation", args: {} },
      { cmd: "pause_content_translation", args: {} },
    ]);
  });

  const received = [];
  const unlisten = await ipc.onContentTranslationProgress((ev) => received.push(ev));
  assert.equal(typeof unlisten, "function");
  unlisten();

  const emitted = [];
  const adapter = createPreviewAdapter((event, payload) => emitted.push({ event, payload }));
  const status = await adapter.getAppStatus();
  assert.deepEqual(status.content_translation, {
    seq: 0,
    phase: "idle",
    run_id: null,
    completed: 0,
    total: 0,
    succeeded: 0,
    failed: 0,
    active_tier: null,
    current_title: null,
    remaining: {
      active_search: 0,
      rss_pool: 0,
      bookmarks: 0,
      rss_rest: 0,
    },
    backoff_until: null,
  });

  const updated = await adapter.updateStorageDirectory({
    new_path: "/tmp/preview-tq",
    move_existing_contents: false,
    restart_if_needed: false,
  });
  assert.deepEqual(updated.app_status.content_translation, status.content_translation);

  const trig = await adapter.triggerContentTranslation();
  assert.equal(trig.accepted, true);
  assert.equal(trig.pending, 0);
  assert.equal(trig.message, "已全部翻译");

  const paused = await adapter.pauseContentTranslation();
  assert.equal(paused.accepted, true);
  assert.equal(paused.message, "已中断内容翻译");

  assert.equal(emitted.length, 2);
  assert.equal(emitted[0].event, "content_translation_progress");
  assert.equal(emitted[0].payload.stage, "tq_idle");
  assert.equal(emitted[0].payload.level, "info");
  assert.equal(emitted[0].payload.status.seq, 1);
  assert.equal(emitted[1].event, "content_translation_progress");
  assert.equal(emitted[1].payload.stage, "tq_paused");
  assert.equal(emitted[1].payload.status.phase, "paused");
  assert.equal(emitted[1].payload.status.seq, 2);
});

test("Slice 8: previewAdapter unread tab uses pool order invariants and listRssDirectoryTree exposes rank_score", async () => {
  const adapter = createPreviewAdapter(() => {});

  const unreadPool = await adapter.listFeed({ tab: "unread", date: null });
  assert.ok(unreadPool.length > 0);
  assert.ok(
    unreadPool.every(
      (item) => item.in_pool === true && !item.is_bookmark && item.read_state === "unread"
    )
  );
  for (let i = 1; i < unreadPool.length; i += 1) {
    assert.ok((unreadPool[i - 1].rank_score ?? 0) >= (unreadPool[i].rank_score ?? 0));
  }

  await adapter.submitFeedback({ item_id: "feed-1", action: "like" });
  const afterLikeUnread = await adapter.listFeed({ tab: "unread", date: null });
  assert.equal(
    afterLikeUnread.some((item) => item.id === "feed-1"),
    false
  );
  assert.equal(
    (await adapter.listFeed({ tab: "recommended", date: null })).some((item) => item.id === "feed-1"),
    true
  );

  const rule = await adapter.addBlockRule({ kind: "source", value: "src-hn", label: "HN" });
  assert.equal(
    (await adapter.listFeed({ tab: "unread", date: null })).some((item) => item.id === "feed-2"),
    false
  );
  await adapter.removeBlockRule(rule.id);

  const rssEntries = await adapter.listRssDirectoryTree({ date: "2026-12-25" });
  assert.ok(rssEntries.length > 0);
  assert.ok(rssEntries.every((entry) => typeof entry.rank_score === "number"));
  assert.equal(
    rssEntries.find((entry) => entry.id === "feed-3")?.rank_score,
    0.74
  );
});

test("Slice 9: ipc routes all host event subscriptions including persona/chrome/local-model through hostEvents preview registry", async () => {
  const events = [
    ["onSyncProgress", "sync_progress", { job_id: "j1", stage: "done", detail: "ok", completed: 1, total: 1 }],
    ["onActiveSearchProgress", "active_search_progress", { job_id: "j2", stage: "done", detail: "ok", completed: 1, total: 1 }],
    ["onBookmarkSyncProgress", "bookmark_sync_progress", { job_id: "j3", stage: "cancelled", detail: "stop", completed: 0, total: 1 }],
    ["onWikiEvolved", "wiki_evolved", { commit_oid: "abc1234", touched_pages: [], summary: "s", trigger_kind: "manual" }],
    ["onPersonaEvolved", "persona_evolved", { version: 2, trigger_reason: "auto", effective_n_baseline: 10 }],
    ["onChromeDisconnectPrompt", "chrome_disconnect_prompt", null],
    ["onLocalModelHealthChanged", "local_model_health_changed", null],
    ["onRssSourcesChanged", "rss_sources_changed", null],
  ];

  const { emitPreviewHostEvent } = await import(
    pathToFileURL(path.join(libDir, "hostEvents.ts")).href
  );

  for (const [fnName, eventName, payload] of events) {
    assert.equal(typeof ipc[fnName], "function", `ipc.${fnName} must be exported`);
    let seen = 0;
    const stop = await ipc[fnName](() => {
      seen += 1;
    });
    emitPreviewHostEvent(eventName, payload);
    assert.equal(seen, 1, `expected ${fnName} to receive ${eventName} via preview emitter`);
    stop();
    emitPreviewHostEvent(eventName, payload);
    assert.equal(seen, 1, `expected ${fnName} to unsubscribe cleanly`);
  }

  // Zero raw @tauri-apps/api/event imports outside hostEvents.ts (excluding generated bindings.ts)
  const uiSrcRoot = path.resolve(libDir, "..");
  const walk = (dir) =>
    fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) return walk(full);
      if (!/\.(ts|tsx)$/.test(entry.name)) return [];
      return [full];
    });
  const offending = walk(uiSrcRoot)
    .map((full) => path.relative(uiSrcRoot, full).replace(/\\/g, "/"))
    .filter((rel) => rel !== "lib/hostEvents.ts" && rel !== "lib/bindings.ts")
    .filter((rel) => fs.readFileSync(path.join(uiSrcRoot, rel), "utf8").includes("@tauri-apps/api/event"));
  assert.deepEqual(offending, []);
});

test("Slice 10: previewAdapter aligns block semantics, bookmark exemptions, directory filtering, rss_sources_changed events, and RSS commands", async () => {
  const emitted = [];
  const adapter = createPreviewAdapter((event, payload) => emitted.push({ event, payload }));
  const countRssChanged = () => emitted.filter((e) => e.event === "rss_sources_changed").length;

  // SettingsConfig omits rss_feeds; AppStatus reports rss_enabled_count
  const settings = await adapter.getSettings();
  assert.equal("rss_feeds" in settings, false);
  const status = await adapter.getAppStatus();
  assert.equal(typeof status.rss_enabled_count, "number");
  assert.ok(status.rss_enabled_count > 0);

  // Source blocking matches ONLY exact case-sensitive source_id (not title, platform, or other case)
  const wrongCase = await adapter.addBlockRule({ kind: "source", value: "SRC-HN", label: null });
  const byTitle = await adapter.addBlockRule({ kind: "source", value: "Hacker News", label: null });
  const byPlatform = await adapter.addBlockRule({ kind: "source", value: "hn", label: null });
  assert.equal(countRssChanged(), 3);
  assert.equal((await adapter.listFeed({ tab: "all" })).length, 3);
  assert.equal((await adapter.listBlockRules("source")).length, 3);

  // Dedupe: source is exact case-sensitive; topic is case-insensitive
  const exactDup = await adapter.addBlockRule({ kind: "source", value: "SRC-HN", label: null });
  assert.equal(exactDup.id, wrongCase.id);
  const topicA = await adapter.addBlockRule({ kind: "topic", value: "Crypto", label: null });
  const topicB = await adapter.addBlockRule({ kind: "topic", value: "crypto", label: null });
  assert.equal(topicB.id, topicA.id);
  assert.equal((await adapter.listBlockRules("topic")).length, 1);

  assert.equal(await adapter.removeBlockRule(wrongCase.id), true);
  assert.equal(await adapter.removeBlockRule(byTitle.id), true);
  assert.equal(await adapter.removeBlockRule(byPlatform.id), true);
  assert.equal(await adapter.removeBlockRule(topicA.id), true);
  const beforeNoopRemove = countRssChanged();
  assert.equal(await adapter.removeBlockRule("does-not-exist"), false);
  assert.equal(countRssChanged(), beforeNoopRemove);

  // Blocking an RSS source hides it from listFeed, listRssDirectoryTree, and non-bookmark getFeedItemDetail
  const rssRule = await adapter.addBlockRule({ kind: "source", value: "src-rss-systems", label: null });
  assert.equal((await adapter.listFeed({ tab: "all" })).some((i) => i.id === "feed-3"), false);
  const dirAfterBlock = await adapter.listRssDirectoryTree({ date: "2026-12-25" });
  assert.equal(dirAfterBlock.some((e) => e.id === "feed-3"), false);
  await assert.rejects(() => adapter.getFeedItemDetail({ item_id: "feed-3" }), /未找到对应条目/);
  assert.equal(await adapter.removeBlockRule(rssRule.id), true);
  const dirAfterUnblock = await adapter.listRssDirectoryTree({ date: "2026-12-25" });
  assert.ok(dirAfterUnblock.some((e) => e.id === "feed-3"));
  assert.ok(dirAfterUnblock.every((e) => !("source_category" in e)));

  // Blocking a bookmark's source does NOT hide it from bookmarks tab or getFeedItemDetail
  const bmRule = await adapter.addBlockRule({ kind: "source", value: "src-twitter-bm", label: null });
  assert.equal((await adapter.listFeed({ tab: "bookmarks" })).length, 1);
  assert.equal((await adapter.getFeedItemDetail({ item_id: "feed-bm-1" })).id, "feed-bm-1");
  await adapter.removeBlockRule(bmRule.id);

  // RSS overview, list, tag rule, override (lowercase ids / filter + expected_count), route, importOpml, delete/revert
  const overview = await adapter.getRssOverview();
  assert.equal(overview.total, 3);
  assert.ok(overview.tags.some((t) => t.tag === "来源/用户上传"));
  const page = await adapter.listRssSources({ filter: { query: null, tags: [], status: null }, offset: 0, limit: 50 });
  assert.equal(page.total, 3);

  const beforeWrites = countRssChanged();
  await adapter.setRssTagRule({ tag: "主题/人工智能", effect: "blocked" });
  assert.equal(countRssChanged(), beforeWrites + 1);

  const byIds = await adapter.setRssSourceOverride({
    target: { ids: ["rss-1"] },
    action: "block",
  });
  assert.equal(byIds.affected, 1);
  assert.equal(countRssChanged(), beforeWrites + 2);
  const blockedList = await adapter.listRssSources({
    filter: { query: null, tags: [], status: "blocked" },
    offset: 0,
    limit: 50,
  });
  assert.equal(blockedList.items[0].id, "rss-1");
  assert.equal(blockedList.items[0].reason, "single_block");

  await assert.rejects(() =>
    adapter.setRssSourceOverride({
      target: { filter: { filter: { query: null, tags: [], status: "blocked" }, expected_count: 99 } },
      action: "follow",
    })
  );
  const byFilter = await adapter.setRssSourceOverride({
    target: { filter: { filter: { query: null, tags: [], status: "blocked" }, expected_count: 1 } },
    action: "allow",
  });
  assert.equal(byFilter.affected, 1);

  await adapter.setRssSourceRoute("rss-1", "tech-news");
  const routed = await adapter.listRssSources({
    filter: { query: "Hacker News", tags: [], status: null },
    offset: 0,
    limit: 10,
  });
  assert.equal(routed.items[0].profile_route, "tech-news");

  const imported = await adapter.importOpml({
    opml_xml:
      '<opml><body><outline text="User Feed" xmlUrl="https://user.example/rss.xml"/><outline text="HN" xmlUrl="https://hnrss.org/frontpage"/></body></opml>',
  });
  assert.equal(imported.added, 1);
  assert.equal(imported.merged, 1);
  assert.equal(imported.total_sources, 4);

  const reverted = await adapter.deleteRssSource("rss-1");
  assert.equal(reverted.outcome, "reverted");
  const userFeed = (
    await adapter.listRssSources({
      filter: { query: "user.example", tags: [], status: null },
      offset: 0,
      limit: 10,
    })
  ).items[0];
  const deleted = await adapter.deleteRssSource(userFeed.id);
  assert.equal(deleted.outcome, "deleted");

  // S11: preview single-source block/unblock stays unified across previewRssSources, previewBlockRules, directory, and unread_feed_count
  await adapter.setRssSourceOverride({
    target: { ids: ["src-rss-systems"] },
    action: "allow",
  });
  const statusBeforeBlock = await adapter.getAppStatus();
  await adapter.setRssSourceOverride({
    target: { ids: ["src-rss-systems"] },
    action: "block",
  });
  assert.equal(
    (await adapter.listBlockRules("source")).some((r) => r.value === "src-rss-systems"),
    true
  );
  assert.equal(
    (await adapter.listRssDirectoryTree({ date: "2026-12-25" })).some((e) => e.id === "feed-3"),
    false
  );
  const statusAfterSettingsBlock = await adapter.getAppStatus();
  assert.equal(statusAfterSettingsBlock.unread_feed_count, statusBeforeBlock.unread_feed_count - 1);
  assert.equal(statusAfterSettingsBlock.rss_enabled_count, statusBeforeBlock.rss_enabled_count - 1);

  const srcRuleToClear = (await adapter.listBlockRules("source")).find(
    (r) => r.value === "src-rss-systems"
  );
  assert.ok(srcRuleToClear);
  assert.equal(await adapter.removeBlockRule(srcRuleToClear.id), true);
  const afterReaderUnblock = (
    await adapter.listRssSources({
      filter: { query: "Systems Weekly", tags: [], status: null },
      offset: 0,
      limit: 10,
    })
  ).items[0];
  assert.notEqual(afterReaderUnblock.status, "blocked");
  assert.equal(
    (await adapter.getAppStatus()).unread_feed_count,
    statusBeforeBlock.unread_feed_count
  );

  const cleared = await adapter.clearFetchedFeed();
  assert.equal(cleared.reset_rss_sources, 3);
});

test("Slice 11: wiki consolidation IPC, previewAdapter partial apply & link rewrite, and piConfirmEvolution.skipped", async () => {
  const samplePlan = {
    page_hashes: { "concepts/local-first-wiki": "abc" },
    structural_repairs: [],
    merge_groups: [],
    semantic_status: "complete",
  };
  await withTauriMock(async (calls) => {
    await ipc.wikiScanConsolidation();
    await ipc.wikiApplyConsolidation(samplePlan);
    assert.deepEqual(calls, [
      { cmd: "wiki_scan_consolidation", args: {} },
      { cmd: "wiki_apply_consolidation", args: { plan: samplePlan } },
    ]);
  });

  // piConfirmEvolution exposes skipped: false in preview mode
  const confirmRes = await createPreviewAdapter(() => {}).piConfirmEvolution({
    session_id: "sess-1",
    turn_id: "turn-1",
    summary_note: "note",
    source_refs: [],
  });
  assert.equal(confirmRes.skipped, false);

  // Applying only structural repair leaves merge group intact
  const eventsA = [];
  const adapterA = createPreviewAdapter((event, payload) => eventsA.push({ event, payload }));
  const planA = await adapterA.wikiScanConsolidation();
  assert.equal(planA.semantic_status, "complete");
  assert.equal(planA.structural_repairs.length, 1);
  assert.equal(planA.structural_repairs[0].kind, "related_block");
  assert.equal(planA.merge_groups.length, 1);
  assert.equal(planA.merge_groups[0].reason, "semantic");

  await adapterA.wikiApplyConsolidation({
    page_hashes: planA.page_hashes,
    structural_repairs: planA.structural_repairs,
    merge_groups: [],
    semantic_status: planA.semantic_status,
  });
  const afterRepairOnly = await adapterA.wikiScanConsolidation();
  assert.equal(afterRepairOnly.structural_repairs.length, 0);
  assert.equal(afterRepairOnly.merge_groups.length, 1);
  const studioAfterRepair = await adapterA.wikiRead("opportunities/skill-driven-studio");
  assert.equal((studioAfterRepair.markdown.match(/^###\s+关联页面/gm) ?? []).length, 1);
  assert.equal(
    eventsA.filter((e) => e.event === "wiki_evolved" && e.payload.trigger_kind === "consolidate")
      .length,
    1
  );

  // Applying only merge group leaves repair intact, removes merged page, rewrites links
  const eventsB = [];
  const adapterB = createPreviewAdapter((event, payload) => eventsB.push({ event, payload }));
  const planB = await adapterB.wikiScanConsolidation();
  const group = planB.merge_groups[0];
  const mergedSlug = group.merge_slugs[0];
  await adapterB.wikiApplyConsolidation({
    page_hashes: planB.page_hashes,
    structural_repairs: [],
    merge_groups: planB.merge_groups,
    semantic_status: planB.semantic_status,
  });
  const afterMergeOnly = await adapterB.wikiScanConsolidation();
  assert.equal(afterMergeOnly.structural_repairs.length, 1);
  assert.equal(afterMergeOnly.merge_groups.length, 0);
  const pagesAfterMerge = await adapterB.wikiList({});
  assert.equal(pagesAfterMerge.some((p) => p.id === mergedSlug), false);
  const studioAfterMerge = await adapterB.wikiRead("opportunities/skill-driven-studio");
  assert.equal(studioAfterMerge.markdown.includes(mergedSlug), false);
  assert.equal(studioAfterMerge.markdown.includes(group.canonical_slug), true);
  assert.equal(
    eventsB.filter((e) => e.event === "wiki_evolved" && e.payload.trigger_kind === "consolidate")
      .length,
    1
  );

  // Applying the remaining repair empties subsequent scan
  await adapterB.wikiApplyConsolidation(afterMergeOnly);
  const finalScan = await adapterB.wikiScanConsolidation();
  assert.deepEqual(finalScan.structural_repairs, []);
  assert.deepEqual(finalScan.merge_groups, []);
});
