import type { InvokeOptions } from "@tauri-apps/api/core";
import type {
  FeedFilterRequest_Deserialize,
  FeedItemDto_Serialize,
  ReadState,
  SubmitFeedbackResult_Serialize,
  TextDiffLineDto,
  UiPrefsDto_Serialize,
  VersionDiffDto,
  WidgetOpenItemEvent,
  commands,
} from "../bindings";
import { getTodayLocalDate } from "../desktopShell";
import type {
  AnomalyNotificationEvent,
  ContentTranslationEvent,
  GuiFeedReadStateEvent,
  InterestGenerationEvent,
  JobErrorEvent,
  PersonaEvolvedEvent,
  PiApprovalRequestEvent,
  PiChatEvent,
  StudioEvent,
  SyncProgressEvent,
  WikiEvolvedEvent,
} from "../types";
import { createInitialPreviewState, type PreviewStateData } from "./fixtures";

type StripOptions<F> = F extends (...args: [...infer A, InvokeOptions?]) => infer R
  ? (...args: A) => R
  : F;

export type TransportAdapter = {
  [K in keyof typeof commands]: StripOptions<(typeof commands)[K]>;
};

export type PreviewEventMap = {
  sync_progress: SyncProgressEvent;
  active_search_progress: SyncProgressEvent;
  bookmark_sync_progress: SyncProgressEvent;
  wiki_evolved: WikiEvolvedEvent;
  pi_chat_event: PiChatEvent;
  pi_approval_request: PiApprovalRequestEvent;
  studio_event: StudioEvent;
  job_error: JobErrorEvent;
  interest_generation_event: InterestGenerationEvent;
  ui_prefs_updated: UiPrefsDto_Serialize;
  rss_feed_cleared: null;
  rss_sources_changed: null;
  widget_item_read: string;
  gui_feed_read_state: GuiFeedReadStateEvent;
  widget_open_feed_item: WidgetOpenItemEvent;
  feed_titles_translated: number;
  content_translation_progress: ContentTranslationEvent;
  anomaly_notification: AnomalyNotificationEvent;
  chrome_disconnect_prompt: null;
  local_model_health_changed: null;
  persona_evolved: PersonaEvolvedEvent;
  "open-settings": null;
  "menu-navigate-view": string;
  "menu-toggle-sidebar": null;
  "menu-open-shortcuts": null;
};

export type PreviewEventEmitter = <K extends keyof PreviewEventMap>(
  event: K,
  payload: PreviewEventMap[K]
) => void;

export const MAX_RETAINED_VERSIONS = 30;

export function computeLineDiff(
  fromVersion: number,
  toVersion: number,
  fromText: string,
  toText: string
): VersionDiffDto {
  const oldLines = fromText.split("\n");
  const newLines = toText.split("\n");
  const lines: TextDiffLineDto[] = [];
  const maxLen = Math.max(oldLines.length, newLines.length);
  for (let i = 0; i < maxLen; i += 1) {
    const a = oldLines[i];
    const b = newLines[i];
    if (a === b && a !== undefined) {
      lines.push({ kind: "unchanged", text: a });
    } else {
      if (a !== undefined) lines.push({ kind: "removed", text: a });
      if (b !== undefined) lines.push({ kind: "added", text: b });
    }
  }
  return { from_version: fromVersion, to_version: toVersion, lines };
}

export interface PreviewStore extends PreviewStateData {
  emitLocalEvent: PreviewEventEmitter;
  currentUiPrefs(): UiPrefsDto_Serialize;
  isBlocked(item: FeedItemDto_Serialize): boolean;
  syncSourceBlockRule(sourceId: string, blocked: boolean): void;
  getPoolOrdered(feedDate: string | null): FeedItemDto_Serialize[];
  applyFeedbackAdjustmentAndReorder(item: FeedItemDto_Serialize): FeedItemDto_Serialize[];
  buildFeedbackResult(
    item: FeedItemDto_Serialize,
    recorded: boolean,
    modelUpdated: boolean,
    reordered: boolean,
    wikiEnqueued: boolean,
    poolOrder: FeedItemDto_Serialize[] | null
  ): SubmitFeedbackResult_Serialize;
  readStateFromVote(item: FeedItemDto_Serialize): ReadState;
  filterFeed(filter: FeedFilterRequest_Deserialize): FeedItemDto_Serialize[];
}

