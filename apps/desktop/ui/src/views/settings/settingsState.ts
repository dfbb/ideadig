import { defaultZhTranslator, type TranslateFn } from "../../i18n/core";
import type {
  AddBlockRuleRequest,
  BlockRuleKindDto,
  ContentProfilesStateDto,
  ContentTranslationStatus,
  DailyMetricsDto,
  EffectivenessSummaryDto,
  FeedbackSignalWeightsDto,
  GlobalRankWeightsDto,
  RecommendationConfigDto,
  SettingsConfig,
  SyncLogEntry,
  TestFreeServicesRequest,
  TranslationTierDto,
  VersionDiffDto,
} from "../../lib/types";

export type SettingsSection =
  | "sources"
  | "content_profiles"
  | "recommendation"
  | "progress"
  | "corpus"
  | "models"
  | "appearance"
  | "schedule";

export type SettingsSubviewId =
  | "collection"
  | "models"
  | "content_profiles"
  | "recommendation"
  | "storage_appearance";

export type CollectionTab = "sources" | "progress" | "schedule";
export type StorageAppearanceTab = "corpus" | "appearance";

export interface SettingsSubviewMeta {
  id: SettingsSubviewId;
  label: string;
}

export function getLocalizedSettingsSubviews(
  t: TranslateFn = defaultZhTranslator
): SettingsSubviewMeta[] {
  return [
    { id: "collection", label: t("settingsCore.subview.collection") },
    { id: "models", label: t("settingsCore.subview.models") },
    { id: "content_profiles", label: t("settingsCore.subview.content_profiles") },
    { id: "recommendation", label: t("settingsCore.subview.recommendation") },
    { id: "storage_appearance", label: t("settingsCore.subview.storage_appearance") },
  ];
}

export const SETTINGS_SUBVIEWS: SettingsSubviewMeta[] = getLocalizedSettingsSubviews();

export interface ResolvedSubviewRoute {
  subview: SettingsSubviewId;
  collectionTab?: CollectionTab;
  storageTab?: StorageAppearanceTab;
}

export function resolveInitialSubview(
  section: SettingsSection | null | undefined
): ResolvedSubviewRoute {
  switch (section) {
    case "progress":
      return { subview: "collection", collectionTab: "progress" };
    case "schedule":
      return { subview: "collection", collectionTab: "schedule" };
    case "models":
      return { subview: "models" };
    case "content_profiles":
      return { subview: "content_profiles" };
    case "recommendation":
      return { subview: "recommendation" };
    case "corpus":
      return { subview: "storage_appearance", storageTab: "corpus" };
    case "appearance":
      return { subview: "storage_appearance", storageTab: "appearance" };
    case "sources":
    default:
      return { subview: "collection", collectionTab: "sources" };
  }
}

export type SettingsDraftFlags = Record<SettingsSubviewId, boolean>;

export function mergeDirtyFlags(flags: SettingsDraftFlags): boolean {
  return (
    flags.collection ||
    flags.models ||
    flags.content_profiles ||
    flags.recommendation ||
    flags.storage_appearance
  );
}

export function isContentProfileRulesDirty(
  current: ContentProfilesStateDto | null,
  saved: ContentProfilesStateDto | null
): boolean {
  if (!current || !saved) return false;
  if (
    current.default_profile !== saved.default_profile ||
    current.daily_max_items !== saved.daily_max_items ||
    current.max_topic_ratio !== saved.max_topic_ratio ||
    current.profiles.length !== saved.profiles.length
  ) {
    return true;
  }
  const savedById = new Map(saved.profiles.map((p) => [p.id, p]));
  for (const p of current.profiles) {
    const prev = savedById.get(p.id);
    if (!prev) return true;
    if (JSON.stringify(p.rules) !== JSON.stringify(prev.rules)) {
      return true;
    }
  }
  return false;
}

