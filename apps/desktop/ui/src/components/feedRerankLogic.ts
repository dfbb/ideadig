import { defaultZhTranslator, type TranslateFn, type TranslationKey } from "../i18n/core";
import type { FeedbackAction, VoteStateDto } from "../lib/types";

export interface FeedbackBadgeMeta {
  text: string;
  tone: "success" | "warning" | "muted" | "danger";
}

export interface MergeFeedOrderOptions {
  /** Drop items in `current` that are absent from `incoming` (e.g. after block/clear on full listFeed). */
  pruneMissing?: boolean;
  /** Append items in `incoming` that are not yet in `current` (in `incoming`'s relative order). */
  appendNew?: boolean;
}

/**
 * Merges `incoming` items into `current` while preserving the order of already-displayed items.
 * When `current` is empty, adopts `incoming`'s order directly.
 * Existing items update their fields in place (e.g. `read_state`, `vote_state`, `bookmarked_in_app`)
 * without moving; newly arrived items are optionally appended at the end.
 */
export function mergeFeedListPreservingOrder<T extends { id: string }>(
  current: readonly T[],
  incoming: readonly T[] | null | undefined,
  options: MergeFeedOrderOptions = {},
): T[] {
  const { pruneMissing = false, appendNew = true } = options;
  if (!incoming) {
    return current.slice();
  }
  if (current.length === 0) {
    return incoming.slice();
  }
  if (incoming.length === 0) {
    return pruneMissing ? [] : current.slice();
  }

  const byId = new Map<string, T>();
  for (const item of incoming) {
    byId.set(item.id, item);
  }

  const next: T[] = [];
  const seen = new Set<string>();
  for (const existing of current) {
    const updated = byId.get(existing.id);
    if (updated) {
      next.push(updated);
      seen.add(existing.id);
    } else if (!pruneMissing) {
      next.push(existing);
      seen.add(existing.id);
    }
  }

  if (appendNew) {
    for (const item of incoming) {
      if (!seen.has(item.id)) {
        next.push(item);
        seen.add(item.id);
      }
    }
  }

  return next;
}

/**
 * Replaces the displayed list directly with the backend's authoritative `pool_order`
 * without locking the previous order. Leaves `current` untouched when `poolOrder` is empty.
 */
export function applyAuthoritativePoolOrder<T extends { id: string }>(
  current: readonly T[],
  poolOrder: readonly T[] | null | undefined,
): T[] {
  if (!poolOrder || poolOrder.length === 0) {
    return current.slice();
  }
  return poolOrder.slice();
}

/**
 * Adjusts scrollTop so a focused article row stays at the same visual offset after rerank.
 */
export function computeAnchorScrollTop(
  currentScrollTop: number,
  prevTop: number | null,
  nextTop: number | null,
): number {
  if (prevTop === null || nextTop === null) {
    return currentScrollTop;
  }
  return Math.max(0, currentScrollTop + (nextTop - prevTop));
}

/**
 * Resolves clicking a vote button: clicking the active vote clears it, otherwise switches.
 */
export function resolveVoteAction(
  currentVote: VoteStateDto | null | undefined,
  clickedVote: VoteStateDto,
): FeedbackAction {
  return currentVote === clickedVote ? "clear_vote" : clickedVote;
}

export function formatFeedbackLabel(
  readState: string,
  t: TranslateFn = defaultZhTranslator,
): FeedbackBadgeMeta | null {
  switch (readState) {
    case "like":
      return { text: t("reader.rerank.feedback.like"), tone: "success" };
    case "dislike":
      return { text: t("reader.rerank.feedback.dislike"), tone: "muted" };
    case "not_interested":
      return { text: t("reader.rerank.feedback.not_interested"), tone: "danger" };
    case "disagree":
      return { text: t("reader.rerank.feedback.disagree"), tone: "warning" };
    case "read":
      return { text: t("reader.rerank.feedback.read"), tone: "muted" };
    default:
      return null;
  }
}

export const EXPOSURE_THRESHOLD_MS = 1000;

export interface ExposureTimers {
  setTimeout: (fn: () => void, ms: number) => number;
  clearTimeout: (id: number) => void;
}

const defaultTimers: ExposureTimers = {
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms) as unknown as number,
  clearTimeout: (id) => globalThis.clearTimeout(id),
};

/**
 * Tracks continuous >=1s viewport visibility for recommended rows with daily per-item dedupe.
 */
export class ExposureTracker {
  private readonly onExpose: (itemId: string, date: string, visibleSecs: number) => Promise<unknown> | unknown;
  private readonly timers: ExposureTimers;
  private readonly pending = new Map<string, number>();
  private readonly recorded = new Set<string>();

  constructor(
    onExpose: (itemId: string, date: string, visibleSecs: number) => Promise<unknown> | unknown,
    timers: ExposureTimers = defaultTimers,
  ) {
    this.onExpose = onExpose;
    this.timers = timers;
  }

