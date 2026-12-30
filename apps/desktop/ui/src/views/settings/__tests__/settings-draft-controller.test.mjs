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
  buildColdStartRequest,
  clampBookmarkLimit,
  clampWidgetIntervalSecs,
  createSettingsDraftController,
  withCurrentTheme,
} = await import(pathToFileURL(path.join(settingsDir, "settingsDraftController.ts")).href);

function makeSettings(overrides = {}) {
  return {
    theme: "light",
    max_bookmarks_per_platform: 50,
    corpus_dirs: ["/docs"],
    skill_dirs: ["/skills"],
    bookmark_platforms: [
      { platform: "twitter", enabled: true },
      { platform: "zhihu", enabled: false },
    ],
    bookmark_platform_stats: [],
    rss_feeds: [
      {
        id: "rss-1",
        title: "Feed 1",
        url: "https://a.example/rss",
        enabled: true,
        last_sync_at: "2026-12-01 10:00",
        last_error: null,
        profile_route: "tech-news",
      },
    ],
    active_search_platforms: [
      {
        platform: "hn",
        enabled: true,
        profile_route: "old-profile",
      },
    ],
    recommendation: {
      daily_max_items: 20,
      pool_candidate_k: 80,
      rerank_top_m: 30,
      rank_weights: {
        quality: 0.25,
        local_interest: 0.3,
        llm_semantic: 0.25,
        info_gain: 0.1,
        explore: 0.1,
      },
      feedback_weights: {
        like: 1,
        dislike: -1,
        not_interested: -1.5,
        disagree: 0.2,
        bookmark: 0.8,
        effective_read: 0.5,
        widget_click: 0.2,
        click: 0.1,
        expose_ignore: -0.05,
      },
    },
    local_llm_available: false,
    local_llm_last_error: null,
    local_asr_available: false,
    local_asr_last_error: null,
    free_service_health: {
      deeplx_active: false,
      free_translate_available_count: 5,
      free_translate_cooling_count: 0,
      free_llm_available_count: 3,
      free_llm_cooling_count: 0,
      free_llm_discovered_count: 1,
    },
    ...overrides,
  };
}

function makeProfiles(ids = ["tech-news"]) {
  return {
    daily_max_items: 20,
    profiles: ids.map((id) => ({
      id,
      name: id,
      display_name: id,
      origin: "builtin",
      enabled: true,
      daily_quota: 5,
      min_score: 0.5,
      match_md: "",
      analysis_md: "",
      enrichment_md: "",
    })),
  };
}

function makePrefs(overrides = {}) {
  return {
    theme: "light",
    locale: "zh-CN",
    tray_enabled: true,
    desktop_widget_enabled: true,
    widget_x: null,
    widget_y: null,
    widget_width: 360,
    widget_height: 438,
    ui_font_family: "",
    ui_font_size: 13,
    widget_font_family: "",
    widget_font_size: 14,
    widget_feed_mode: "all",
    widget_page_interval_secs: 8,
    ...overrides,
  };
}

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makePorts(overrides = {}) {
  const savedSettings = [];
  const savedProfiles = [];
  const savedPrefs = [];
  const notifications = [];
  let theme = "light";
  let settingsSavedCount = 0;
  let profileCacheInvalidations = 0;

  const ports = {
    getSettings: async () => makeSettings({ theme }),
    saveSettings: async (payload) => {
      savedSettings.push(payload);
      return payload;
    },
    listContentProfiles: async () => makeProfiles(["tech-news"]),
    saveContentProfilesConfig: async (payload) => {
      savedProfiles.push(payload);
      return payload;
    },
    getUiAppearance: async () => makePrefs({ theme }),
    updateUiAppearance: async (patch) => {
      savedPrefs.push(patch);
      return makePrefs({
        theme,
        ...patch,
      });
    },
    getTheme: () => theme,
    validateRecommendation: () => ({ valid: true, error: null }),
    validateContentProfiles: () => ({ valid: true, error: null }),
    onNotify: (msg) => notifications.push(msg),
    onSettingsSaved: () => {
      settingsSavedCount += 1;
    },
    onInvalidateProfileNames: () => {
      profileCacheInvalidations += 1;
    },
    onAppearanceApplied: () => {},
    formatError: (fallback, err) => `${fallback}:${String(err)}`,
    messages: {
      autoSaveSettingsFailed: "save-settings-failed",
      autoSaveProfilesFailed: "save-profiles-failed",
      updateAppearanceFailed: "update-appearance-failed",
      loadSettingsFailed: "load-settings-failed",
      loadProfilesFailed: "load-profiles-failed",
    },
    debounceMs: 20,
    widgetIntervalDebounceMs: 20,
    ...overrides,
  };

  return {
    ports,
    savedSettings,
    savedProfiles,
    savedPrefs,
    notifications,
    setTheme: (next) => {
      theme = next;
    },
    getSettingsSavedCount: () => settingsSavedCount,
    getProfileCacheInvalidations: () => profileCacheInvalidations,
  };
}