export function getDirtyContentProfilePromptIds(
  current: ContentProfilesStateDto | null,
  saved: ContentProfilesStateDto | null
): Set<string> {
  const dirtyIds = new Set<string>();
  if (!current || !saved) return dirtyIds;
  const savedById = new Map(saved.profiles.map((p) => [p.id, p]));
  for (const p of current.profiles) {
    const prev = savedById.get(p.id);
    if (
      !prev ||
      p.match_md !== prev.match_md ||
      p.analysis_md !== prev.analysis_md ||
      p.enrichment_md !== prev.enrichment_md
    ) {
      dirtyIds.add(p.id);
    }
  }
  return dirtyIds;
}

export const DEFAULT_RANK_WEIGHTS: Record<keyof GlobalRankWeightsDto, number> = {
  quality: 0.25,
  local_interest: 0.3,
  llm_semantic: 0.25,
  info_gain: 0.1,
  exploration: 0.1,
};

export const DEFAULT_FEEDBACK_WEIGHTS: Record<keyof FeedbackSignalWeightsDto, number> = {
  like: 1.0,
  favorite: 1.0,
  external_bookmark: 1.0,
  effective_read: 0.6,
  click: 0.2,
  disagree: 0.2,
  dislike: 1.0,
  not_interested: 1.5,
  ignored_impression: 0.05,
};

export interface NormalizedRecommendationConfig {
  prefilter_budget_k: number | null;
  rerank_budget_m: number;
  rank_weights: Record<keyof GlobalRankWeightsDto, number>;
  feedback_weights: Record<keyof FeedbackSignalWeightsDto, number>;
}

export function normalizeRecommendationConfig(
  cfg: RecommendationConfigDto
): NormalizedRecommendationConfig {
  return {
    prefilter_budget_k: cfg.prefilter_budget_k ?? null,
    rerank_budget_m: cfg.rerank_budget_m,
    rank_weights: {
      quality: cfg.rank_weights.quality ?? DEFAULT_RANK_WEIGHTS.quality,
      local_interest: cfg.rank_weights.local_interest ?? DEFAULT_RANK_WEIGHTS.local_interest,
      llm_semantic: cfg.rank_weights.llm_semantic ?? DEFAULT_RANK_WEIGHTS.llm_semantic,
      info_gain: cfg.rank_weights.info_gain ?? DEFAULT_RANK_WEIGHTS.info_gain,
      exploration: cfg.rank_weights.exploration ?? DEFAULT_RANK_WEIGHTS.exploration,
    },
    feedback_weights: {
      like: cfg.feedback_weights.like ?? DEFAULT_FEEDBACK_WEIGHTS.like,
      favorite: cfg.feedback_weights.favorite ?? DEFAULT_FEEDBACK_WEIGHTS.favorite,
      external_bookmark:
        cfg.feedback_weights.external_bookmark ?? DEFAULT_FEEDBACK_WEIGHTS.external_bookmark,
      effective_read:
        cfg.feedback_weights.effective_read ?? DEFAULT_FEEDBACK_WEIGHTS.effective_read,
      click: cfg.feedback_weights.click ?? DEFAULT_FEEDBACK_WEIGHTS.click,
      disagree: cfg.feedback_weights.disagree ?? DEFAULT_FEEDBACK_WEIGHTS.disagree,
      dislike: cfg.feedback_weights.dislike ?? DEFAULT_FEEDBACK_WEIGHTS.dislike,
      not_interested:
        cfg.feedback_weights.not_interested ?? DEFAULT_FEEDBACK_WEIGHTS.not_interested,
      ignored_impression:
        cfg.feedback_weights.ignored_impression ?? DEFAULT_FEEDBACK_WEIGHTS.ignored_impression,
    },
  };
}

export interface RecommendationValidationResult {
  valid: boolean;
  rankWeightSum: number;
  errors: string[];
}