  setVisible(date: string, itemId: string, visible: boolean): void {
    const key = `${date}:${itemId}`;
    if (!visible) {
      const timerId = this.pending.get(key);
      if (timerId !== undefined) {
        this.timers.clearTimeout(timerId);
        this.pending.delete(key);
      }
      return;
    }
    if (this.recorded.has(key) || this.pending.has(key)) {
      return;
    }
    const timerId = this.timers.setTimeout(() => {
      this.pending.delete(key);
      this.recorded.add(key);
      try {
        void Promise.resolve(this.onExpose(itemId, date, EXPOSURE_THRESHOLD_MS / 1000)).catch(() => {
          this.recorded.delete(key);
        });
      } catch {
        this.recorded.delete(key);
      }
    }, EXPOSURE_THRESHOLD_MS);
    this.pending.set(key, timerId);
  }

  dispose(): void {
    for (const timerId of this.pending.values()) {
      this.timers.clearTimeout(timerId);
    }
    this.pending.clear();
  }
}

export const MIN_EFFECTIVE_READ_SECS = 15;
export const EFFECTIVE_READ_DURATION_RATIO = 0.3;
export const EFFECTIVE_READ_SCROLL_THRESHOLD = 0.6;

export interface ReadingProgressPayload {
  dwell_secs: number;
  scroll_progress: number;
  estimated_read_secs: number;
  window_focused: boolean;
  page_visible: boolean;
}

export function isReadingActive(visibilityState: string, hasFocus: boolean): boolean {
  return visibilityState === "visible" && hasFocus;
}

/**
 * Only show a blocking list-loading state when entering a new (date/tab/query) scope.
 * Same-scope background refreshes (refreshToken / retry / reopenSeq / load-more) keep
 * existing rows and the currently-open reader visually steady instead of flashing.
 */
export function shouldShowBlockingListLoading(
  loadedScopeKey: string | null,
  nextScopeKey: string,
): boolean {
  return loadedScopeKey !== nextScopeKey;
}

/**
 * Determines whether FeedDetailPane should dim/disable while loading.
 * Once the currently selected article detail is loaded (`hasLoadedItem`), background list
 * refreshes must never dim the reader (`opacity: 0.65`) or tear down ReadingTracker.
 */
export function shouldShowReaderLoading(params: {
  listLoading: boolean;
  selectedId?: string | null;
  hasLoadedItem: boolean;
}): boolean {
  if (params.hasLoadedItem) {
    return false;
  }
  return params.listLoading || Boolean(params.selectedId);
}

export function estimateReadingSecs(rawText: string): number {
  let cjk = 0;
  for (const ch of rawText) {
    const code = ch.codePointAt(0) ?? 0;
    if (
      (code >= 0x4e00 && code <= 0x9fff) ||
      (code >= 0x3400 && code <= 0x4dbf) ||
      (code >= 0x3040 && code <= 0x30ff) ||
      (code >= 0xac00 && code <= 0xd7af)
    ) {
      cjk += 1;
    }
  }
  const asciiWords = rawText.replace(/[^\x00-\x7f]+/g, " ").trim().split(/\s+/).filter(Boolean).length;
  return Math.max(MIN_EFFECTIVE_READ_SECS, cjk / 6.67 + asciiWords / 3.33);
}

export function computeEffectiveReadThreshold(estimatedReadSecs: number): number {
  return Math.max(MIN_EFFECTIVE_READ_SECS, Math.max(0, estimatedReadSecs) * EFFECTIVE_READ_DURATION_RATIO);
}

/**
 * Accumulates dwell time strictly while page is visible and window is focused,
 * tracks max scroll_progress in [0, 1], and emits effective-read & flush reports.
 */
export class ReadingTracker {
  private readonly estimatedReadSecs: number;
  private readonly thresholdSecs: number;
  private dwellMs = 0;
  private activeSinceMs: number | null;
  private maxScrollProgress = 0;
  private reportedEffective = false;
  private lastReportedDwellSecs = 0;
  private lastReportedScroll = 0;

  constructor(estimatedReadSecs: number, nowMs: number, initiallyActive: boolean) {
    this.estimatedReadSecs = Math.max(MIN_EFFECTIVE_READ_SECS, estimatedReadSecs);
    this.thresholdSecs = computeEffectiveReadThreshold(this.estimatedReadSecs);
    this.activeSinceMs = initiallyActive ? nowMs : null;
  }

  private advance(nowMs: number): void {
    if (this.activeSinceMs !== null) {
      this.dwellMs += Math.max(0, nowMs - this.activeSinceMs);
      this.activeSinceMs = nowMs;
    }
  }

  private makePayload(): ReadingProgressPayload {
    const dwellSecs = this.dwellMs / 1000;
    this.lastReportedDwellSecs = dwellSecs;
    this.lastReportedScroll = this.maxScrollProgress;
    return {
      dwell_secs: dwellSecs,
      scroll_progress: this.maxScrollProgress,
      estimated_read_secs: this.estimatedReadSecs,
      window_focused: true,
      page_visible: true,
    };
  }

