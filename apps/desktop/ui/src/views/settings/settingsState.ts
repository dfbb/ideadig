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

export const SETTINGS_SUBVIEWS: SettingsSubviewMeta[] = [
  { id: "collection", label: "采集源、进度与调度" },
  { id: "models", label: "模型与连接" },
  { id: "content_profiles", label: "内容配置" },
  { id: "recommendation", label: "推荐策略与推荐效果" },
  { id: "storage_appearance", label: "存储、目录与界面" },
];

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
  cfg: RecommendationConfigDto
): RecommendationValidationResult {
  const normalized = normalizeRecommendationConfig(cfg);
  const errors: string[] = [];

  if (
    normalized.prefilter_budget_k !== null &&
    (!Number.isFinite(normalized.prefilter_budget_k) || normalized.prefilter_budget_k < 1)
  ) {
    errors.push("单日向量初筛预算 K 必须为空（使用默认 daily_max × 5）或大于等于 1。");
  }
  if (!Number.isFinite(normalized.rerank_budget_m) || normalized.rerank_budget_m < 1) {
    errors.push("单日精排上限 M 必须大于等于 1。");
  }

  let rankWeightSum = 0;
  for (const [key, val] of Object.entries(normalized.rank_weights)) {
    if (!Number.isFinite(val) || val < 0) {
      errors.push(`推荐分权重 ${key} 必须为非负数字。`);
    } else {
      rankWeightSum += val;
    }
  }
  if (rankWeightSum <= 0) {
    errors.push("五项全局推荐分权重之和必须大于 0。");
  }

  for (const [key, val] of Object.entries(normalized.feedback_weights)) {
    if (!Number.isFinite(val) || val < 0) {
      errors.push(`反馈信号权重 ${key} 必须为非负数字。`);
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

export function buildEffectivenessCards(summary: EffectivenessSummaryDto): EffectivenessCard[] {
  return [
    {
      id: "like_rate",
      label: "点赞率",
      value: formatEffectivenessRate(summary.like_rate),
      detail: `${summary.likes} / ${summary.exposures} 次曝光`,
    },
    {
      id: "dislike_rate",
      label: "点踩率",
      value: formatEffectivenessRate(summary.dislike_rate),
      detail: `${summary.dislikes} / ${summary.exposures} 次曝光`,
    },
    {
      id: "effective_read_rate",
      label: "有效阅读率",
      value: formatEffectivenessRate(summary.effective_read_rate),
      detail: `${summary.effective_reads} / ${summary.exposures} 次曝光`,
    },
    {
      id: "topic_dedup_ratio",
      label: "话题去重比",
      value: formatDiversityMetric(summary.avg_topic_dedup_ratio),
      detail: `入选池共 ${summary.pool_size} 篇`,
    },
    {
      id: "avg_pairwise_cosine_distance",
      label: "平均两两余弦距离",
      value: formatDiversityMetric(summary.avg_pairwise_cosine_distance),
      detail: "越高代表入选池越多样",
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

export const RSS_PIPELINE_STAGES: Array<{ id: string; label: string }> = [
  { id: "rss", label: "RSS 拉取" },
  { id: "dedupe", label: "三层去重" },
  { id: "prefilter", label: "向量初筛" },
  { id: "understand", label: "理解与评分" },
  { id: "coarse_rank", label: "粗排" },
  { id: "rerank", label: "精排" },
  { id: "select_pool", label: "入选池筛选" },
  { id: "enrich", label: "深度分析" },
];

export const ACTIVE_SEARCH_PIPELINE_STAGES: Array<{ id: string; label: string }> = [
  { id: "active_search", label: "主动搜索" },
  { id: "dedupe", label: "三层去重" },
  { id: "prefilter", label: "向量初筛" },
  { id: "understand", label: "理解与评分" },
  { id: "coarse_rank", label: "粗排" },
  { id: "rerank", label: "精排" },
  { id: "select_pool", label: "入选池筛选" },
  { id: "enrich", label: "深度分析" },
];

export const INTEREST_PIPELINE_STAGES: Array<{ id: string; label: string }> = [
  { id: "corpus_scan", label: "扫描文档" },
  { id: "bookmark_cluster", label: "收藏聚类" },
  { id: "doc_map", label: "P01 分批提取" },
  { id: "profile_reduce", label: "P02 归约关注点" },
  { id: "wiki_seed", label: "Wiki 演化" },
  { id: "rss_classify", label: "RSS 源分类" },
  { id: "finalize", label: "生成完成" },
];

export const LOG_STAGE_LABELS: Record<string, string> = {
  rss: "RSS 拉取",
  active_search: "主动搜索",
  bookmarks: "平台收藏",
  bookmark_sync: "平台收藏",
  dedupe: "三层去重",
  prefilter: "向量初筛",
  understand: "理解与评分",
  coarse_rank: "粗排",
  rerank: "精排",
  select_pool: "入选池筛选",
  enrich: "深度分析",
  hydrate: "全文抓取",
  translate: "内容翻译",
  summarize: "深度分析",
  rank: "入选池筛选",
  persona_evolve: "画像演化",
  同步完成: "同步完成",
  cancelled: "已中断",
  failed: "执行失败",
  corpus_scan: "扫描文档",
  bookmark_cluster: "收藏聚类",
  doc_map: "P01 提取",
  profile_reduce: "P02 归约",
  wiki_seed: "Wiki 演化",
  interest_bootstrap: "画像初始化",
  rss_classify: "RSS 源分类",
  finalize: "关注点完成",
  interest_queue: "更新队列",
  interest_gen: "关注点生成",
  cold_start: "冷启动",
  daily_sync: "RSS 采集",
  tq_enqueue: "入队",
  tq_probe: "连通性探测",
  tq_start: "开始翻译",
  tq_item: "单篇完成",
  tq_titles: "标题批完成",
  tq_failed: "单篇失败",
  tq_backoff: "冷却退避",
  tq_preempt: "优先级切换",
  tq_completed: "本轮完成",
  tq_paused: "已中断",
  tq_evicted: "来源清除",
  tq_idle: "已全部翻译",
  tq_cancelled: "已取消",
};

export type SyncLogCategory = SyncLogEntry["category"];

export const TRANSLATION_TIER_LABELS: Record<TranslationTierDto, string> = {
  active_search: "主动搜索",
  rss_pool: "RSS 推荐",
  bookmarks: "外部收藏",
  rss_rest: "RSS 其余",
};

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
  state: ContentProfilesStateDto
): { valid: boolean; error: string | null } {
  if (!Number.isInteger(state.daily_max_items) || state.daily_max_items < 1 || state.daily_max_items > 500) {
    return { valid: false, error: "每日总上限须为 1–500 的整数" };
  }
  const ratio = state.max_topic_ratio ?? 0.25;
  if (!Number.isFinite(ratio) || ratio < 0.05 || ratio > 1) {
    return { valid: false, error: "单话题占比上限须在 0.05–1 之间" };
  }
  for (const p of state.profiles) {
    const label = p.display_name || p.name || p.id;
    const r = p.rules;
    if (r.min_score != null && (!Number.isFinite(r.min_score) || r.min_score < 0 || r.min_score > 10)) {
      return { valid: false, error: `${label} 的最低通过分须在 0–10 之间` };
    }
    if (
      r.decay_half_life_days != null &&
      (!Number.isFinite(r.decay_half_life_days) || r.decay_half_life_days < 0.5 || r.decay_half_life_days > 365)
    ) {
      return { valid: false, error: `${label} 的半衰期须在 0.5–365 天之间` };
    }
    if (!Number.isInteger(r.tools_max_requests) || r.tools_max_requests < 0 || r.tools_max_requests > 3) {
      return { valid: false, error: `${label} 的单条最大请求数须为 0–3 的整数` };
    }
    if (
      r.quota_max_daily_items != null &&
      (!Number.isInteger(r.quota_max_daily_items) || r.quota_max_daily_items < 1 || r.quota_max_daily_items > 500)
    ) {
      return { valid: false, error: `${label} 的每日上限须为 1–500 的整数` };
    }
    if (
      r.quota_max_topic_ratio != null &&
      (!Number.isFinite(r.quota_max_topic_ratio) || r.quota_max_topic_ratio < 0.05 || r.quota_max_topic_ratio > 1)
    ) {
      return { valid: false, error: `${label} 的单话题占比须在 0.05–1 之间` };
    }
    if (
      r.quota_max_per_source != null &&
      (!Number.isInteger(r.quota_max_per_source) || r.quota_max_per_source < 1 || r.quota_max_per_source > 500)
    ) {
      return { valid: false, error: `${label} 的单来源上限须为 1–500 的整数` };
    }
  }
  return { valid: true, error: null };
}