export function validateRecommendationConfig(
  cfg: RecommendationConfigDto,
  t: TranslateFn = defaultZhTranslator
): RecommendationValidationResult {
  const normalized = normalizeRecommendationConfig(cfg);
  const errors: string[] = [];

  if (
    normalized.prefilter_budget_k !== null &&
    (!Number.isFinite(normalized.prefilter_budget_k) || normalized.prefilter_budget_k < 1)
  ) {
    errors.push(t("settingsCore.validation.rec.prefilterK"));
  }
  if (!Number.isFinite(normalized.rerank_budget_m) || normalized.rerank_budget_m < 1) {
    errors.push(t("settingsCore.validation.rec.rerankM"));
  }

  let rankWeightSum = 0;
  for (const [key, val] of Object.entries(normalized.rank_weights)) {
    if (!Number.isFinite(val) || val < 0) {
      errors.push(t("settingsCore.validation.rec.rankWeightNonNegative", { key }));
    } else {
      rankWeightSum += val;
    }
  }
  if (rankWeightSum <= 0) {
    errors.push(t("settingsCore.validation.rec.rankWeightSumPositive"));
  }

  for (const [key, val] of Object.entries(normalized.feedback_weights)) {
    if (!Number.isFinite(val) || val < 0) {
      errors.push(t("settingsCore.validation.rec.feedbackWeightNonNegative", { key }));
    }
  }

  return { valid: errors.length === 0, rankWeightSum, errors };
}

export function computeWeightShares(
  weights: GlobalRankWeightsDto
): Record<keyof GlobalRankWeightsDto, number> {
  const normalized = {
    quality: weights.quality ?? DEFAULT_RANK_WEIGHTS.quality,
    local_interest: weights.local_interest ?? DEFAULT_RANK_WEIGHTS.local_interest,
    llm_semantic: weights.llm_semantic ?? DEFAULT_RANK_WEIGHTS.llm_semantic,
    info_gain: weights.info_gain ?? DEFAULT_RANK_WEIGHTS.info_gain,
    exploration: weights.exploration ?? DEFAULT_RANK_WEIGHTS.exploration,
  };
  const sum = Object.values(normalized).reduce((acc, v) => acc + (v > 0 ? v : 0), 0);
  if (sum <= 0) {
    return { quality: 0, local_interest: 0, llm_semantic: 0, info_gain: 0, exploration: 0 };
  }
  return {
    quality: Math.round((Math.max(0, normalized.quality) / sum) * 100),
    local_interest: Math.round((Math.max(0, normalized.local_interest) / sum) * 100),
    llm_semantic: Math.round((Math.max(0, normalized.llm_semantic) / sum) * 100),
    info_gain: Math.round((Math.max(0, normalized.info_gain) / sum) * 100),
    exploration: Math.round((Math.max(0, normalized.exploration) / sum) * 100),
  };
}

export interface VersionedEntry {
  version: number;
  is_active: boolean;
}

export function capVersions<T extends VersionedEntry>(versions: T[], limit = 30): T[] {
  return [...versions].sort((a, b) => b.version - a.version).slice(0, limit);
}

export function pickDefaultDiffPair<T extends VersionedEntry>(
  versions: T[],
  selectedVersion: number
): { fromVersion: number; toVersion: number } | null {
  const sorted = [...versions].sort((a, b) => b.version - a.version);
  if (sorted.length < 2) return null;
  const idx = sorted.findIndex((v) => v.version === selectedVersion);
  if (idx < 0) return { fromVersion: sorted[1].version, toVersion: sorted[0].version };
  if (idx + 1 < sorted.length) {
    return { fromVersion: sorted[idx + 1].version, toVersion: sorted[idx].version };
  }
  return { fromVersion: sorted[idx].version, toVersion: sorted[idx - 1].version };
}

export interface VersionDiffSummary {
  addedCount: number;
  removedCount: number;
  unchangedCount: number;
}

export function summarizeVersionDiff(diff: VersionDiffDto | null): VersionDiffSummary {
  if (!diff) return { addedCount: 0, removedCount: 0, unchangedCount: 0 };
  let addedCount = 0;
  let removedCount = 0;
  let unchangedCount = 0;
  for (const line of diff.lines) {
    if (line.kind === "added") addedCount += 1;
    else if (line.kind === "removed") removedCount += 1;
    else unchangedCount += 1;
  }
  return { addedCount, removedCount, unchangedCount };
}