test("clampBookmarkLimit enforces [1, 500] and buildColdStartRequest shares the exact same clamp", () => {
  assert.equal(clampBookmarkLimit(0), 1);
  assert.equal(clampBookmarkLimit(-5), 1);
  assert.equal(clampBookmarkLimit(1), 1);
  assert.equal(clampBookmarkLimit(12.6), 13);
  assert.equal(clampBookmarkLimit(500), 500);
  assert.equal(clampBookmarkLimit(999), 500);

  const reqZero = buildColdStartRequest(makeSettings({ max_bookmarks_per_platform: 0 }), false);
  assert.equal(reqZero.max_bookmarks_per_platform, 1);
  assert.deepEqual(reqZero.bookmark_platforms, ["twitter"]);

  const reqHigh = buildColdStartRequest(makeSettings({ max_bookmarks_per_platform: 999 }), true);
  assert.equal(reqHigh.max_bookmarks_per_platform, 500);
  assert.equal(reqHigh.reset_existing, true);

  assert.deepEqual(withCurrentTheme(makeSettings({ theme: "light" }), "dark").theme, "dark");
});

test("dispose() flushing pending settings draft ALWAYS includes current theme and clamped bookmark limit", async () => {
  const env = makePorts();
  const ctrl = createSettingsDraftController(env.ports);
  await ctrl.load();

  env.setTheme("dark");
  ctrl.patchSettings(
    (prev) => ({ ...prev, theme: "light", max_bookmarks_per_platform: 0 }),
    "schedule"
  );
  ctrl.dispose();

  assert.equal(env.savedSettings.length, 1);
  assert.equal(env.savedSettings[0].theme, "dark");
  assert.equal(env.savedSettings[0].max_bookmarks_per_platform, 1);
});

test("serialized queues prevent out-of-order overwrites across settings, contentProfiles, and uiPrefs", async () => {
  const s1 = createDeferred();
  const s2 = createDeferred();
  const cp1 = createDeferred();
  const cp2 = createDeferred();
  const p1 = createDeferred();
  const p2 = createDeferred();
  let sCall = 0;
  let cpCall = 0;
  let pCall = 0;
  const order = [];

  const env = makePorts({
    saveSettings: async (payload) => {
      const idx = ++sCall;
      order.push(`s-start-${idx}`);
      if (idx === 1) await s1.promise;
      else await s2.promise;
      order.push(`s-end-${idx}`);
      return payload;
    },
    saveContentProfilesConfig: async (payload) => {
      const idx = ++cpCall;
      order.push(`cp-start-${idx}`);
      if (idx === 1) await cp1.promise;
      else await cp2.promise;
      order.push(`cp-end-${idx}`);
      return payload;
    },
    updateUiAppearance: async (patch) => {
      const idx = ++pCall;
      order.push(`p-start-${idx}`);
      if (idx === 1) await p1.promise;
      else await p2.promise;
      order.push(`p-end-${idx}`);
      return makePrefs(patch);
    },
  });

  const ctrl = createSettingsDraftController(env.ports);
  await ctrl.load();
  await ctrl.loadContentProfiles();

  const settingsA = makeSettings({ max_bookmarks_per_platform: 10 });
  const settingsB = makeSettings({ max_bookmarks_per_platform: 20 });
  const sP1 = ctrl.commitSettings(settingsA);
  const sP2 = ctrl.commitSettings(settingsB);

  const cpP1 = ctrl.patchContentProfiles(() => makeProfiles(["p1"]), "commit");
  const cpP2 = ctrl.patchContentProfiles(() => makeProfiles(["p2"]), "commit");

  const prefP1 = ctrl.patchAppearance({ ui_font_size: 14 });
  const prefP2 = ctrl.patchAppearance({ ui_font_size: 16 });

  await Promise.resolve();
  assert.ok(!order.includes("s-start-2"));
  assert.ok(!order.includes("cp-start-2"));
  assert.ok(!order.includes("p-start-2"));

  s1.resolve();
  cp1.resolve();
  p1.resolve();
  s2.resolve();
  cp2.resolve();
  p2.resolve();
  await Promise.all([sP1, sP2, cpP1, cpP2, prefP1, prefP2]);

  assert.equal(ctrl.getSnapshot().settings?.max_bookmarks_per_platform, 20);
  assert.deepEqual(
    ctrl.getSnapshot().contentProfiles?.profiles.map((p) => p.id),
    ["p2"]
  );
  assert.equal(ctrl.getSnapshot().appearance?.ui_font_size, 16);
  // Stale profile route pruned after content profiles save
  assert.equal(ctrl.getSnapshot().settings?.active_search_platforms[0].profile_route, null);
  assert.ok(env.getProfileCacheInvalidations() >= 2);
  ctrl.dispose();
});

