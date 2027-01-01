import type {
  ContentTranslationEvent,
  ContentTranslationStatus,
  InterestGenerationEvent,
  JobErrorEvent,
  PersonaEvolvedEvent,
  SyncLogEntry,
  SyncProgressEvent,
  WikiEvolvedEvent,
} from "./types";

export const BACKEND_SYNC_DONE_STAGE = "同步完成";
export const MAX_SYNC_LOGS = 400;

export type CollectionTrackKey = "rss" | "active_search" | "bookmarks";
export type InvalidationDomain = "feed" | "wiki" | "profile" | "settings";
export type DomainVersions = Record<InvalidationDomain, number>;

export interface TrackRuntimeSnapshot {
  running: boolean;
  progress: SyncProgressEvent | null;
}

export interface RuntimeEventState {
  tracks: Record<CollectionTrackKey, TrackRuntimeSnapshot>;
  interestProgress: InterestGenerationEvent | null;
  translation: ContentTranslationStatus | null;
  syncLogs: SyncLogEntry[];
  versions: DomainVersions;
}

export type RuntimeDomainEvent =
  | { type: "sync_progress"; payload: SyncProgressEvent }
  | { type: "active_search_progress"; payload: SyncProgressEvent }
  | { type: "bookmark_sync_progress"; payload: SyncProgressEvent }
  | { type: "rss_feed_cleared" }
  | { type: "rss_sources_changed" }
  | { type: "feed_titles_translated" }
  | { type: "content_translation_progress"; payload: ContentTranslationEvent }
  | { type: "wiki_evolved"; payload: WikiEvolvedEvent }
  | { type: "persona_evolved"; payload: PersonaEvolvedEvent }
  | { type: "interest_generation_event"; payload: InterestGenerationEvent }
  | { type: "local_model_health_changed" }
  | { type: "job_error"; payload: JobErrorEvent }
  | { type: "storage_directory_switched" }
  | { type: "reset_after_storage_switch"; syncing: boolean; activeSearchRunning: boolean; bookmarkSyncRunning: boolean }
  | { type: "hydrate_status"; syncing: boolean; activeSearchRunning: boolean; bookmarkSyncRunning: boolean }
  | { type: "track_started"; track: CollectionTrackKey }
  | { type: "track_start_failed"; track: CollectionTrackKey }
  | { type: "clear_interest_progress" }
  | { type: "clear_sync_logs" }
  | { type: "bump_domains"; domains: InvalidationDomain[] };

export interface RuntimeEventContext {
  timestamp: string;
  nextLogId: () => string;
}

export interface RuntimeEventEffects {
  invalidated: InvalidationDomain[];
  refreshStatus: boolean;
}

export function createInitialRuntimeEventState(): RuntimeEventState {
  return {
    tracks: {
      rss: { running: false, progress: null },
      active_search: { running: false, progress: null },
      bookmarks: { running: false, progress: null },
    },
    interestProgress: null,
    translation: null,
    syncLogs: [],
    versions: {
      feed: 0,
      wiki: 0,
      profile: 0,
      settings: 0,
    },
  };
}

export function isTrackTerminalStage(stage: string): boolean {
  return (
    stage === BACKEND_SYNC_DONE_STAGE ||
    stage === "done" ||
    stage === "completed" ||
    stage === "failed" ||
    stage === "cancelled"
  );
}

export function isTrackRefreshStage(track: CollectionTrackKey, ev: SyncProgressEvent): boolean {
  if (isTrackTerminalStage(ev.stage)) return true;
  if (track === "bookmarks") return false;
  if (track === "rss" && ev.stage === "rss_fetched") return true;
  return (
    (ev.stage === "select_pool" || ev.stage === "rerank" || ev.stage === "translate") &&
    ev.total > 0 &&
    ev.completed >= ev.total
  );
}

export function selectLatestTranslationStatus(
  current: ContentTranslationStatus | null | undefined,
  incoming: ContentTranslationStatus | null | undefined
): ContentTranslationStatus | null {
  if (!current) return incoming ?? null;
  if (!incoming) return current;
  return incoming.seq >= current.seq ? incoming : current;
}

function bumpVersions(versions: DomainVersions, domains: InvalidationDomain[]): DomainVersions {
  if (domains.length === 0) return versions;
  const next = { ...versions };
  for (const domain of domains) {
    next[domain] += 1;
  }
  return next;
}

function appendLog(logs: SyncLogEntry[], entry: SyncLogEntry): SyncLogEntry[] {
  return [...logs.slice(-(MAX_SYNC_LOGS - 1)), entry];
}