export function createPreviewStore(emitLocalEvent: PreviewEventEmitter): PreviewStore {
  const today = getTodayLocalDate();
  const state = createInitialPreviewState(today);
  const store: PreviewStore = {
    ...state,
    emitLocalEvent,
    currentUiPrefs() {
      return {
        theme: store.previewSettings.theme,
        locale: store.previewLocale,
        tray_enabled: store.previewSettings.tray_enabled,
        desktop_widget_enabled: store.previewSettings.desktop_widget_enabled,
        widget_x: store.previewWidgetBounds.x,
        widget_y: store.previewWidgetBounds.y,
        widget_width: store.previewWidgetBounds.width,
        widget_height: store.previewWidgetBounds.height,
        ui_font_family: store.previewSettings.ui_font_family,
        ui_font_size: store.previewSettings.ui_font_size,
        widget_font_family: store.previewSettings.widget_font_family,
        widget_font_size: store.previewSettings.widget_font_size,
        widget_feed_mode: store.previewSettings.widget_feed_mode,
        widget_page_interval_secs: store.previewSettings.widget_page_interval_secs,
      };
    },
    isBlocked(item) {
      if (store.previewBlockRules.length === 0) return false;
      const topicValues = item.topics.map((t) => t.toLowerCase());
      return store.previewBlockRules.some((rule) => {
        if (rule.kind === "source") return rule.value === item.source_id;
        return topicValues.includes(rule.value.toLowerCase());
      });
    },
    syncSourceBlockRule(sourceId, blocked) {
      if (blocked) {
        if (!store.previewBlockRules.some((r) => r.kind === "source" && r.value === sourceId)) {
          store.previewBlockRules = [
            ...store.previewBlockRules,
            {
              id: `blk-${Date.now()}-${store.previewBlockRules.length + 1}`,
              kind: "source",
              value: sourceId,
              label: null,
              created_at: new Date().toISOString(),
            },
          ];
        }
      } else {
        store.previewBlockRules = store.previewBlockRules.filter(
          (r) => !(r.kind === "source" && r.value === sourceId)
        );
      }
    },
    getPoolOrdered(feedDate) {
      return store.previewFeed
        .filter(
          (i) => !i.is_bookmark && i.in_pool && !store.isBlocked(i) && (!feedDate || i.feed_date === feedDate)
        )
        .sort((a, b) => {
          const aUnread = a.read_state === "unread" ? 0 : 1;
          const bUnread = b.read_state === "unread" ? 0 : 1;
          if (aUnread !== bUnread) return aUnread - bUnread;
          return (b.rank_score ?? 0) - (a.rank_score ?? 0);
        })
        .map((i) => ({ ...i }));
    },
    applyFeedbackAdjustmentAndReorder(item) {
    // Adjust only local preview interest signal on the affected item / shared-topic peers
    // so feedback visibly reorders the pool while preserving exact pool membership.
    const delta =
      item.vote_state === "like"
        ? 0.08
        : item.vote_state === "dislike"
          ? -0.2
          : item.vote_state === "not_interested"
            ? -0.35
            : item.vote_state === "disagree"
              ? 0.02
              : item.bookmarked_in_app
                ? 0.06
                : item.effective_read
                  ? 0.04
                  : 0;
    if (delta !== 0) {
      const topicSet = new Set(item.topics.map((t) => t.toLowerCase()));
      for (const peer of store.previewFeed) {
        if (peer.is_bookmark || !peer.in_pool) continue;
        const sharesTopic =
          peer.id === item.id || peer.topics.some((t) => topicSet.has(t.toLowerCase()));
        if (!sharesTopic) continue;
        const nextLocal = Math.min(
          1,
          Math.max(0, (peer.score_local_interest ?? 0.5) + (peer.id === item.id ? delta : delta * 0.5))
        );
        const nextPenalty =
          item.vote_state === "not_interested" && peer.id !== item.id
            ? Math.min(0.3, (peer.score_penalty ?? 0) + 0.15)
            : peer.score_penalty ?? 0;
        peer.score_local_interest = Number(nextLocal.toFixed(4));
        peer.score_penalty = Number(nextPenalty.toFixed(4));
        const base =
          0.25 * (peer.score_quality ?? 0) +
          0.3 * nextLocal +
          0.25 * (peer.score_llm_semantic ?? 0) +
          0.1 * (peer.score_info_gain ?? 0) +
          0.1 * (peer.score_explore ?? 0);
        peer.rank_score = Number(
          Math.max(0, base * (peer.score_freshness ?? 1) - nextPenalty).toFixed(4)
        );
      }
    }
    return store.getPoolOrdered(item.feed_date);
    },
    buildFeedbackResult(item, recorded, modelUpdated, reordered, wikiEnqueued, poolOrder) {
      return {
      item_id: item.id,
      recorded,
      read_state: item.read_state,
      vote_state: item.vote_state,
      bookmarked_in_app: item.bookmarked_in_app,
      effective_read: item.effective_read,
      dwell_secs: item.dwell_secs,
      scroll_progress: item.scroll_progress,
      model_updated: modelUpdated,
      reordered,
      wiki_enqueued: wikiEnqueued,
      pool_order: poolOrder,
    };
    },
    readStateFromVote(item) {
      if (item.vote_state) return item.vote_state;
    if (item.effective_read || item.clicked_at) return "read";
    return "unread";
    },
    filterFeed(filter) {
      let items: FeedItemDto_Serialize[];
    if (filter.tab === "bookmarks") {
      items = store.previewFeed.filter((i) => i.is_bookmark || i.bookmarked_in_app);
    } else {
      items = store.previewFeed.filter((i) => !i.is_bookmark && !store.isBlocked(i));
      if (filter.date) {
        items = items.filter((i) => !i.feed_date || i.feed_date === filter.date);
      }
      if (filter.tab === "recommended") {
        items = store.getPoolOrdered(filter.date ?? null);
      } else if (filter.tab === "unread") {
        items = store.getPoolOrdered(filter.date ?? null).filter((i) => i.read_state === "unread");
      } else if (filter.tab === "high_gain") {
        items = items.filter((i) => (i.score_info_gain ?? 0) >= 0.75);
      } else if (filter.tab === "active_search") {
        items = items.filter((i) => i.platform.toLowerCase() !== "rss");
      }
    }
    if (filter.unread_only) {
      items = items.filter((i) => i.read_state === "unread");
    }
    if (filter.feedback) {
      const fb = filter.feedback.toLowerCase();
      items = items.filter((i) => i.vote_state === fb || i.read_state === fb);
    }
    if (filter.platform && filter.platform.trim()) {
      const target = filter.platform.trim().toLowerCase();
      items = items.filter((i) => i.platform.toLowerCase() === target);
    }
    if (filter.query && filter.query.trim()) {
      const q = filter.query.toLowerCase();
      items = items.filter(
        (i) =>
          i.title.toLowerCase().includes(q) ||
          (i.translated_title?.toLowerCase().includes(q) ?? false) ||
          i.summary_md.toLowerCase().includes(q) ||
          i.raw_text.toLowerCase().includes(q) ||
          (i.translated_text?.toLowerCase().includes(q) ?? false)
      );
    }
    const start = filter.offset ?? 0;
    return items.slice(start, start + (filter.limit ?? 100)).map((i) => ({ ...i }));
    },
  };
  return store;
}