  private maybeEmitThreshold(): ReadingProgressPayload | null {
    if (this.reportedEffective) return null;
    const dwellSecs = this.dwellMs / 1000;
    if (dwellSecs >= this.thresholdSecs || this.maxScrollProgress >= EFFECTIVE_READ_SCROLL_THRESHOLD) {
      this.reportedEffective = true;
      return this.makePayload();
    }
    return null;
  }

  setActive(active: boolean, nowMs: number): ReadingProgressPayload | null {
    this.advance(nowMs);
    this.activeSinceMs = active ? nowMs : null;
    return this.maybeEmitThreshold();
  }

  tick(nowMs: number, active: boolean): ReadingProgressPayload | null {
    this.advance(nowMs);
    this.activeSinceMs = active ? nowMs : null;
    return this.maybeEmitThreshold();
  }

  updateScroll(
    scrollTop: number,
    clientHeight: number,
    scrollHeight: number,
    nowMs: number,
  ): ReadingProgressPayload | null {
    this.advance(nowMs);
    if (scrollHeight > clientHeight && scrollHeight > 0) {
      const ratio = Math.min(1, Math.max(0, (scrollTop + clientHeight) / scrollHeight));
      if (ratio > this.maxScrollProgress) {
        this.maxScrollProgress = ratio;
      }
    }
    return this.maybeEmitThreshold();
  }

  flush(nowMs: number): ReadingProgressPayload | null {
    this.advance(nowMs);
    const dwellSecs = this.dwellMs / 1000;
    const hasProgress = dwellSecs >= 1 || this.maxScrollProgress > 0;
    const grew =
      dwellSecs > this.lastReportedDwellSecs || this.maxScrollProgress > this.lastReportedScroll;
    if (!hasProgress || !grew) return null;
    if (dwellSecs >= this.thresholdSecs || this.maxScrollProgress >= EFFECTIVE_READ_SCROLL_THRESHOLD) {
      this.reportedEffective = true;
    }
    return this.makePayload();
  }

  snapshot(): { dwellSecs: number; scrollProgress: number; effectiveReported: boolean } {
    return {
      dwellSecs: this.dwellMs / 1000,
      scrollProgress: this.maxScrollProgress,
      effectiveReported: this.reportedEffective,
    };
  }
}

const PIPELINE_STAGE_DEFS: ReadonlyArray<{ stage: string; key: TranslationKey }> = [
  { stage: "dedupe_cluster", key: "shell.pipeline.stage.dedupe_cluster" },
  { stage: "vector_prefilter", key: "shell.pipeline.stage.vector_prefilter" },
  { stage: "understand_score", key: "shell.pipeline.stage.understand_score" },
  { stage: "coarse_rank", key: "shell.pipeline.stage.coarse_rank" },
  { stage: "llm_rerank", key: "shell.pipeline.stage.llm_rerank" },
  { stage: "select_quota_mmr", key: "shell.pipeline.stage.select_quota_mmr" },
  { stage: "deep_analysis", key: "shell.pipeline.stage.deep_analysis" },
];

const BOOKMARK_STAGE_DEFS: ReadonlyArray<{ stage: string; key: TranslationKey }> = [
  { stage: "bookmark_ingest", key: "shell.pipeline.stage.bookmark_ingest" },
  { stage: "bookmark_positive_sample", key: "shell.pipeline.stage.bookmark_positive_sample" },
];

export function feedbackToneColor(tone: FeedbackBadgeMeta["tone"]): string {
  switch (tone) {
    case "success":
      return "var(--success)";
    case "warning":
      return "var(--warning)";
    case "danger":
      return "var(--danger)";
    default:
      return "var(--ink-muted)";
  }
}

const STAGE_LABEL_KEYS = new Map<string, TranslationKey>(
  [...PIPELINE_STAGE_DEFS, ...BOOKMARK_STAGE_DEFS].map((def) => [def.stage, def.key]),
);

export function getFilterStageLabel(
  stage: string,
  fallback?: string,
  t: TranslateFn = defaultZhTranslator,
): string {
  const key = STAGE_LABEL_KEYS.get(stage);
  if (key) return t(key);
  return fallback ?? stage;
}

export interface StageOverviewEntry {
  stage: string;
  label: string;
  outcome: string | null;
}

export function buildFilterStageOverview(
  track: string,
  steps: ReadonlyArray<{ stage: string; outcome: string }>,
  t: TranslateFn = defaultZhTranslator,
): StageOverviewEntry[] {
  const canonical = track === "bookmarks" ? BOOKMARK_STAGE_DEFS : PIPELINE_STAGE_DEFS;
  const byStage = new Map<string, string>();
  for (const step of steps) {
    byStage.set(step.stage, step.outcome);
  }
  return canonical.map((def) => ({
    stage: def.stage,
    label: t(def.key),
    outcome: byStage.get(def.stage) ?? null,
  }));
}
