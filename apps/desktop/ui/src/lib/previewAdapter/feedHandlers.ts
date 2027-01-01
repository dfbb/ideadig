import type { BlockRuleDto_Serialize, VoteStateDto, WidgetOpenItemEvent } from "../bindings";
import type { ContentTranslationStatus } from "../types";
import { createDefaultTranslationStatus } from "./fixtures";
import type { PreviewStore, TransportAdapter } from "./store";

type HandledCommands =
  | "triggerDailySync"
  | "listFeed"
  | "recordFeedExposure"
  | "recordWidgetClick"
  | "recordReadingProgress"
  | "submitFeedback"
  | "listBlockRules"
  | "addBlockRule"
  | "removeBlockRule"
  | "hydrateItem"
  | "loadComments"
  | "openWidgetItemInMain"
  | "markFeedItemReadQuiet"
  | "listBookmarkTree"
  | "getFeedItemDetail"
  | "getItemFilterLog"
  | "clearFetchedFeed"
  | "clearFetchedActiveSearch"
  | "triggerActiveSearch"
  | "listRssDirectoryTree"
  | "translateItem"
  | "triggerContentTranslation"
  | "pauseContentTranslation";

export function createFeedHandlers(store: PreviewStore): Pick<TransportAdapter, HandledCommands> {
  return {
    async triggerDailySync() {
      const jobId = `job-sync-${Date.now()}`;
      store.emitLocalEvent("sync_progress", {
        job_id: jobId,
        stage: "prefilter",
        detail: "向量初筛（blink-multilingual-64M-int8）截断候选",
        completed: 1,
        total: 3,
      });
      await new Promise((r) => setTimeout(r, 120));
      store.emitLocalEvent("sync_progress", {
        job_id: jobId,
        stage: "rerank",
        detail: "理解与评分 / 粗排 / 精排完成",
        completed: 2,
        total: 3,
      });
      await new Promise((r) => setTimeout(r, 120));
      store.emitLocalEvent("sync_progress", {
        job_id: jobId,
        stage: "同步完成",
        detail: "入池 3 条高增量文章",
        completed: 3,
        total: 3,
      });
      return {
        job_id: jobId,
        fetched_total: 48,
        clustered_total: 29,
        selected_total: 3,
        new_bookmarks: 1,
      };
    },

    async listFeed(filter) {
      return store.filterFeed(filter);
    },

    async recordFeedExposure(req) {
      const item = store.previewFeed.find((i) => i.id === req.item_id);
      if (!item || (req.visible_secs ?? 0) < 1) {
        return { item_id: req.item_id, recorded: false };
      }
      const date = req.date || store.today;
      const key = `${date}:${req.item_id}`;
      if (store.exposureKeys.has(key)) {
        return { item_id: req.item_id, recorded: false };
      }
      store.exposureKeys.add(key);
      item.exposed_at = new Date().toISOString();
      return { item_id: req.item_id, recorded: true };
    },

    async recordWidgetClick(itemId) {
      const item = store.previewFeed.find((i) => i.id === itemId);
      if (!item) return false;
      const changed = !item.widget_clicked;
      item.widget_clicked = true;
      if (!item.clicked_at) item.clicked_at = new Date().toISOString();
      // Keep main-window read_state strictly isolated (do not mutate read_state or emit gui_feed_read_state).
      return changed;
    },

    async recordReadingProgress(req) {
      const item = store.previewFeed.find((i) => i.id === req.item_id);
      if (!item) {
        throw new Error(`未找到文章：${req.item_id}`);
      }
      if (!req.window_focused || !req.page_visible) {
        return store.buildFeedbackResult(item, false, false, false, false, null);
      }
      const nextDwell = Math.max(item.dwell_secs ?? 0, req.dwell_secs ?? 0);
      const nextScroll = Math.max(item.scroll_progress ?? 0, req.scroll_progress ?? 0);
      item.dwell_secs = nextDwell;
      item.scroll_progress = nextScroll;
      const threshold = Math.max(15, (req.estimated_read_secs ?? 60) * 0.3);
      const crossedEffective =
        !item.effective_read && (nextDwell >= threshold || nextScroll >= 0.6);
      if (crossedEffective) {
        item.effective_read = true;
        item.read_state = store.readStateFromVote(item);
        store.effectiveInteractionsSincePersona += 1;
        store.emitLocalEvent("gui_feed_read_state", { item_id: item.id, read_state: item.read_state });
        const poolOrder = item.in_pool ? store.applyFeedbackAdjustmentAndReorder(item) : null;
        return store.buildFeedbackResult(
          item,
          true,
          true,
          Boolean(poolOrder),
          (item.score_info_gain ?? 0) >= 0.75,
          poolOrder
        );
      }
      return store.buildFeedbackResult(item, true, false, false, false, null);
    },

    async submitFeedback(req) {
      const item = store.previewFeed.find((i) => i.id === req.item_id);
      if (!item) {
        throw new Error(`未找到文章：${req.item_id}`);
      }
      const prevVote = item.vote_state;
      let nextVote: VoteStateDto | null = prevVote;
      if (req.action === "like" || req.action === "dislike" || req.action === "not_interested" || req.action === "disagree") {
        nextVote = req.action;
      } else if (req.action === "clear_vote") {
        nextVote = null;
      } else if (req.action === "bookmark") {
        item.bookmarked_in_app = true;
      } else if (req.action === "unbookmark") {
        item.bookmarked_in_app = false;
      } else if (req.action === "click") {
        if (!item.clicked_at) item.clicked_at = new Date().toISOString();
      }
      item.vote_state = nextVote;
      item.read_state = store.readStateFromVote(item);
      if (req.action !== "click" && req.action !== "clear_vote" && req.action !== "unbookmark") {
        store.effectiveInteractionsSincePersona += 1;
      }
      store.emitLocalEvent("gui_feed_read_state", { item_id: item.id, read_state: item.read_state });
      const poolOrder = item.in_pool ? store.applyFeedbackAdjustmentAndReorder(item) : null;
      const wikiEnqueued = req.action === "like" || req.action === "disagree";
      return store.buildFeedbackResult(item, true, true, Boolean(poolOrder), wikiEnqueued, poolOrder);
    },

    async listBlockRules(kind) {
      if (!kind) return store.previewBlockRules.map((r) => ({ ...r }));
      return store.previewBlockRules.filter((r) => r.kind === kind).map((r) => ({ ...r }));
    },

    async addBlockRule(req) {
      const normalized = req.value.trim();
      const existing = store.previewBlockRules.find((r) => {
        if (r.kind !== req.kind) return false;
        return req.kind === "source"
          ? r.value === normalized
          : r.value.toLowerCase() === normalized.toLowerCase();
      });
      if (existing) {
        store.emitLocalEvent("rss_sources_changed", null);
        return { ...existing };
      }
      const rule: BlockRuleDto_Serialize = {
        id: `blk-${Date.now()}-${store.previewBlockRules.length + 1}`,
        kind: req.kind,
        value: normalized,
        label: req.label ?? null,
        created_at: new Date().toISOString(),
      };
      store.previewBlockRules = [...store.previewBlockRules, rule];
      if (req.kind === "source") {
        const src = store.previewRssSources.find((s) => s.id === normalized);
        if (src) {
          src.status = "blocked";
          src.reason = "single_block";
          src.matched_tags = [];
        }
      }
      store.emitLocalEvent("rss_sources_changed", null);
      return { ...rule };
    },

    async removeBlockRule(id) {
      const target = store.previewBlockRules.find((r) => r.id === id);
      const before = store.previewBlockRules.length;
      store.previewBlockRules = store.previewBlockRules.filter((r) => r.id !== id);
      const removed = store.previewBlockRules.length !== before;
      if (removed) {
        if (target?.kind === "source") {
          const src = store.previewRssSources.find((s) => s.id === target.value);
          if (src && src.reason === "single_block") {
            src.status = src.is_user_uploaded ? "enabled" : "silent";
            src.reason = src.is_user_uploaded ? "upload_allow" : "default_silent";
            src.matched_tags = [];
          }
        }
        store.emitLocalEvent("rss_sources_changed", null);
      }
      return removed;
    },

    async hydrateItem(req) {
      const item = store.previewFeed.find((i) => i.id === req.item_id);
      const extra = req.parse_arxiv_pdf
        ? "\n\n[PDF 深度解析摘要]\nSection 3 对比了单层摘要与四层分区在 180 天滚动更新中的误差累积曲线。"
        : "\n\n[全文补全内容]\n已完成正文抓取并更新本地缓存。";
      const full = (item?.raw_text ?? "") + extra;
      if (item) {
        item.raw_text = full;
        item.full_text_fetched = true;
      }
      return {
        item_id: req.item_id,
        full_text: full,
        full_text_fetched: true,
        char_count: full.length,
        translated_title: item?.translated_title ?? null,
        translated_text: item?.translated_text ?? null,
        can_translate: Boolean(item?.can_translate),
      };
    },

    async loadComments() {
      return [];
    },

    async openWidgetItemInMain(itemId) {
      const item = store.previewFeed.find((i) => i.id === itemId);
      if (!item) {
        throw new Error("未找到对应条目");
      }
      item.widget_clicked = true;
      const ev: WidgetOpenItemEvent = {
        item_id: item.id,
        feed_date: item.feed_date || store.today,
        target_tab: item.is_bookmark
          ? "bookmarks"
          : item.in_pool
            ? "recommended"
            : item.platform.toLowerCase() === "rss"
              ? "all"
              : "active_search",
        platform: item.platform,
      };
      store.emitLocalEvent("widget_open_feed_item", ev);
      return ev;
    },

    async markFeedItemReadQuiet(itemId, widgetOnly) {
      const item = store.previewFeed.find((i) => i.id === itemId);
      if (!item) return false;
      if (widgetOnly) {
        if (item.widget_clicked) return false;
        item.widget_clicked = true;
        return true;
      }
      if (item.read_state !== "unread") return false;
      item.read_state = "read";
      store.emitLocalEvent("widget_item_read", itemId);
      return true;
    },

    async listBookmarkTree(req) {
      const q = req.query?.trim().toLowerCase() ?? "";
      return store.previewFeed
        .filter((i) => i.is_bookmark && i.vote_state !== "dislike")
        .filter((i) => {
          if (!q) return true;
          return (
            i.title.toLowerCase().includes(q) ||
            (i.translated_title?.toLowerCase().includes(q) ?? false) ||
            i.summary_md.toLowerCase().includes(q) ||
            i.raw_text.toLowerCase().includes(q) ||
            (i.author?.toLowerCase().includes(q) ?? false)
          );
        })
        .map((i) => ({
          id: i.id,
          platform: i.platform,
          title: i.title,
          translated_title: i.translated_title,
          author: i.author,
          published_at: i.published_at,
          fetched_at: i.fetched_at,
          read_state: i.read_state,
        }));
    },

    async getFeedItemDetail(req) {
      const found = store.previewFeed.find((i) => i.id === req.item_id);
      if (!found || (!found.is_bookmark && store.isBlocked(found))) {
        throw new Error("未找到对应条目");
      }
      return { ...found };
    },

    async getItemFilterLog(req) {
      const found = req.item_id ? store.previewFeed.find((i) => i.id === req.item_id) : null;
      return {
        found: Boolean(found && !found.is_bookmark),
        log_file_path: found ? `<data_dir>/filter-logs/rss/${store.today}/${found.id}.json` : null,
        item_title: found?.title ?? null,
        canonical_url: found?.canonical_url ?? req.canonical_url ?? null,
        runs:
          found && !found.is_bookmark
            ? [
                {
                  run_id: "run-preview-1",
                  track: found.platform === "rss" ? "rss" : "active-search",
                  started_at: `${store.today}T07:02:00Z`,
                  feed_date: found.feed_date ?? store.today,
                  item_id: found.id,
                  final_outcome: found.in_pool ? "selected" : "filtered",
                  final_reason: found.recommend_reason,
                  final_profile_id: found.profile_id,
                  final_rank_score: found.rank_score,
                  log_file_path: `<data_dir>/filter-logs/rss/${store.today}/${found.id}.json`,
                  steps: [
                    {
                      stage: "prefilter",
                      stage_label: "向量初筛",
                      outcome: "pass",
                      algorithm: "blink-multilingual-64M-int8",
                      model: "blink-multilingual-64M-int8",
                      scores: [
                        {
                          key: "local_interest",
                          label: "本地兴趣分",
                          value: String(found.score_local_interest ?? 0),
                        },
                      ],
                      reason: "进入当日初筛预算 K",
                      prompt_system: null,
                      prompt_user: null,
                      raw_output: null,
                      batch_ref: null,
                      retried: false,
                      batch_error: null,
                      duration_ms: 12,
                      recorded_at: `${store.today}T07:02:01Z`,
                    },
                  ],
                },
              ]
            : [],
      };
    },

    async clearFetchedFeed() {
      const before = store.previewFeed.length;
      store.previewFeed = store.previewFeed.filter((i) => i.is_bookmark || i.platform !== "rss");
      const deleted_items = before - store.previewFeed.length;
      store.previewRssSources = store.previewRssSources.map((s) => ({
        ...s,
        last_sync_at: null,
        last_error: null,
      }));
      store.emitLocalEvent("rss_feed_cleared", null);
      return {
        deleted_items,
        reset_rss_sources: store.previewRssSources.length,
      };
    },

    async clearFetchedActiveSearch() {
      const before = store.previewFeed.length;
      store.previewFeed = store.previewFeed.filter((i) => i.is_bookmark || i.platform === "rss");
      return { deleted_items: before - store.previewFeed.length };
    },

    async triggerActiveSearch() {
      const jobId = `job-search-${Date.now()}`;
      store.emitLocalEvent("active_search_progress", {
        job_id: jobId,
        stage: "active_search",
        detail: "已启动独立线程执行 6 平台主动搜索…",
        completed: 1,
        total: 2,
      });
      await new Promise((r) => setTimeout(r, 120));
      store.emitLocalEvent("active_search_progress", {
        job_id: jobId,
        stage: "同步完成",
        detail: "6 平台主动搜索完成：获取 12 条，入池 2 条",
        completed: 1,
        total: 1,
      });
      return {
        job_id: jobId,
        started: true,
        message: "已启动独立线程执行 6 平台主动搜索",
      };
    },

    async listRssDirectoryTree(req) {
      const q = req.query?.trim().toLowerCase() ?? "";
      return store.previewFeed
        .filter((i) => !i.is_bookmark && i.platform === "rss" && !store.isBlocked(i))
        .filter((i) => {
          if (!q) return true;
          return (
            i.title.toLowerCase().includes(q) ||
            (i.translated_title?.toLowerCase().includes(q) ?? false) ||
            i.raw_text.toLowerCase().includes(q) ||
            (i.author?.toLowerCase().includes(q) ?? false)
          );
        })
        .map((i) => ({
          id: i.id,
          source_id: i.source_id,
          source_title: i.source_title ?? i.author ?? "RSS 订阅",
          feed_date: req.date,
          title: i.title,
          translated_title: i.translated_title,
          author: i.author,
          published_at: i.published_at,
          fetched_at: i.fetched_at,
          read_state: i.read_state,
          is_recommended: i.in_pool,
          url: i.canonical_url,
          widget_clicked: i.widget_clicked,
          rank_score: i.rank_score,
        }));
    },

    async translateItem(req) {
      const item = store.previewFeed.find((i) => i.id === req.item_id);
      if (!item) {
        throw new Error("未找到对应条目");
      }
      const translatedTitle = item.translated_title ?? `${item.title}（中文译文）`;
      const translatedText = item.translated_text ?? `【中文译文预览】\n\n${item.raw_text}`;
      item.translated_title = translatedTitle;
      item.translated_text = translatedText;
      item.full_text_fetched = true;
      return {
        item_id: item.id,
        translated_title: translatedTitle,
        translated_text: translatedText,
        full_text: item.raw_text,
        full_text_fetched: item.full_text_fetched,
      };
    },

    async triggerContentTranslation() {
      store.previewTranslationSeq += 1;
      const status: ContentTranslationStatus = {
        ...createDefaultTranslationStatus(),
        seq: store.previewTranslationSeq,
        phase: "done",
        run_id: `preview-tq-${Date.now()}`,
      };
      store.emitLocalEvent("content_translation_progress", {
        stage: "tq_idle",
        detail: "已全部翻译",
        level: "info",
        status,
      });
      return {
        accepted: true,
        pending: 0,
        message: "已全部翻译",
      };
    },

    async pauseContentTranslation() {
      store.previewTranslationSeq += 1;
      const status: ContentTranslationStatus = {
        ...createDefaultTranslationStatus(),
        seq: store.previewTranslationSeq,
        phase: "paused",
      };
      store.emitLocalEvent("content_translation_progress", {
        stage: "tq_paused",
        detail: "已中断内容翻译",
        level: "info",
        status,
      });
      return {
        accepted: true,
        pending: 0,
        message: "已中断内容翻译",
      };
    },
  };
}