function isTrackWarnEvent(track: CollectionTrackKey, ev: SyncProgressEvent): boolean {
  if (track === "bookmarks") {
    return (
      ev.stage === "cancelled" ||
      ev.detail.includes("跳过") ||
      ev.detail.includes("失败") ||
      ev.detail.includes("未连接")
    );
  }
  if (track === "active_search") {
    return (
      ev.stage === "cancelled" ||
      ev.detail.includes("失败") ||
      ev.detail.includes("降级") ||
      ev.detail.includes("未连接") ||
      ev.detail.includes("上限")
    );
  }
  return (
    ev.stage === "cancelled" ||
    ev.detail.includes("失败") ||
    ev.detail.includes("降级") ||
    ev.detail.includes("未连接")
  );
}

function isInterestWarnEvent(ev: InterestGenerationEvent): boolean {
  return (
    ev.kind === "cancelled" ||
    ev.detail.includes("跳过") ||
    ev.detail.includes("未连接") ||
    ev.detail.includes("失败") ||
    ev.detail.includes("不存在")
  );
}

function trackCategory(track: CollectionTrackKey): SyncLogEntry["category"] {
  if (track === "active_search") return "active_search";
  if (track === "bookmarks") return "bookmark_sync";
  return "daily_sync";
}

function reduceTrackProgress(
  state: RuntimeEventState,
  track: CollectionTrackKey,
  ev: SyncProgressEvent,
  ctx: RuntimeEventContext
): { next: RuntimeEventState; effects: RuntimeEventEffects } {
  const isTerminal = isTrackTerminalStage(ev.stage);
  const isWarn = isTrackWarnEvent(track, ev);
  const invalidated: InvalidationDomain[] = [];

  if (isTerminal) {
    invalidated.push("feed");
    if (track === "rss" || track === "bookmarks") {
      invalidated.push("settings");
    }
  } else if (
    (track === "rss" || track === "active_search") &&
    ev.stage === "translate" &&
    ev.total > 0 &&
    ev.completed >= ev.total
  ) {
    invalidated.push("feed");
  }

  return {
    next: {
      ...state,
      tracks: {
        ...state.tracks,
        [track]: {
          running: !isTerminal,
          progress: ev,
        },
      },
      syncLogs: appendLog(state.syncLogs, {
        id: ctx.nextLogId(),
        timestamp: ctx.timestamp,
        job_id: ev.job_id,
        category: trackCategory(track),
        stage: ev.stage,
        detail: ev.detail,
        completed: ev.completed,
        total: ev.total,
        level: ev.stage === "failed" ? "error" : isWarn ? "warn" : "info",
      }),
      versions: bumpVersions(state.versions, invalidated),
    },
    effects: {
      invalidated,
      refreshStatus: isTerminal,
    },
  };
}

