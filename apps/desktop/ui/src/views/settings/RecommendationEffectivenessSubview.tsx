import { type KeyboardEvent, useCallback, useEffect, useRef, useState } from "react";
import { Ban, Plus, RefreshCw, RotateCcw, ShieldOff, TrendingUp } from "lucide-react";
import { localizeBackendMessage, type TranslationKey, useI18n } from "../../i18n";
import {
  addBlockRule,
  getRecommenderEffectiveness,
  listBlockRules,
  removeBlockRule,
} from "../../lib/ipc";
import type {
  BlockRuleDto,
  BlockRuleKindDto,
  FeedbackSignalWeightsDto,
  GlobalRankWeightsDto,
  RecommenderEffectivenessResponse,
  SettingsConfig,
} from "../../lib/types";
import {
  buildDailyTrendSeries,
  buildEffectivenessCards,
  computeWeightShares,
  DEFAULT_FEEDBACK_WEIGHTS,
  DEFAULT_RANK_WEIGHTS,
  formatDiversityMetric,
  formatEffectivenessRate,
  normalizeBlockRuleInput,
  normalizeRecommendationConfig,
  validateRecommendationConfig,
} from "./settingsState";

interface RecommendationEffectivenessSubviewProps {
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  dailyMaxItems?: number;
  onScheduleSettingsSave: (next: SettingsConfig) => void;
  onFlushSettingsSave: () => void;
  onNotify: (msg: string) => void;
}

const RANK_WEIGHT_FIELDS: Array<{
  key: keyof GlobalRankWeightsDto;
  labelKey: TranslationKey;
  hintKey: TranslationKey;
}> = [
  {
    key: "quality",
    labelKey: "settingsSub.metrics.rankWeight.quality.label",
    hintKey: "settingsSub.metrics.rankWeight.quality.hint",
  },
  {
    key: "local_interest",
    labelKey: "shell.score.local_interest",
    hintKey: "settingsSub.metrics.rankWeight.local_interest.hint",
  },
  {
    key: "llm_semantic",
    labelKey: "shell.score.llm_semantic",
    hintKey: "settingsSub.metrics.rankWeight.llm_semantic.hint",
  },
  {
    key: "info_gain",
    labelKey: "shell.score.info_gain",
    hintKey: "settingsSub.metrics.rankWeight.info_gain.hint",
  },
  {
    key: "exploration",
    labelKey: "settingsSub.metrics.rankWeight.exploration.label",
    hintKey: "settingsSub.metrics.rankWeight.exploration.hint",
  },
];

const FEEDBACK_WEIGHT_FIELDS: Array<{
  key: keyof FeedbackSignalWeightsDto;
  labelKey: TranslationKey;
  polarityKey: TranslationKey;
}> = [
  {
    key: "like",
    labelKey: "settingsSub.metrics.feedbackWeight.like.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.like.polarity",
  },
  {
    key: "favorite",
    labelKey: "settingsSub.metrics.feedbackWeight.favorite.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.favorite.polarity",
  },
  {
    key: "external_bookmark",
    labelKey: "settingsSub.metrics.feedbackWeight.external_bookmark.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.external_bookmark.polarity",
  },
  {
    key: "effective_read",
    labelKey: "settingsSub.metrics.feedbackWeight.effective_read.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.effective_read.polarity",
  },
  {
    key: "click",
    labelKey: "settingsSub.metrics.feedbackWeight.click.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.click.polarity",
  },
  {
    key: "disagree",
    labelKey: "settingsSub.metrics.feedbackWeight.disagree.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.disagree.polarity",
  },
  {
    key: "dislike",
    labelKey: "settingsSub.metrics.feedbackWeight.dislike.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.dislike.polarity",
  },
  {
    key: "not_interested",
    labelKey: "settingsSub.metrics.feedbackWeight.not_interested.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.not_interested.polarity",
  },
  {
    key: "ignored_impression",
    labelKey: "settingsSub.metrics.feedbackWeight.ignored_impression.label",
    polarityKey: "settingsSub.metrics.feedbackWeight.ignored_impression.polarity",
  },
];