export function applyRollbackResult<T extends VersionedEntry>(
  versions: T[],
  rolledBack: T,
  limit = 30
): T[] {
  const map = new Map<number, T>();
  for (const v of versions) {
    map.set(v.version, { ...v, is_active: v.version === rolledBack.version });
  }
  map.set(rolledBack.version, { ...rolledBack, is_active: true });
  return capVersions([...map.values()], limit);
}

export function formatEffectivenessRate(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  return `${(value * 100).toFixed(1)}%`;
}

export function formatDiversityMetric(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  return value.toFixed(2);
}

export interface EffectivenessCard {
  id:
    | "like_rate"
    | "dislike_rate"
    | "effective_read_rate"
    | "topic_dedup_ratio"
    | "avg_pairwise_cosine_distance";
  label: string;
  value: string;
  detail: string;
}

export function buildEffectivenessCards(
  summary: EffectivenessSummaryDto,
  t: TranslateFn = defaultZhTranslator
): EffectivenessCard[] {
  return [
    {
      id: "like_rate",
      label: t("settingsCore.metrics.likeRate"),
      value: formatEffectivenessRate(summary.like_rate),
      detail: t("settingsCore.metrics.exposureRatio", {
        count: summary.likes,
        exposures: summary.exposures,
      }),
    },
    {
      id: "dislike_rate",
      label: t("settingsCore.metrics.dislikeRate"),
      value: formatEffectivenessRate(summary.dislike_rate),
      detail: t("settingsCore.metrics.exposureRatio", {
        count: summary.dislikes,
        exposures: summary.exposures,
      }),
    },
    {
      id: "effective_read_rate",
      label: t("settingsCore.metrics.effectiveReadRate"),
      value: formatEffectivenessRate(summary.effective_read_rate),
      detail: t("settingsCore.metrics.exposureRatio", {
        count: summary.effective_reads,
        exposures: summary.exposures,
      }),
    },
    {
      id: "topic_dedup_ratio",
      label: t("settingsCore.metrics.topicDedupRatio"),
      value: formatDiversityMetric(summary.avg_topic_dedup_ratio),
      detail: t("settingsCore.metrics.poolSize", { count: summary.pool_size }),
    },
    {
      id: "avg_pairwise_cosine_distance",
      label: t("settingsCore.metrics.avgPairwiseCosineDistance"),
      value: formatDiversityMetric(summary.avg_pairwise_cosine_distance),
      detail: t("settingsCore.metrics.diversityHint"),
    },
  ];
}

export interface DailyTrendPoint {
  metric_date: string;
  pool_size: number;
  exposures: number;
  like_rate: number | null;
  dislike_rate: number | null;
  effective_read_rate: number | null;
  topic_dedup_ratio: number | null;
  avg_pairwise_cosine_distance: number | null;
}

export function buildDailyTrendSeries(daily: DailyMetricsDto[]): DailyTrendPoint[] {
  return [...daily]
    .sort((a, b) => a.metric_date.localeCompare(b.metric_date))
    .map((d) => ({
      metric_date: d.metric_date,
      pool_size: d.pool_size,
      exposures: d.exposures,
      like_rate: d.exposures > 0 ? d.likes / d.exposures : null,
      dislike_rate: d.exposures > 0 ? d.dislikes / d.exposures : null,
      effective_read_rate: d.exposures > 0 ? d.effective_reads / d.exposures : null,
      topic_dedup_ratio: d.topic_dedup_ratio,
      avg_pairwise_cosine_distance: d.avg_pairwise_cosine_distance,
    }));
}

export function normalizeBlockRuleInput(
  kind: BlockRuleKindDto,
  rawValue: string,
  rawLabel: string
): AddBlockRuleRequest | null {
  const value = rawValue.trim();
  if (!value) return null;
  const label = rawLabel.trim();
  return {
    kind,
    value,
    label: label || null,
  };
}