test("uiPrefs widget interval clamps to [2, 300], debounces, and flushes cleanly on dispose", async () => {
  assert.equal(clampWidgetIntervalSecs(0), 2);
  assert.equal(clampWidgetIntervalSecs(-3), 2);
  assert.equal(clampWidgetIntervalSecs(12.4), 12);
  assert.equal(clampWidgetIntervalSecs(999), 300);

  const env = makePorts({ widgetIntervalDebounceMs: 40 });
  const ctrl = createSettingsDraftController(env.ports);
  await ctrl.load();

  ctrl.setWidgetIntervalDraft("1");
  assert.equal(env.savedPrefs.length, 0);
  await ctrl.blurWidgetIntervalDraft();
  assert.equal(ctrl.getSnapshot().widgetIntervalDraft, "2");
  assert.deepEqual(env.savedPrefs[0], { widget_page_interval_secs: 2 });

  ctrl.setWidgetIntervalDraft("999");
  await ctrl.blurWidgetIntervalDraft();
  assert.equal(ctrl.getSnapshot().widgetIntervalDraft, "300");
  assert.deepEqual(env.savedPrefs[1], { widget_page_interval_secs: 300 });

  // Pending valid interval flushes on dispose
  ctrl.setWidgetIntervalDraft("45");
  assert.equal(env.savedPrefs.length, 2);
  ctrl.dispose();
  assert.deepEqual(env.savedPrefs[2], { widget_page_interval_secs: 45 });
});

test("syncRemotePrefs and syncRemoteSettings preserve unsaved user edits while updating server fields", async () => {
  const deferredSave = createDeferred();
  const env = makePorts({
    updateUiAppearance: async (patch) => {
      await deferredSave.promise;
      return makePrefs(patch);
    },
  });
  const ctrl = createSettingsDraftController(env.ports);
  await ctrl.load();

  // Remote prefs ignored while an appearance save is in flight
  const inflightPref = ctrl.patchAppearance({ ui_font_size: 16 });
  ctrl.syncRemotePrefs(makePrefs({ ui_font_size: 11, widget_page_interval_secs: 30 }));
  assert.equal(ctrl.getSnapshot().appearance?.ui_font_size, 16);
  deferredSave.resolve();
  await inflightPref;

  // Remote prefs accepted once idle
  ctrl.syncRemotePrefs(makePrefs({ ui_font_size: 12, widget_page_interval_secs: 22 }));
  assert.equal(ctrl.getSnapshot().appearance?.ui_font_size, 12);
  assert.equal(ctrl.getSnapshot().widgetIntervalDraft, "22");

  // Dirty settings keep local edits (profile_route, max_bookmarks) while taking server stats/health/timestamps
  ctrl.patchSettings(
    (prev) => ({
      ...prev,
      max_bookmarks_per_platform: 77,
      rss_feeds: [{ ...prev.rss_feeds[0], profile_route: "user-route" }],
    }),
    "schedule"
  );
  ctrl.syncRemoteSettings(
    makeSettings({
      max_bookmarks_per_platform: 15,
      local_llm_available: true,
      local_llm_last_error: "none",
      bookmark_platform_stats: [{ platform: "twitter", count: 99, last_synced_at: "2026-12-30" }],
      rss_feeds: [
        {
          id: "rss-1",
          title: "Feed 1",
          url: "https://a.example/rss",
          enabled: true,
          last_sync_at: "2026-12-30 12:00",
          last_error: "timeout",
          profile_route: "server-route",
        },
      ],
    })
  );
  const snap = ctrl.getSnapshot().settings;
  assert.equal(snap?.max_bookmarks_per_platform, 77);
  assert.equal(snap?.local_llm_available, true);
  assert.equal(snap?.bookmark_platform_stats.length, 1);
  assert.equal(snap?.rss_feeds[0].last_sync_at, "2026-12-30 12:00");
  assert.equal(snap?.rss_feeds[0].last_error, "timeout");
  assert.equal(snap?.rss_feeds[0].profile_route, "user-route");
  ctrl.dispose();
});