export function reduceRuntimeEvent(
  state: RuntimeEventState,
  event: RuntimeDomainEvent,
  ctx: RuntimeEventContext
): { next: RuntimeEventState; effects: RuntimeEventEffects } {
  switch (event.type) {
    case "sync_progress":
      return reduceTrackProgress(state, "rss", event.payload, ctx);
    case "active_search_progress":
      return reduceTrackProgress(state, "active_search", event.payload, ctx);
    case "bookmark_sync_progress":
      return reduceTrackProgress(state, "bookmarks", event.payload, ctx);
    case "rss_feed_cleared":
    case "rss_sources_changed": {
      const invalidated: InvalidationDomain[] = ["feed", "settings"];
      return {
        next: { ...state, versions: bumpVersions(state.versions, invalidated) },
        effects: { invalidated, refreshStatus: true },
      };
    }
    case "feed_titles_translated": {
      const invalidated: InvalidationDomain[] = ["feed"];
      return {
        next: { ...state, versions: bumpVersions(state.versions, invalidated) },
        effects: { invalidated, refreshStatus: false },
      };
    }
    case "content_translation_progress": {
      const ev = event.payload;
      return {
        next: {
          ...state,
          translation: selectLatestTranslationStatus(state.translation, ev.status),
          syncLogs: appendLog(state.syncLogs, {
            id: ctx.nextLogId(),
            timestamp: ctx.timestamp,
            job_id: ev.status.run_id ?? "content_translation",
            category: "content_translation",
            stage: ev.stage,
            detail: ev.detail,
            completed: ev.status.completed,
            total: ev.status.total,
            level: ev.level,
          }),
        },
        effects: { invalidated: [], refreshStatus: false },
      };
    }
    case "wiki_evolved": {
      const invalidated: InvalidationDomain[] = ["wiki", "profile"];
      return {
        next: { ...state, versions: bumpVersions(state.versions, invalidated) },
        effects: { invalidated, refreshStatus: true },
      };
    }
    case "persona_evolved": {
      const invalidated: InvalidationDomain[] = ["profile"];
      return {
        next: { ...state, versions: bumpVersions(state.versions, invalidated) },
        effects: { invalidated, refreshStatus: true },
      };
    }
    case "interest_generation_event": {
      const ev = event.payload;
      const isWarn = isInterestWarnEvent(ev);
      const invalidated: InvalidationDomain[] =
        ev.kind === "completed" || ev.kind === "cancelled" ? ["profile", "feed", "wiki"] : [];
      const refreshStatus =
        ev.kind === "completed" || ev.kind === "failed" || ev.kind === "cancelled";
      return {
        next: {
          ...state,
          interestProgress: ev,
          syncLogs: appendLog(state.syncLogs, {
            id: ctx.nextLogId(),
            timestamp: ctx.timestamp,
            job_id: "interest_gen",
            category: "interest_gen",
            stage: ev.stage || "interest_gen",
            detail: ev.detail,
            completed: ev.completed,
            total: ev.total,
            level: ev.kind === "failed" ? "error" : isWarn ? "warn" : "info",
          }),
          versions: bumpVersions(state.versions, invalidated),
        },
        effects: { invalidated, refreshStatus },
      };
    }
    case "local_model_health_changed": {
      const invalidated: InvalidationDomain[] = ["settings"];
      return {
        next: { ...state, versions: bumpVersions(state.versions, invalidated) },
        effects: { invalidated, refreshStatus: false },
      };
    }
    case "job_error": {
      const err = event.payload;
      const category: SyncLogEntry["category"] =
        err.job_kind === "cold_start"
          ? "interest_gen"
          : err.job_kind === "active_search"
            ? "active_search"
            : err.job_kind === "bookmark_sync"
              ? "bookmark_sync"
              : "daily_sync";
      const stoppedTrack: CollectionTrackKey | null =
        err.job_kind === "active_search"
          ? "active_search"
          : err.job_kind === "bookmark_sync"
            ? "bookmarks"
            : err.job_kind === "daily_sync"
              ? "rss"
              : null;
      const tracks = stoppedTrack
        ? {
            ...state.tracks,
            [stoppedTrack]: { ...state.tracks[stoppedTrack], running: false },
          }
        : state.tracks;
      return {
        next: {
          ...state,
          tracks,
          syncLogs: appendLog(state.syncLogs, {
            id: ctx.nextLogId(),
            timestamp: ctx.timestamp,
            job_id: err.job_id,
            category,
            stage: err.job_kind,
            detail: err.message,
            completed: 0,
            total: 0,
            level: "error",
          }),
        },
        effects: { invalidated: [], refreshStatus: true },
      };
    }
    case "storage_directory_switched": {
      const invalidated: InvalidationDomain[] = ["feed", "wiki", "profile", "settings"];
      return {
        next: { ...state, versions: bumpVersions(state.versions, invalidated) },
        effects: { invalidated, refreshStatus: false },
      };
    }
    case "reset_after_storage_switch": {
      const invalidated: InvalidationDomain[] = ["feed", "wiki", "profile", "settings"];
      return {
        next: {
          ...state,
          tracks: {
            rss: { running: event.syncing, progress: null },
            active_search: { running: event.activeSearchRunning, progress: null },
            bookmarks: { running: event.bookmarkSyncRunning, progress: null },
          },
          interestProgress: null,
          translation: null,
          versions: bumpVersions(state.versions, invalidated),
        },
        effects: { invalidated, refreshStatus: false },
      };
    }
    case "hydrate_status": {
      const tracks = state.tracks;
      if (
        tracks.rss.running === event.syncing &&
        tracks.active_search.running === event.activeSearchRunning &&
        tracks.bookmarks.running === event.bookmarkSyncRunning
      ) {
        return { next: state, effects: { invalidated: [], refreshStatus: false } };
      }
      return {
        next: {
          ...state,
          tracks: {
            rss: { ...tracks.rss, running: event.syncing },
            active_search: { ...tracks.active_search, running: event.activeSearchRunning },
            bookmarks: { ...tracks.bookmarks, running: event.bookmarkSyncRunning },
          },
        },
        effects: { invalidated: [], refreshStatus: false },
      };
    }
    case "track_started":
      return {
        next: {
          ...state,
          tracks: {
            ...state.tracks,
            [event.track]: { ...state.tracks[event.track], running: true },
          },
        },
        effects: { invalidated: [], refreshStatus: false },
      };
    case "track_start_failed":
      return {
        next: {
          ...state,
          tracks: {
            ...state.tracks,
            [event.track]: { ...state.tracks[event.track], running: false },
          },
        },
        effects: { invalidated: [], refreshStatus: false },
      };
    case "clear_interest_progress":
      return {
        next: { ...state, interestProgress: null },
        effects: { invalidated: [], refreshStatus: false },
      };
    case "clear_sync_logs":
      return {
        next: { ...state, syncLogs: [] },
        effects: { invalidated: [], refreshStatus: false },
      };
    case "bump_domains": {
      const invalidated = event.domains;
      return {
        next: { ...state, versions: bumpVersions(state.versions, invalidated) },
        effects: { invalidated, refreshStatus: false },
      };
    }
  }
}