export function getLocalizedRssPipelineStages(
  t: TranslateFn = defaultZhTranslator
): Array<{ id: string; label: string }> {
  return [
    { id: "rss", label: t("settingsSub.collection.stage.rss") },
    { id: "dedupe", label: t("settingsSub.collection.stage.dedupe") },
    { id: "prefilter", label: t("shell.pipeline.stage.vector_prefilter") },
    { id: "understand", label: t("shell.pipeline.stage.understand_score") },
    { id: "coarse_rank", label: t("shell.pipeline.stage.coarse_rank") },
    { id: "rerank", label: t("shell.pipeline.stage.llm_rerank") },
    { id: "select_pool", label: t("settingsSub.collection.stage.selectPool") },
    { id: "enrich", label: t("shell.pipeline.stage.deep_analysis") },
  ];
}

export const RSS_PIPELINE_STAGES: Array<{ id: string; label: string }> =
  getLocalizedRssPipelineStages();

export function getLocalizedActiveSearchPipelineStages(
  t: TranslateFn = defaultZhTranslator
): Array<{ id: string; label: string }> {
  return [
    { id: "active_search", label: t("shell.translationTier.active_search") },
    { id: "dedupe", label: t("settingsSub.collection.stage.dedupe") },
    { id: "prefilter", label: t("shell.pipeline.stage.vector_prefilter") },
    { id: "understand", label: t("shell.pipeline.stage.understand_score") },
    { id: "coarse_rank", label: t("shell.pipeline.stage.coarse_rank") },
    { id: "rerank", label: t("shell.pipeline.stage.llm_rerank") },
    { id: "select_pool", label: t("settingsSub.collection.stage.selectPool") },
    { id: "enrich", label: t("shell.pipeline.stage.deep_analysis") },
  ];
}

export const ACTIVE_SEARCH_PIPELINE_STAGES: Array<{ id: string; label: string }> =
  getLocalizedActiveSearchPipelineStages();

export function getLocalizedInterestPipelineStages(
  t: TranslateFn = defaultZhTranslator
): Array<{ id: string; label: string }> {
  return [
    { id: "corpus_scan", label: t("settingsSub.collection.stage.corpusScan") },
    { id: "bookmark_cluster", label: t("settingsSub.collection.stage.bookmarkCluster") },
    { id: "doc_map", label: t("settingsSub.collection.stage.docMap") },
    { id: "profile_reduce", label: t("settingsSub.collection.stage.profileReduce") },
    { id: "wiki_seed", label: t("settingsSub.collection.stage.wikiSeed") },
    { id: "rss_classify", label: t("settingsSub.collection.stage.rssClassify") },
    { id: "finalize", label: t("settingsSub.collection.stage.finalize") },
  ];
}

export const INTEREST_PIPELINE_STAGES: Array<{ id: string; label: string }> =
  getLocalizedInterestPipelineStages();