test("persist failure rolls back only when isLatest and never clobbers newer edits", async () => {
  const firstFail = createDeferred();
  const secondOk = createDeferred();
  let saveIdx = 0;
  let getSettingsCalls = 0;

  const env = makePorts({
    getSettings: async () => {
      getSettingsCalls += 1;
      return makeSettings({ max_bookmarks_per_platform: getSettingsCalls === 1 ? 50 : 12 });
    },
    saveSettings: async (payload) => {
      const idx = ++saveIdx;
      if (idx === 1) {
        await firstFail.promise;
        throw new Error("stale-fail");
      }
      await secondOk.promise;
      return payload;
    },
  });

  const ctrl = createSettingsDraftController(env.ports);
  await ctrl.load();

  // Failure superseded by newer save must NOT roll back newer state
  const p1 = ctrl.commitSettings(makeSettings({ max_bookmarks_per_platform: 30 }));
  const p2 = ctrl.commitSettings(makeSettings({ max_bookmarks_per_platform: 40 }));
  firstFail.reject(new Error("stale-fail"));
  secondOk.resolve();
  assert.equal(await p1, false);
  assert.equal(await p2, true);
  assert.equal(ctrl.getSnapshot().settings?.max_bookmarks_per_platform, 40);
  assert.equal(getSettingsCalls, 1); // only initial load()

  // Latest failure rolls back from server
  const latestFailCtrl = createSettingsDraftController(
    makePorts({
      getSettings: async () => makeSettings({ max_bookmarks_per_platform: 18 }),
      saveSettings: async () => {
        throw new Error("latest-fail");
      },
    }).ports
  );
  await latestFailCtrl.load();
  const ok = await latestFailCtrl.commitSettings(makeSettings({ max_bookmarks_per_platform: 99 }));
  assert.equal(ok, false);
  await new Promise((r) => setImmediate(r));
  assert.equal(latestFailCtrl.getSnapshot().settings?.max_bookmarks_per_platform, 18);
  assert.equal(latestFailCtrl.getSnapshot().autoSaveBanner, "error");
});

test("re-subscribing after dispose() restores StrictMode/Activity lifecycle without stale load clobber or skeleton flash", async () => {
  const load1 = createDeferred();
  const load3 = createDeferred();
  let getSettingsCall = 0;
  let notify2 = 0;
  let notify3 = 0;

  const env = makePorts({
    debounceMs: 500,
    getSettings: async () => {
      getSettingsCall += 1;
      if (getSettingsCall === 1) return load1.promise;
      if (getSettingsCall === 2) return makeSettings({ max_bookmarks_per_platform: 45 });
      return load3.promise;
    },
    getUiAppearance: async () => makePrefs({ ui_font_size: 15 }),
  });

  const ctrl = createSettingsDraftController(env.ports);

  // StrictMode simulated mount -> load -> unmount(dispose) -> remount -> load
  const unsub1 = ctrl.subscribe(() => {});
  const pLoad1 = ctrl.load();
  unsub1();
  ctrl.dispose();

  const unsub2 = ctrl.subscribe(() => {
    notify2 += 1;
  });
  await ctrl.load();

  // Stale load1 resolving after remount must NOT overwrite newer load2 state
  load1.resolve(makeSettings({ max_bookmarks_per_platform: 11 }));
  await pLoad1;

  assert.equal(ctrl.getSnapshot().settings?.max_bookmarks_per_platform, 45);
  assert.equal(ctrl.getSnapshot().appearance?.ui_font_size, 15);
  assert.ok(notify2 > 0);

  // Activity hide -> show re-entry: no skeleton flash, preserves unsaved local input, refreshes server stats, commit works
  unsub2();
  ctrl.dispose();

  const unsub3 = ctrl.subscribe(() => {
    notify3 += 1;
  });
  const pLoad3 = ctrl.load();
  assert.equal(ctrl.getSnapshot().loadingSettings, false);

  ctrl.patchSettings(
    (prev) => ({ ...prev, max_bookmarks_per_platform: 77 }),
    "schedule"
  );
  load3.resolve(
    makeSettings({
      max_bookmarks_per_platform: 12,
      local_llm_available: true,
    })
  );
  await pLoad3;

  assert.equal(ctrl.getSnapshot().settings?.max_bookmarks_per_platform, 77);
  assert.equal(ctrl.getSnapshot().settings?.local_llm_available, true);

  const ok = await ctrl.commitSettings(
    makeSettings({ max_bookmarks_per_platform: 66, local_llm_available: true })
  );
  assert.equal(ok, true);
  assert.equal(ctrl.getSnapshot().settings?.max_bookmarks_per_platform, 66);
  assert.equal(env.getSettingsSavedCount(), 1);
  assert.ok(notify3 > 0);

  unsub3();
  ctrl.dispose();
});
