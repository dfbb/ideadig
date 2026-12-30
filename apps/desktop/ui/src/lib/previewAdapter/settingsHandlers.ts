import type { SettingsConfig_Serialize } from "../bindings";
import { computeWidgetMinSize } from "../desktopShell";
import { buildPreviewSubdirectories, createDefaultTranslationStatus } from "./fixtures";
import type { PreviewStore, TransportAdapter } from "./store";

type HandledCommands =
  | "getAppStatus"
  | "runColdStart"
  | "getSettings"
  | "themePreference"
  | "getUiAppearance"
  | "updateUiAppearance"
  | "resizeDesktopWidget"
  | "moveDesktopWidget"
  | "saveSettings"
  | "importOpml"
  | "testApiConnectivity"
  | "testFreeServices"
  | "discoverFreeLlmEndpoints"
  | "resetFreeServiceCooldowns"
  | "checkChromeBridge"
  | "checkDitingUpdate"
  | "triggerPlatformLogin"
  | "listJobRuns"
  | "openExternalPath"
  | "pickDirectory"
  | "syncSocialBookmarks"
  | "getStorageDirectories"
  | "updateStorageDirectory"
  | "restartApp"
  | "cancelCollectionTask"
  | "dismissChromeDisconnectDialog";

export function createSettingsHandlers(store: PreviewStore): Pick<TransportAdapter, HandledCommands> {
  return {
    async getAppStatus() {
      const activePersona = store.previewPersonaVersions.find((v) => v.is_active) ?? null;
      return {
        initialized: true,
        interests_ready: store.previewInterests.directions.some((d) => d.nodes.length > 0),
        interest_gen_running: false,
        interest_gen_queued: 0,
        interest_gen_stage: null,
        data_dir: store.previewStorageDirs.current_path,
        corpus_count: 67,
        wiki_page_count: Object.keys(store.previewWikiPages).length,
        unread_feed_count: store.previewFeed.filter((i) => !i.is_bookmark && i.read_state === "unread").length,
        syncing: false,
        sync_stage: null,
        sync_progress_pct: null,
        active_search_running: false,
        active_search_stage: null,
        active_search_progress_pct: null,
        bookmark_sync_running: false,
        bookmark_sync_stage: null,
        bookmark_sync_progress_pct: null,
        persona_evolve_running: false,
        active_persona_version: activePersona ? activePersona.version : null,
        effective_interactions_since_persona: store.effectiveInteractionsSincePersona,
        next_scheduled_sync: "明日 07:00",
        last_sync_at: `${store.today}T07:06:00Z`,
        chrome_bridge_connected: true,
        diting_running: true,
        diting_version: "0.18.2",
        diting_source: "bundled",
        extension_connected: true,
        chrome_unauthenticated_platforms: [],
        pending_chrome_disconnect_dialog: false,
        content_translation: createDefaultTranslationStatus(),
      };
    },

    async runColdStart(req) {
      return {
        job_id: `job-cold-${Date.now()}`,
        ingested_docs: 67,
        bookmark_items: req.include_bookmarks ? 142 : 0,
        directions_created: store.previewInterests.directions.length,
        wiki_pages_created: Object.keys(store.previewWikiPages).length,
      };
    },

    async getSettings() {
      return structuredClone(store.previewSettings);
    },

    async themePreference(theme) {
      if (theme) {
        store.previewSettings.theme = theme;
        store.emitLocalEvent("ui_prefs_updated", store.currentUiPrefs());
      }
      return store.previewSettings.theme;
    },

    async getUiAppearance() {
      return store.currentUiPrefs();
    },

    async updateUiAppearance(req) {
      if (req.theme != null) store.previewSettings.theme = req.theme;
      if (req.locale != null) store.previewLocale = req.locale;
      if (req.tray_enabled != null) store.previewSettings.tray_enabled = req.tray_enabled;
      if (req.desktop_widget_enabled != null) {
        store.previewSettings.desktop_widget_enabled = req.desktop_widget_enabled;
      }
      if (req.ui_font_family != null) store.previewSettings.ui_font_family = req.ui_font_family;
      if (req.ui_font_size != null) {
        store.previewSettings.ui_font_size = Math.min(18, Math.max(11, req.ui_font_size));
      }
      if (req.widget_font_family != null) {
        store.previewSettings.widget_font_family = req.widget_font_family;
      }
      if (req.widget_font_size != null) {
        store.previewSettings.widget_font_size = Math.min(24, Math.max(11, req.widget_font_size));
      }
      if (req.widget_feed_mode != null) {
        store.previewSettings.widget_feed_mode =
          req.widget_feed_mode === "recommended" ? "recommended" : "all";
      }
      if (req.widget_page_interval_secs != null) {
        store.previewSettings.widget_page_interval_secs = Math.min(
          300,
          Math.max(2, Math.round(req.widget_page_interval_secs))
        );
      }
      if (req.reset_widget_bounds) {
        store.previewWidgetBounds = { x: null, y: null, width: 360, height: 438 };
      }
      const { minWidth, minHeight } = computeWidgetMinSize(store.previewSettings.widget_font_size ?? 14);
      store.previewWidgetBounds.width = Math.max(minWidth, store.previewWidgetBounds.width);
      store.previewWidgetBounds.height = Math.max(minHeight, store.previewWidgetBounds.height);
      const snapshot = store.currentUiPrefs();
      store.emitLocalEvent("ui_prefs_updated", snapshot);
      return snapshot;
    },

    async resizeDesktopWidget(req) {
      const { minWidth, minHeight } = computeWidgetMinSize(store.previewSettings.widget_font_size ?? 14);
      store.previewWidgetBounds.width = Math.max(minWidth, req.width ?? store.previewWidgetBounds.width);
      store.previewWidgetBounds.height = Math.max(minHeight, req.height ?? store.previewWidgetBounds.height);
      return store.currentUiPrefs();
    },

    async moveDesktopWidget(req) {
      if (!store.previewDragAnchor || store.previewDragAnchor.seq !== req.drag_seq) {
        store.previewDragAnchor = {
          seq: req.drag_seq,
          x: store.previewWidgetBounds.x ?? 40,
          y: store.previewWidgetBounds.y ?? 48,
        };
      }
      const nx = store.previewDragAnchor.x + (req.dx ?? 0);
      const ny = store.previewDragAnchor.y + (req.dy ?? 0);
      if (req.persist) {
        store.previewWidgetBounds.x = nx;
        store.previewWidgetBounds.y = ny;
        store.previewDragAnchor = null;
      }
      return store.currentUiPrefs();
    },

    async saveSettings(settings) {
      const splitDeeplxUrls = (raw: string[] | null | undefined): string[] =>
        (raw ?? [])
          .flatMap((s) => s.split(/[,\n]/))
          .map((s) => s.trim())
          .filter(Boolean);
      const allShareOriginWith = (next: string[], prev: string[]): boolean => {
        if (next.length === 0 || prev.length === 0) return false;
        try {
          const prevOrigins = new Set(prev.map((u) => new URL(u).origin));
          return next.every((u) => prevOrigins.has(new URL(u).origin));
        } catch {
          return false;
        }
      };

      const incoming = structuredClone(settings);
      const normalizedDeeplxUrls = splitDeeplxUrls(incoming.deeplx_urls);
      const hasNewDeeplxToken = Boolean(incoming.deeplx_token_input?.trim());
      const deeplxTokenConfigured = hasNewDeeplxToken
        ? true
        : normalizedDeeplxUrls.length > 0 &&
            allShareOriginWith(normalizedDeeplxUrls, store.previewSettings.deeplx_urls)
          ? Boolean(store.previewSettings.deeplx_token_configured)
          : false;
      const clamped: SettingsConfig_Serialize = {
        ...store.previewSettings,
        ...incoming,
        rss_feeds: incoming.rss_feeds.map((f) => ({
          ...f,
          category: f.category ?? null,
          last_sync_at: f.last_sync_at ?? null,
          last_error: f.last_error ?? null,
          profile_route: f.profile_route ?? null,
        })),
        active_search_platforms: incoming.active_search_platforms.map((p) => ({
          ...p,
          profile_route: p.profile_route ?? null,
        })),
        bookmark_platforms: incoming.bookmark_platforms.map((p) => ({
          ...p,
          profile_route: p.profile_route ?? null,
        })),
        bookmark_platform_stats: (
          incoming.bookmark_platform_stats ?? store.previewSettings.bookmark_platform_stats
        ).map((s) => ({
          ...s,
          remote_total: s.remote_total ?? null,
        })),
        max_bookmarks_per_platform: Math.max(1, Math.min(500, incoming.max_bookmarks_per_platform)),
        recommendation: incoming.recommendation
          ? {
              prefilter_budget_k:
                incoming.recommendation.prefilter_budget_k ??
                store.previewSettings.recommendation.prefilter_budget_k,
              rerank_budget_m: incoming.recommendation.rerank_budget_m,
              rank_weights: {
                ...store.previewSettings.recommendation.rank_weights,
                ...incoming.recommendation.rank_weights,
              },
              feedback_weights: {
                ...store.previewSettings.recommendation.feedback_weights,
                ...incoming.recommendation.feedback_weights,
              },
            }
          : store.previewSettings.recommendation,
        llm_api_key_configured: incoming.llm_api_key_configured || Boolean(incoming.llm_api_key_input),
        asr_api_key_configured: incoming.asr_api_key_configured || Boolean(incoming.asr_api_key_input),
        llm_api_key_input: undefined,
        asr_api_key_input: undefined,
        local_llm_api_key_input: undefined,
        local_asr_api_key_input: undefined,
        local_llm_last_error: incoming.local_llm_last_error ?? undefined,
        local_asr_last_error: incoming.local_asr_last_error ?? undefined,
        deeplx_urls: normalizedDeeplxUrls,
        deeplx_token_configured: deeplxTokenConfigured,
        deeplx_token_input: undefined,
        free_service_health: {
          ...store.previewSettings.free_service_health,
          ...(incoming.free_service_health ?? {}),
          deeplx_active: normalizedDeeplxUrls.length > 0,
        },
      };
      store.previewSettings = clamped;
      return structuredClone(store.previewSettings);
    },

    async importOpml(req) {
      const matches = [...(req.opml_xml ?? "").matchAll(/xmlUrl="([^"]+)"/g)];
      let added = 0;
      for (const m of matches) {
        const url = m[1];
        if (!store.previewSettings.rss_feeds.some((f) => f.xml_url === url)) {
          store.previewSettings.rss_feeds.push({
            id: `rss-${Date.now()}-${added}`,
            title: url.replace(/^https?:\/\//, "").slice(0, 36),
            xml_url: url,
            category: "Imported",
            enabled: true,
            last_sync_at: null,
            last_error: null,
            profile_route: null,
          });
          added += 1;
        }
      }
      return { imported_count: added, total_feeds: store.previewSettings.rss_feeds.length };
    },

    async testApiConnectivity(req) {
      const isLocal = req?.target_tier === "local";
      return {
        llm_ok: true,
        llm_latency_ms: isLocal ? (req?.llm_model ? 65 : null) : 420,
        llm_message: isLocal
          ? req?.llm_model
            ? `本地 ${req.llm_model} 响应正常`
            : "未配置（自动使用外部模型）"
          : `${req?.llm_model?.trim() || store.previewSettings.llm_model} 响应正常`,
        asr_ok: true,
        asr_latency_ms: isLocal ? (req?.asr_model ? 48 : null) : 280,
        asr_message: isLocal
          ? req?.asr_model
            ? `本地 ${req.asr_model} 响应正常`
            : "未配置（自动使用外部模型）"
          : `${req?.asr_model?.trim() || store.previewSettings.asr_model} 鉴权正常`,
        embedder_ok: true,
        embedder_latency_ms: 14,
        embedder_message: "本地 CPU 向量编码器就绪：blink-multilingual-64M-int8（256维）",
      };
    },

    async testFreeServices(req) {
      const draftUrls = (req?.deeplx_urls ?? store.previewSettings.deeplx_urls)
        .flatMap((s) => s.split(/[,\n]/))
        .map((s) => s.trim())
        .filter(Boolean);
      const useDeeplx = draftUrls.length > 0;
      const llmEnabled = store.previewSettings.free_llm_fallback_enabled;
      return {
        translate_ok: true,
        translate_latency_ms: useDeeplx ? 92 : 185,
        translate_tier: useDeeplx ? "tier1" : "tier2",
        translate_provider: useDeeplx ? "self_hosted_deeplx" : "google_translate",
        translate_message: useDeeplx
          ? `自建 DeepLX 响应正常（${draftUrls[0]}）`
          : "免费网页翻译引擎响应正常",
        llm_ok: llmEnabled,
        llm_latency_ms: llmEnabled ? 310 : null,
        llm_tier: llmEnabled ? "primary" : null,
        llm_provider: llmEnabled ? "free_ai" : null,
        llm_message: llmEnabled ? "免费 LLM 主力池响应正常" : "已关闭免费 LLM 兜底",
      };
    },

    async discoverFreeLlmEndpoints() {
      const health = structuredClone(store.previewSettings.free_service_health);
      return {
        not_modified: false,
        candidates_found: 12,
        probed_count: 4,
        active_count: health.free_llm_discovered_count,
        health,
      };
    },

    async resetFreeServiceCooldowns() {
      store.previewSettings = {
        ...store.previewSettings,
        free_service_health: {
          ...store.previewSettings.free_service_health,
          free_translate_available_count: 21,
          free_translate_cooling_count: 0,
          free_llm_available_count: 7,
          free_llm_cooling_count: 0,
        },
      };
      return structuredClone(store.previewSettings.free_service_health);
    },

    async checkChromeBridge() {
      return {
        connected: true,
        endpoint: "http://127.0.0.1:19825",
        extension_version: "1.4.2",
        diting_running: true,
        diting_version: "0.18.2",
        diting_source: "bundled",
        extension_connected: true,
        diting_auto_update: store.previewSettings.diting_auto_update,
        platforms: [
          { platform: "twitter", logged_in: true, account_hint: "@dfbb", message: "会话有效" },
          { platform: "zhihu", logged_in: true, account_hint: "知乎已登录", message: "会话有效" },
          { platform: "weibo", logged_in: false, account_hint: null, message: "需要登录微博以同步收藏" },
          { platform: "reddit", logged_in: true, account_hint: "u/dfbb", message: "会话有效" },
        ],
        checked_at: new Date().toISOString(),
      };
    },

    async checkDitingUpdate() {
      return {
        current_version: "0.18.2",
        latest_version: "0.18.2",
        update_available: false,
        applied: false,
        hot_swapped: false,
        message: "当前已是最新版本 v0.18.2",
      };
    },

    async triggerPlatformLogin(req) {
      return {
        platform: req.platform,
        started: true,
        logged_in: true,
        message: `已在 Chrome 打开 ${req.platform} 登录页并刷新登录态`,
      };
    },

    async listJobRuns() {
      return [
        {
          id: "job-102",
          job_kind: "daily_sync",
          started_at: `${store.today}T07:00:02Z`,
          finished_at: `${store.today}T07:05:44Z`,
          status: "succeeded",
          stats_summary: "RSS 119 源 + 6 平台搜索 + 4 平台收藏，去重后 29 条，入选池 3 条",
          error_summary: null,
        },
        {
          id: "job-101",
          job_kind: "wiki_evolve",
          started_at: `${store.today}T07:14:50Z`,
          finished_at: `${store.today}T07:15:12Z`,
          status: "succeeded",
          stats_summary: "更新 1 篇 Wiki 页面，提交 git2 commit a4f81c2",
          error_summary: null,
        },
      ];
    },

    async openExternalPath(req) {
      if (
        typeof window !== "undefined" &&
        (req.target.startsWith("http://") || req.target.startsWith("https://"))
      ) {
        window.open(req.target, "_blank", "noopener,noreferrer");
      }
      return null;
    },

    async pickDirectory() {
      return null;
    },

    async syncSocialBookmarks(req) {
      return {
        fetched_count: 12,
        total_bookmarks: 42,
        bridge_connected: true,
        interest_gen_enqueued: true,
        interest_gen_queued_behind_active: false,
        message: req?.reset_existing
          ? "已清空旧收藏并重新抓取 12 条收藏（累计 42 条）"
          : "已抓取 12 条新收藏（累计 42 条）",
      };
    },

    async getStorageDirectories() {
      return structuredClone(store.previewStorageDirs);
    },

    async updateStorageDirectory(req) {
      const trimmed = req.new_path?.trim() || null;
      const nextPath = trimmed ?? store.previewStorageDirs.default_path;
      const isCustom = Boolean(trimmed && trimmed !== store.previewStorageDirs.default_path);
      store.previewStorageDirs = {
        ...store.previewStorageDirs,
        current_path: nextPath,
        is_custom: isCustom,
        subdirectories: buildPreviewSubdirectories(nextPath),
      };
      const movedItemsCount = req.move_existing_contents ? 12 : 0;
      return {
        directories: structuredClone(store.previewStorageDirs),
        app_status: {
          initialized: true,
          interests_ready: store.previewInterests.directions.some((d) => d.nodes.length > 0),
          interest_gen_running: false,
          interest_gen_queued: 0,
          interest_gen_stage: null,
          data_dir: store.previewStorageDirs.current_path,
          corpus_count: 67,
          wiki_page_count: Object.keys(store.previewWikiPages).length,
          unread_feed_count: store.previewFeed.filter((i) => !i.is_bookmark && i.read_state === "unread").length,
          syncing: false,
          sync_stage: null,
          sync_progress_pct: null,
          active_search_running: false,
          active_search_stage: null,
          active_search_progress_pct: null,
          bookmark_sync_running: false,
          bookmark_sync_stage: null,
          bookmark_sync_progress_pct: null,
          persona_evolve_running: false,
          active_persona_version:
            store.previewPersonaVersions.find((v) => v.is_active)?.version ?? null,
          effective_interactions_since_persona: store.effectiveInteractionsSincePersona,
          next_scheduled_sync: "明日 07:00",
          last_sync_at: `${store.today}T07:06:00Z`,
          chrome_bridge_connected: true,
          diting_running: true,
          diting_version: "0.18.2",
          diting_source: "bundled",
          extension_connected: true,
          chrome_unauthenticated_platforms: [],
          pending_chrome_disconnect_dialog: false,
          content_translation: createDefaultTranslationStatus(),
        },
        settings: structuredClone(store.previewSettings),
        moved_items_count: movedItemsCount,
        requires_restart: store.previewStorageDirs.requires_restart,
        restarting: Boolean(store.previewStorageDirs.requires_restart && req.restart_if_needed),
        message: req.move_existing_contents
          ? `已将数据主目录切换至 ${nextPath}（已迁移 ${movedItemsCount} 项内容）`
          : `已将数据主目录切换至 ${nextPath}（未移动原目录内容）`,
      };
    },

    async restartApp() {
      if (typeof window !== "undefined") window.location.reload();
      return null;
    },

    async cancelCollectionTask(req) {
      if (req.task === "cold_start") {
        store.emitLocalEvent("interest_generation_event", {
          kind: "cancelled",
          stage: "cancelled",
          detail: "已手动中断冷启动/关注点生成",
          completed: 0,
          total: 0,
          queued_count: 0,
          directions_count: store.previewInterests.directions.length,
          nodes_count:
            store.previewInterests.custom_keywords.length +
            store.previewInterests.directions.reduce((sum, d) => sum + d.nodes.length, 0),
          interests_ready:
            store.previewInterests.custom_keywords.length > 0 ||
            store.previewInterests.directions.some((d) => d.nodes.length > 0),
        });
      } else if (req.task === "rss_sync") {
        store.emitLocalEvent("sync_progress", {
          job_id: `cancel-${Date.now()}`,
          stage: "cancelled",
          detail: "已手动中断 RSS 采集",
          completed: 0,
          total: 0,
        });
      } else {
        store.emitLocalEvent("active_search_progress", {
          job_id: `cancel-${Date.now()}`,
          stage: "cancelled",
          detail: "已手动中断 6 平台主动搜索",
          completed: 0,
          total: 0,
        });
      }
      return {
        task: req.task,
        cancelled: true,
        message: "已发送中断信号",
      };
    },

    async dismissChromeDisconnectDialog() {
      return null;
    },

  };
}