export function getLocalizedLogStageLabels(
  t: TranslateFn = defaultZhTranslator
): Record<string, string> {
  return {
    rss: t("settingsSub.collection.stage.rss"),
    active_search: t("shell.translationTier.active_search"),
    bookmarks: t("settingsSub.collection.logStage.bookmarks"),
    bookmark_sync: t("settingsSub.collection.logStage.bookmarks"),
    dedupe: t("settingsSub.collection.stage.dedupe"),
    prefilter: t("shell.pipeline.stage.vector_prefilter"),
    understand: t("shell.pipeline.stage.understand_score"),
    coarse_rank: t("shell.pipeline.stage.coarse_rank"),
    rerank: t("shell.pipeline.stage.llm_rerank"),
    select_pool: t("settingsSub.collection.stage.selectPool"),
    enrich: t("shell.pipeline.stage.deep_analysis"),
    hydrate: t("settingsSub.collection.logStage.hydrate"),
    translate: t("settingsSub.collection.logStage.translate"),
    summarize: t("shell.pipeline.stage.deep_analysis"),
    rank: t("settingsSub.collection.stage.selectPool"),
    persona_evolve: t("settingsSub.collection.logStage.personaEvolve"),
    // Backend protocol stage key emitted by state.rs & task_coordinator.rs
    同步完成: t("settingsSub.collection.logStage.syncDone"),
    cancelled: t("settingsSub.collection.logStage.cancelled"),
    failed: t("settingsSub.collection.logStage.failed"),
    corpus_scan: t("settingsSub.collection.stage.corpusScan"),
    bookmark_cluster: t("settingsSub.collection.stage.bookmarkCluster"),
    doc_map: t("settingsSub.collection.logStage.docMapShort"),
    profile_reduce: t("settingsSub.collection.logStage.profileReduceShort"),
    wiki_seed: t("settingsSub.collection.stage.wikiSeed"),
    interest_bootstrap: t("settingsSub.collection.logStage.interestBootstrap"),
    rss_classify: t("settingsSub.collection.stage.rssClassify"),
    finalize: t("settingsSub.collection.logStage.finalizeShort"),
    interest_queue: t("settingsSub.collection.logStage.interestQueue"),
    interest_gen: t("settingsSub.collection.logStage.interestGen"),
    cold_start: t("settingsSub.collection.logStage.coldStart"),
    daily_sync: t("settingsSub.collection.logStage.dailySync"),
    tq_enqueue: t("settingsSub.collection.logStage.tqEnqueue"),
    tq_probe: t("settingsSub.collection.logStage.tqProbe"),
    tq_start: t("settingsSub.collection.logStage.tqStart"),
    tq_item: t("settingsSub.collection.logStage.tqItem"),
    tq_titles: t("settingsSub.collection.logStage.tqTitles"),
    tq_failed: t("settingsSub.collection.logStage.tqFailed"),
    tq_backoff: t("settingsSub.collection.logStage.tqBackoff"),
    tq_preempt: t("settingsSub.collection.logStage.tqPreempt"),
    tq_completed: t("settingsSub.collection.logStage.tqCompleted"),
    tq_paused: t("settingsSub.collection.logStage.cancelled"),
    tq_evicted: t("settingsSub.collection.logStage.tqEvicted"),
    tq_idle: t("settingsSub.collection.logStage.tqIdle"),
    tq_cancelled: t("settingsSub.collection.logStage.tqCancelled"),
  };
}

export const LOG_STAGE_LABELS: Record<string, string> = getLocalizedLogStageLabels();

export type SyncLogCategory = SyncLogEntry["category"];

export function getLocalizedTranslationTierLabels(
  t: TranslateFn = defaultZhTranslator
): Record<TranslationTierDto, string> {
  return {
    active_search: t("shell.translationTier.active_search"),
    rss_pool: t("shell.translationTier.rss_pool"),
    bookmarks: t("shell.translationTier.bookmarks"),
    rss_rest: t("shell.translationTier.rss_rest"),
  };
}

export const TRANSLATION_TIER_LABELS: Record<TranslationTierDto, string> =
  getLocalizedTranslationTierLabels();