function formatIsoDay(raw: string): string {
  return /^\d{4}-\d{2}-\d{2}$/.test(raw) ? `${raw}T00:00:00` : raw;
}

function parseNonNegFloat(raw: string): number | null {
  if (raw.trim() === "") return null;
  const val = Number(raw);
  return Number.isFinite(val) ? val : null;
}

export function RecommendationEffectivenessSubview({
  settings,
  loadingSettings,
  dailyMaxItems,
  onScheduleSettingsSave,
  onFlushSettingsSave,
  onNotify,
}: RecommendationEffectivenessSubviewProps) {
  const { t, formatDateTime, formatNumber } = useI18n();
  const [effectiveness, setEffectiveness] = useState<RecommenderEffectivenessResponse | null>(null);
  const [loadingEff, setLoadingEff] = useState(false);
  const [trendRange, setTrendRange] = useState<"7d" | "30d">("7d");

  const [blockRules, setBlockRules] = useState<BlockRuleDto[]>([]);
  const [loadingBlocks, setLoadingBlocks] = useState(false);
  const [visibleSourceRules, setVisibleSourceRules] = useState(100);
  const [newBlockKind, setNewBlockKind] = useState<BlockRuleKindDto>("source");
  const [newBlockValue, setNewBlockValue] = useState("");
  const [newBlockLabel, setNewBlockLabel] = useState("");
  const [blockBusy, setBlockBusy] = useState(false);

  const tRef = useRef(t);
  tRef.current = t;

  const refreshEffectiveness = useCallback(async () => {
    setLoadingEff(true);
    try {
      const res = await getRecommenderEffectiveness();
      setEffectiveness(res);
    } catch (err) {
      onNotify(
        tRef.current("settingsSub.metrics.loadFailed", {
          error: localizeBackendMessage(String(err), tRef.current),
        })
      );
    } finally {
      setLoadingEff(false);
    }
  }, [onNotify]);

  const refreshBlockRules = useCallback(async () => {
    setLoadingBlocks(true);
    try {
      const list = await listBlockRules();
      setBlockRules(list);
    } catch (err) {
      onNotify(
        tRef.current("settingsSub.metrics.block.loadFailed", {
          error: localizeBackendMessage(String(err), tRef.current),
        })
      );
    } finally {
      setLoadingBlocks(false);
    }
  }, [onNotify]);

  useEffect(() => {
    void refreshEffectiveness();
    void refreshBlockRules();
  }, [refreshEffectiveness, refreshBlockRules]);

  const handleAddBlock = async () => {
    const req = normalizeBlockRuleInput(newBlockKind, newBlockValue, newBlockLabel);
    if (!req || blockBusy) return;
    setBlockBusy(true);
    try {
      const created = await addBlockRule(req);
      setBlockRules((prev) => [created, ...prev.filter((r) => r.id !== created.id)]);
      setNewBlockValue("");
      setNewBlockLabel("");
      onNotify(
        req.kind === "source"
          ? t("settingsSub.metrics.block.addedSource", { value: req.value })
          : t("settingsSub.metrics.block.addedTopic", { value: req.value })
      );
    } catch (err) {
      onNotify(
        t("settingsSub.metrics.block.addFailed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    } finally {
      setBlockBusy(false);
    }
  };

  const handleRemoveBlock = async (rule: BlockRuleDto) => {
    if (blockBusy) return;
    setBlockBusy(true);
    try {
      await removeBlockRule(rule.id);
      setBlockRules((prev) => prev.filter((r) => r.id !== rule.id));
      onNotify(
        t("settingsSub.metrics.block.removed", { name: rule.label || rule.value })
      );
    } catch (err) {
      onNotify(
        t("settingsSub.metrics.block.removeFailed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    } finally {
      setBlockBusy(false);
    }
  };

  const activeSummary = effectiveness
    ? trendRange === "7d"
      ? effectiveness.last_7_days
      : effectiveness.last_30_days
    : null;
  const activeCards = activeSummary
    ? buildEffectivenessCards(activeSummary).map((card) => {
        switch (card.id) {
          case "like_rate":
            return {
              ...card,
              label: t("settingsSub.metrics.card.likeRate.label"),
              detail: t("settingsSub.metrics.card.exposureDetail", {
                count: formatNumber(activeSummary.likes),
                exposures: formatNumber(activeSummary.exposures),
              }),
            };
          case "dislike_rate":
            return {
              ...card,
              label: t("settingsSub.metrics.card.dislikeRate.label"),
              detail: t("settingsSub.metrics.card.exposureDetail", {
                count: formatNumber(activeSummary.dislikes),
                exposures: formatNumber(activeSummary.exposures),
              }),
            };
          case "effective_read_rate":
            return {
              ...card,
              label: t("settingsSub.metrics.card.effectiveReadRate.label"),
              detail: t("settingsSub.metrics.card.exposureDetail", {
                count: formatNumber(activeSummary.effective_reads),
                exposures: formatNumber(activeSummary.exposures),
              }),
            };
          case "topic_dedup_ratio":
            return {
              ...card,
              label: t("settingsSub.metrics.card.topicDedupRatio.label"),
              detail: t("settingsSub.metrics.card.poolSizeDetail", {
                count: activeSummary.pool_size,
              }),
            };
          case "avg_pairwise_cosine_distance":
            return {
              ...card,
              label: t("settingsSub.metrics.card.cosineDistance.label"),
              detail: t("settingsSub.metrics.card.cosineDistance.detail"),
            };
        }
      })
    : [];
  const trendSeries = activeSummary ? buildDailyTrendSeries(activeSummary.daily) : [];

  const rec = settings ? normalizeRecommendationConfig(settings.recommendation) : null;
  const validation = settings ? validateRecommendationConfig(settings.recommendation) : null;
  const localizedValidationErrors = (() => {
    if (!rec || !validation || validation.valid) return [];
    const errors: string[] = [];
    if (
      rec.prefilter_budget_k !== null &&
      (!Number.isFinite(rec.prefilter_budget_k) || rec.prefilter_budget_k < 1)
    ) {
      errors.push(t("settingsSub.metrics.validation.prefilterK"));
    }
    if (!Number.isFinite(rec.rerank_budget_m) || rec.rerank_budget_m < 1) {
      errors.push(t("settingsSub.metrics.validation.rerankM"));
    }
    for (const [key, val] of Object.entries(rec.rank_weights)) {
      if (!Number.isFinite(val) || val < 0) {
        errors.push(t("settingsSub.metrics.validation.rankWeightInvalid", { key }));
      }
    }
    if (validation.rankWeightSum <= 0) {
      errors.push(t("settingsSub.metrics.validation.rankWeightSum"));
    }
    for (const [key, val] of Object.entries(rec.feedback_weights)) {
      if (!Number.isFinite(val) || val < 0) {
        errors.push(t("settingsSub.metrics.validation.feedbackWeightInvalid", { key }));
      }
    }
    return errors;
  })();
  const shares = rec ? computeWeightShares(rec.rank_weights) : null;

  const updateRecommendation = (patch: Partial<SettingsConfig["recommendation"]>) => {
    if (!settings) return;
    onScheduleSettingsSave({
      ...settings,
      recommendation: {
        ...settings.recommendation,
        ...patch,
      },
    });
  };

  const handleNumberKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      onFlushSettingsSave();
      e.currentTarget.blur();
    }
  };

  const sourceRules = blockRules.filter((r) => r.kind === "source");
  const topicRules = blockRules.filter((r) => r.kind === "topic");

  return (
    <div className="space-y-5">
      {/* 1. Effectiveness dashboard */}
      <section
        className="space-y-3 rounded-[6px] border p-4"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="flex items-center gap-1.5 text-[14px] font-semibold">
              <TrendingUp size={15} style={{ color: "var(--accent)" }} />
              <span>{t("settingsSub.metrics.title")}</span>
            </h2>
            <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              {t("settingsSub.metrics.subtitle")}
            </p>
          </div>
          <div className="flex items-center gap-2">
            <div className="segmented" role="tablist" aria-label={t("settingsSub.metrics.rangeAriaLabel")}>
              <button
                type="button"
                role="tab"
                aria-selected={trendRange === "7d"}
                onClick={() => setTrendRange("7d")}
                className="segmented-item"
              >
                {t("settingsSub.metrics.range7d")}
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={trendRange === "30d"}
                onClick={() => setTrendRange("30d")}
                className="segmented-item"
              >
                {t("settingsSub.metrics.range30d")}
              </button>
            </div>
            <button
              type="button"
              disabled={loadingEff}
              onClick={() => void refreshEffectiveness()}
              className="btn-base btn-secondary btn-sm"
            >
              <RefreshCw size={12} className={loadingEff ? "animate-spin" : ""} />
              <span>{t("common.refresh")}</span>
            </button>
          </div>
        </div>

        {!effectiveness ? (
          <div className="py-4 text-[12.5px]" style={{ color: "var(--ink-muted)" }}>
            {loadingEff ? t("settingsSub.metrics.loading") : t("settingsSub.metrics.empty")}
          </div>
        ) : (
          <div className="space-y-3">
            {/* 5 detailed metric cards for selected window */}
            <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-3 lg:grid-cols-5">
              {activeCards.map((card) => (
                <div
                  key={card.id}
                  className="rounded-[5px] border p-2.5"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
                >
                  <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                    {card.label}
                  </div>
                  <div className="mt-1 font-mono text-[16px] font-semibold tabular-nums" style={{ color: "var(--ink)" }}>
                    {card.value}
                  </div>
                  <div className="mt-0.5 text-[10.5px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                    {card.detail}
                  </div>
                </div>
              ))}
            </div>

            {/* Daily trend chart (pure SVG/CSS bars) */}
            <div
              className="space-y-2 rounded-[5px] border p-3"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
            >
              <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px]">
                <span className="font-medium" style={{ color: "var(--ink)" }}>
                  {t("settingsSub.metrics.trend.title", {
                    start: activeSummary?.start_date
                      ? formatDateTime(formatIsoDay(activeSummary.start_date), {
                          year: "numeric",
                          month: "2-digit",
                          day: "2-digit",
                        })
                      : "—",
                    end: activeSummary?.end_date
                      ? formatDateTime(formatIsoDay(activeSummary.end_date), {
                          year: "numeric",
                          month: "2-digit",
                          day: "2-digit",
                        })
                      : "—",
                  })}
                </span>
                <div className="flex items-center gap-3 text-[11px]" style={{ color: "var(--ink-secondary)" }}>
                  <span className="inline-flex items-center gap-1">
                    <span className="inline-block h-2 w-2 rounded-full" style={{ backgroundColor: "var(--success)" }} />
                    {t("settingsSub.metrics.card.likeRate.label")}
                  </span>
                  <span className="inline-flex items-center gap-1">
                    <span className="inline-block h-2 w-2 rounded-full" style={{ backgroundColor: "var(--danger)" }} />
                    {t("settingsSub.metrics.card.dislikeRate.label")}
                  </span>
                  <span className="inline-flex items-center gap-1">
                    <span className="inline-block h-2 w-2 rounded-full" style={{ backgroundColor: "var(--accent)" }} />
                    {t("settingsSub.metrics.card.effectiveReadRate.label")}
                  </span>
                </div>
              </div>

              {trendSeries.length === 0 ? (
                <div className="py-5 text-center text-[12px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.metrics.trend.empty")}
                </div>
              ) : (
                <div className="overflow-x-auto">
                  <div className="flex min-w-max items-end gap-1.5 px-1 pt-2 pb-1">
                    {trendSeries.map((pt) => {
                      const likeH = pt.like_rate !== null ? Math.max(2, Math.round(pt.like_rate * 76)) : 2;
                      const dislikeH =
                        pt.dislike_rate !== null ? Math.max(2, Math.round(pt.dislike_rate * 76)) : 2;
                      const readH =
                        pt.effective_read_rate !== null
                          ? Math.max(2, Math.round(pt.effective_read_rate * 76))
                          : 2;
                      const formattedDate = formatDateTime(formatIsoDay(pt.metric_date), {
                        year: "numeric",
                        month: "2-digit",
                        day: "2-digit",
                      });
                      const shortDate = formatDateTime(formatIsoDay(pt.metric_date), {
                        month: "2-digit",
                        day: "2-digit",
                      });
                      const tooltip = [
                        formattedDate,
                        t("settingsSub.metrics.trend.tooltip.poolExposures", {
                          pool: formatNumber(pt.pool_size),
                          exposures: formatNumber(pt.exposures),
                        }),
                        t("settingsSub.metrics.trend.tooltip.likeRate", {
                          value: formatEffectivenessRate(pt.like_rate),
                        }),
                        t("settingsSub.metrics.trend.tooltip.dislikeRate", {
                          value: formatEffectivenessRate(pt.dislike_rate),
                        }),
                        t("settingsSub.metrics.trend.tooltip.effectiveReadRate", {
                          value: formatEffectivenessRate(pt.effective_read_rate),
                        }),
                        t("settingsSub.metrics.trend.tooltip.topicDedupRatio", {
                          value: formatDiversityMetric(pt.topic_dedup_ratio),
                        }),
                        t("settingsSub.metrics.trend.tooltip.cosineDistance", {
                          value: formatDiversityMetric(pt.avg_pairwise_cosine_distance),
                        }),
                      ].join("\n");
                      return (
                        <div
                          key={pt.metric_date}
                          title={tooltip}
                          className="flex flex-col items-center gap-1"
                        >
                          <div className="flex h-[80px] items-end gap-[2px]">
                            <span
                              className="w-[6px] rounded-t-[2px]"
                              style={{
                                height: `${likeH}px`,
                                backgroundColor:
                                  pt.like_rate !== null ? "var(--success)" : "var(--bg-subtle)",
                              }}
                            />
                            <span
                              className="w-[6px] rounded-t-[2px]"
                              style={{
                                height: `${dislikeH}px`,
                                backgroundColor:
                                  pt.dislike_rate !== null ? "var(--danger)" : "var(--bg-subtle)",
                              }}
                            />
                            <span
                              className="w-[6px] rounded-t-[2px]"
                              style={{
                                height: `${readH}px`,
                                backgroundColor:
                                  pt.effective_read_rate !== null
                                    ? "var(--accent)"
                                    : "var(--bg-subtle)",
                              }}
                            />
                          </div>
                          <span className="font-mono text-[10px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                            {shortDate}
                          </span>
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          </div>
        )}
      </section>

      {/* 2. Global recommender parameters (K/M, 5 rank weights, 9 feedback weights) */}
      {!settings || !rec || !validation || !shares ? (
        <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingSettings
            ? t("settingsSub.metrics.params.loading")
            : t("settingsSub.metrics.params.empty")}
        </div>
      ) : (
        <section
          className="space-y-4 rounded-[6px] border p-4"
          style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
        >
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div>
              <h2 className="text-[14px] font-semibold">{t("settingsSub.metrics.params.title")}</h2>
              <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                {t("settingsSub.metrics.params.subtitle")}
              </p>
            </div>
            <button
              type="button"
              onClick={() => {
                updateRecommendation({
                  prefilter_budget_k: null,
                  rerank_budget_m: 60,
                  rank_weights: { ...DEFAULT_RANK_WEIGHTS },
                  feedback_weights: { ...DEFAULT_FEEDBACK_WEIGHTS },
                });
                onFlushSettingsSave();
                onNotify(t("settingsSub.metrics.params.resetNotify"));
              }}
              className="btn-base btn-secondary btn-sm shrink-0"
              title={t("settingsSub.metrics.params.resetTitle")}
            >
              <RotateCcw size={12} />
              <span>{t("settingsSub.metrics.params.reset")}</span>
            </button>
          </div>

          {/* 3 human-friendly strategy presets */}
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
            {[
              {
                id: "focused",
                name: t("settingsSub.metrics.presets.focused.name"),
                desc: t("settingsSub.metrics.presets.focused.desc"),
                weights: {
                  quality: 0.35,
                  local_interest: 0.25,
                  llm_semantic: 0.25,
                  info_gain: 0.1,
                  exploration: 0.05,
                },
                rerankM: 45,
              },
              {
                id: "balanced",
                name: t("settingsSub.metrics.presets.balanced.name"),
                desc: t("settingsSub.metrics.presets.balanced.desc"),
                weights: { ...DEFAULT_RANK_WEIGHTS },
                rerankM: 60,
              },
              {
                id: "explore",
                name: t("settingsSub.metrics.presets.explore.name"),
                desc: t("settingsSub.metrics.presets.explore.desc"),
                weights: {
                  quality: 0.2,
                  local_interest: 0.15,
                  llm_semantic: 0.2,
                  info_gain: 0.25,
                  exploration: 0.2,
                },
                rerankM: 80,
              },
            ].map((preset) => {
              const isMatch =
                Math.abs(rec.rank_weights.quality - preset.weights.quality) < 0.01 &&
                Math.abs(rec.rank_weights.exploration - preset.weights.exploration) < 0.01 &&
                Math.abs(rec.rank_weights.info_gain - preset.weights.info_gain) < 0.01;
              return (
                <button
                  key={preset.id}
                  type="button"
                  onClick={() => {
                    updateRecommendation({
                      rerank_budget_m: preset.rerankM,
                      rank_weights: preset.weights,
                    });
                    onFlushSettingsSave();
                    onNotify(
                      t("settingsSub.metrics.presets.switchedNotify", { name: preset.name })
                    );
                  }}
                  className="rounded-[6px] border p-2.5 text-left transition-colors hover:border-[var(--accent)]"
                  style={{
                    borderColor: isMatch ? "var(--accent)" : "var(--border)",
                    backgroundColor: isMatch ? "var(--accent-soft)" : "var(--bg-surface)",
                  }}
                >
                  <div className="text-[12.5px] font-semibold" style={{ color: isMatch ? "var(--accent)" : "var(--ink)" }}>
                    {preset.name}
                  </div>
                  <div className="mt-0.5 text-[11px] leading-snug" style={{ color: "var(--ink-secondary)" }}>
                    {preset.desc}
                  </div>
                </button>
              );
            })}
          </div>

          {/* Advanced K/M & 14 numeric weights tucked inside progressive disclosure */}
          <details
            open={!validation.valid}
            className="group rounded-[5px] border"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
          >
            <summary
              className="flex items-center justify-between gap-2 px-3 py-2 text-[12.5px] font-medium"
              style={{ color: "var(--ink-secondary)" }}
            >
              <span>{t("settingsSub.metrics.advanced.title")}</span>
              <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                {t("settingsSub.metrics.advanced.hint")}
              </span>
            </summary>
            <div className="space-y-4 border-t p-3" style={{ borderColor: "var(--border)" }}>
          {/* K / M budgets */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label className="block text-[12px]">
              <span className="font-medium">{t("settingsSub.metrics.budget.prefilterLabel")}</span>
              <input
                type="number"
                min={1}
                step={1}
                placeholder={
                  dailyMaxItems
                    ? t("settingsSub.metrics.budget.prefilterPlaceholderDefault", {
                        value: formatNumber(dailyMaxItems * 5),
                      })
                    : t("settingsSub.metrics.budget.prefilterPlaceholderAuto")
                }
                value={settings.recommendation.prefilter_budget_k ?? ""}
                onChange={(e) => {
                  const raw = e.target.value.trim();
                  if (raw === "") {
                    updateRecommendation({ prefilter_budget_k: null });
                    return;
                  }
                  const n = Number.parseInt(raw, 10);
                  if (Number.isFinite(n)) updateRecommendation({ prefilter_budget_k: n });
                }}
                onBlur={onFlushSettingsSave}
                onKeyDown={handleNumberKeyDown}
                className="input-desktop mt-1 w-full tabular-nums"
              />
            </label>
            <label className="block text-[12px]">
              <span className="font-medium">{t("settingsSub.metrics.budget.rerankLabel")}</span>
              <input
                type="number"
                min={1}
                step={1}
                value={settings.recommendation.rerank_budget_m}
                onChange={(e) => {
                  const n = Number.parseInt(e.target.value, 10);
                  if (Number.isFinite(n)) updateRecommendation({ rerank_budget_m: n });
                }}
                onBlur={onFlushSettingsSave}
                onKeyDown={handleNumberKeyDown}
                className="input-desktop mt-1 w-full tabular-nums"
              />
            </label>
          </div>

          {/* 5 global rank weights */}
          <div className="space-y-2 border-t pt-3" style={{ borderColor: "var(--border)" }}>
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <h3 className="text-[13px] font-semibold">{t("settingsSub.metrics.rankWeights.title")}</h3>
              <span
                className="font-mono text-[11.5px] tabular-nums"
                style={{ color: validation.rankWeightSum > 0 ? "var(--ink-muted)" : "var(--danger)" }}
              >
                {t("settingsSub.metrics.rankWeights.sum", {
                  sum: formatNumber(validation.rankWeightSum, {
                    minimumFractionDigits: 2,
                    maximumFractionDigits: 2,
                  }),
                })}
              </span>
            </div>
            <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-5">
              {RANK_WEIGHT_FIELDS.map((field) => (
                <label key={field.key} className="block text-[12px]">
                  <span className="flex items-center justify-between gap-1">
                    <span className="font-medium">{t(field.labelKey)}</span>
                    <span className="tabular-nums text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                      {shares[field.key]}%
                    </span>
                  </span>
                  <input
                    type="number"
                    min={0}
                    step={0.05}
                    value={rec.rank_weights[field.key]}
                    onChange={(e) => {
                      const val = parseNonNegFloat(e.target.value);
                      if (val !== null) {
                        updateRecommendation({
                          rank_weights: {
                            ...settings.recommendation.rank_weights,
                            [field.key]: val,
                          },
                        });
                      }
                    }}
                    onBlur={onFlushSettingsSave}
                    onKeyDown={handleNumberKeyDown}
                    className="input-desktop mt-1 w-full tabular-nums"
                  />
                  <span className="mt-0.5 block text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                    {t(field.hintKey)}
                  </span>
                </label>
              ))}
            </div>
          </div>

          {/* 9 feedback signal weights */}
          <div className="space-y-2 border-t pt-3" style={{ borderColor: "var(--border)" }}>
            <h3 className="text-[13px] font-semibold">{t("settingsSub.metrics.feedbackWeights.title")}</h3>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
              {FEEDBACK_WEIGHT_FIELDS.map((field) => (
                <label key={field.key} className="block text-[12px]">
                  <span className="flex items-center justify-between gap-1">
                    <span className="font-medium">{t(field.labelKey)}</span>
                    <span className="text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                      {t(field.polarityKey)}
                    </span>
                  </span>
                  <input
                    type="number"
                    min={0}
                    step={0.05}
                    value={rec.feedback_weights[field.key]}
                    onChange={(e) => {
                      const val = parseNonNegFloat(e.target.value);
                      if (val !== null) {
                        updateRecommendation({
                          feedback_weights: {
                            ...settings.recommendation.feedback_weights,
                            [field.key]: val,
                          },
                        });
                      }
                    }}
                    onBlur={onFlushSettingsSave}
                    onKeyDown={handleNumberKeyDown}
                    className="input-desktop mt-1 w-full tabular-nums"
                  />
                </label>
              ))}
            </div>
          </div>
            </div>
          </details>

          {!validation.valid && (
            <div
              role="alert"
              className="space-y-0.5 rounded-[5px] border px-3 py-2 text-[12px]"
              style={{
                borderColor: "var(--danger)",
                backgroundColor: "var(--danger-soft)",
                color: "var(--danger)",
              }}
            >
              {localizedValidationErrors.map((err, i) => (
                <div key={i}>{err}</div>
              ))}
            </div>
          )}
        </section>
      )}

      {/* 3. Block rules management */}
      <section
        className="space-y-3 rounded-[6px] border p-4"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="flex items-center gap-1.5 text-[14px] font-semibold">
              <Ban size={14} style={{ color: "var(--danger)" }} />
              <span>{t("settingsSub.metrics.block.title")}</span>
            </h2>
            <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              {t("settingsSub.metrics.block.subtitle")}
            </p>
          </div>
          <button
            type="button"
            disabled={loadingBlocks}
            onClick={() => void refreshBlockRules()}
            className="btn-base btn-secondary btn-sm"
          >
            <RefreshCw size={12} className={loadingBlocks ? "animate-spin" : ""} />
            <span>{t("common.refresh")}</span>
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <select
            aria-label={t("settingsSub.metrics.block.kindAriaLabel")}
            value={newBlockKind}
            onChange={(e) => setNewBlockKind(e.target.value as BlockRuleKindDto)}
            className="input-desktop w-[108px]"
          >
            <option value="source">{t("settingsSub.metrics.block.kind.source")}</option>
            <option value="topic">{t("settingsSub.metrics.block.kind.topic")}</option>
          </select>
          <input
            type="text"
            aria-label={t("settingsSub.metrics.block.valueAriaLabel")}
            value={newBlockValue}
            onChange={(e) => setNewBlockValue(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && newBlockValue.trim()) {
                e.preventDefault();
                void handleAddBlock();
              }
            }}
            placeholder={
              newBlockKind === "source"
                ? t("settingsSub.metrics.block.valuePlaceholder.source")
                : t("settingsSub.metrics.block.valuePlaceholder.topic")
            }
            className="input-desktop min-w-[180px] flex-1"
          />
          <input
            type="text"
            aria-label={t("settingsSub.metrics.block.noteAriaLabel")}
            value={newBlockLabel}
            onChange={(e) => setNewBlockLabel(e.target.value)}
            placeholder={t("settingsSub.metrics.block.notePlaceholder")}
            className="input-desktop w-[150px]"
          />
          <button
            type="button"
            disabled={blockBusy || !newBlockValue.trim()}
            onClick={() => void handleAddBlock()}
            className="btn-base btn-secondary"
          >
            <Plus size={12} />
            <span>{t("settingsSub.metrics.block.add")}</span>
          </button>
        </div>

        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          {(
            [
              {
                key: "sources",
                title: t("settingsSub.metrics.block.sourcesTitle"),
                emptyText: t("settingsSub.metrics.block.emptySources"),
                items: sourceRules,
              },
              {
                key: "topics",
                title: t("settingsSub.metrics.block.topicsTitle"),
                emptyText: t("settingsSub.metrics.block.emptyTopics"),
                items: topicRules,
              },
            ] as const
          ).map(({ key, title, emptyText, items }) => (
            <div
              key={key}
              className="rounded-[5px] border p-2.5"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
            >
              <div className="mb-2 flex items-center justify-between text-[12px] font-semibold">
                <span>{title}</span>
                <span className="tabular-nums text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("common.itemCount", { count: items.length })}
                </span>
              </div>
              {items.length === 0 ? (
                <div className="py-2 text-[12px]" style={{ color: "var(--ink-muted)" }}>
                  {emptyText}
                </div>
              ) : (
                <div className="space-y-1.5">
                  {(key === "sources" ? items.slice(0, visibleSourceRules) : items).map((rule) => (
                    <div
                      key={rule.id}
                      className="flex items-center justify-between gap-2 rounded-[4px] border px-2.5 py-1.5 text-[12px]"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <div className="min-w-0 flex-1">
                        <div className="truncate font-medium">
                          {rule.label ? `${rule.label} (${rule.value})` : rule.value}
                        </div>
                        <div className="text-[10.5px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                          {formatDateTime(rule.created_at, {
                            year: "numeric",
                            month: "2-digit",
                            day: "2-digit",
                            hour: "2-digit",
                            minute: "2-digit",
                            hour12: false,
                          })}
                        </div>
                      </div>
                      <button
                        type="button"
                        disabled={blockBusy}
                        onClick={() => void handleRemoveBlock(rule)}
                        className="btn-base btn-ghost btn-sm shrink-0"
                        style={{ color: "var(--danger)" }}
                      >
                        <ShieldOff size={12} />
                        <span>{t("settingsSub.metrics.block.remove")}</span>
                      </button>
                    </div>
                  ))}
                  {key === "sources" && items.length > visibleSourceRules && (
                    <button
                      type="button"
                      onClick={() => setVisibleSourceRules((prev) => prev + 100)}
                      className="btn-base btn-secondary btn-sm w-full"
                    >
                      {t("settingsSub.metrics.block.showMore", {
                        remaining: formatNumber(items.length - visibleSourceRules),
                      })}
                    </button>
                  )}
                </div>
              )}
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