export function formatBackoffUntilTime(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return null;
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

export function selectLatestTranslationStatus(
  current: ContentTranslationStatus | null | undefined,
  incoming: ContentTranslationStatus | null | undefined
): ContentTranslationStatus | null {
  if (!current) return incoming ?? null;
  if (!incoming) return current;
  return incoming.seq >= current.seq ? incoming : current;
}

export function resolveSyncLogCategory(
  entry: Pick<SyncLogEntry, "job_id" | "stage"> & { category?: SyncLogCategory }
): SyncLogCategory {
  if (entry.category) return entry.category;
  if (entry.stage.startsWith("tq_")) return "content_translation";
  if (
    entry.job_id === "interest_gen" ||
    entry.stage === "cold_start" ||
    INTEREST_PIPELINE_STAGES.some((s) => s.id === entry.stage)
  ) {
    return "interest_gen";
  }
  if (entry.stage === "active_search") return "active_search";
  if (entry.stage === "bookmarks" || entry.stage === "bookmark_sync") {
    return "bookmark_sync";
  }
  return "daily_sync";
}

export function normalizeDir(value: string): string {
  const trimmed = value.trim();
  if (trimmed.length <= 1) return trimmed;
  return trimmed.replace(/[\\/]+$/, "");
}

export function parseDeeplxUrlsText(raw: string): string[] {
  return raw
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

export function buildTestFreeServicesDraft(
  settings: Pick<SettingsConfig, "deeplx_urls" | "deeplx_token_input">
): TestFreeServicesRequest {
  const deeplxUrls = settings.deeplx_urls.flatMap((entry) => parseDeeplxUrlsText(entry));
  const trimmedToken = settings.deeplx_token_input?.trim() ?? "";
  return {
    deeplx_urls: deeplxUrls,
    deeplx_token_input: trimmedToken ? trimmedToken : null,
  };
}

function extractUrlOrigin(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    return new URL(trimmed).origin.toLowerCase();
  } catch {
    return null;
  }
}

export function hasUrlOriginChanged(prevUrl: string, nextUrl: string): boolean {
  const prevTrimmed = prevUrl.trim();
  const nextTrimmed = nextUrl.trim();
  if (!prevTrimmed || prevTrimmed === nextTrimmed) return false;
  if (!nextTrimmed) return true;
  const prevOrigin = extractUrlOrigin(prevTrimmed);
  const nextOrigin = extractUrlOrigin(nextTrimmed);
  if (prevOrigin && nextOrigin) return prevOrigin !== nextOrigin;
  return prevTrimmed !== nextTrimmed;
}

export function validateContentProfilesRules(
  state: ContentProfilesStateDto,
  t: TranslateFn = defaultZhTranslator
): { valid: boolean; error: string | null } {
  if (!Number.isInteger(state.daily_max_items) || state.daily_max_items < 1 || state.daily_max_items > 500) {
    return { valid: false, error: t("settingsCore.validation.cp.dailyMaxItems") };
  }
  const ratio = state.max_topic_ratio ?? 0.25;
  if (!Number.isFinite(ratio) || ratio < 0.05 || ratio > 1) {
    return { valid: false, error: t("settingsCore.validation.cp.maxTopicRatio") };
  }
  for (const p of state.profiles) {
    const label = p.display_name || p.name || p.id;
    const r = p.rules;
    if (r.min_score != null && (!Number.isFinite(r.min_score) || r.min_score < 0 || r.min_score > 10)) {
      return { valid: false, error: t("settingsCore.validation.cp.minScore", { label }) };
    }
    if (
      r.decay_half_life_days != null &&
      (!Number.isFinite(r.decay_half_life_days) || r.decay_half_life_days < 0.5 || r.decay_half_life_days > 365)
    ) {
      return { valid: false, error: t("settingsCore.validation.cp.decayHalfLife", { label }) };
    }
    if (!Number.isInteger(r.tools_max_requests) || r.tools_max_requests < 0 || r.tools_max_requests > 3) {
      return { valid: false, error: t("settingsCore.validation.cp.toolsMaxRequests", { label }) };
    }
    if (
      r.quota_max_daily_items != null &&
      (!Number.isInteger(r.quota_max_daily_items) || r.quota_max_daily_items < 1 || r.quota_max_daily_items > 500)
    ) {
      return { valid: false, error: t("settingsCore.validation.cp.quotaMaxDaily", { label }) };
    }
    if (
      r.quota_max_topic_ratio != null &&
      (!Number.isFinite(r.quota_max_topic_ratio) || r.quota_max_topic_ratio < 0.05 || r.quota_max_topic_ratio > 1)
    ) {
      return { valid: false, error: t("settingsCore.validation.cp.quotaMaxTopicRatio", { label }) };
    }
    if (
      r.quota_max_per_source != null &&
      (!Number.isInteger(r.quota_max_per_source) || r.quota_max_per_source < 1 || r.quota_max_per_source > 500)
    ) {
      return { valid: false, error: t("settingsCore.validation.cp.quotaMaxPerSource", { label }) };
    }
  }
  return { valid: true, error: null };
}
