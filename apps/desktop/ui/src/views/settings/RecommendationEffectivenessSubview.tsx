import { type KeyboardEvent, useCallback, useEffect, useState } from "react";
import { Ban, Plus, RefreshCw, ShieldOff, TrendingUp } from "lucide-react";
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

const RANK_WEIGHT_FIELDS: Array<{ key: keyof GlobalRankWeightsDto; label: string; hint: string }> = [
  { key: "quality", label: "质量", hint: "默认 0.25" },
  { key: "local_interest", label: "本地兴趣", hint: "默认 0.30" },
  { key: "llm_semantic", label: "LLM 语义", hint: "默认 0.25" },
  { key: "info_gain", label: "信息增量", hint: "默认 0.10" },
  { key: "exploration", label: "探索价值", hint: "默认 0.10" },
];

const FEEDBACK_WEIGHT_FIELDS: Array<{
  key: keyof FeedbackSignalWeightsDto;
  label: string;
  polarity: string;
}> = [
  { key: "like", label: "点赞", polarity: "强正 · 默认 1.0" },
  { key: "favorite", label: "站内收藏", polarity: "强正 · 默认 1.0" },
  { key: "external_bookmark", label: "外部收藏", polarity: "强正 · 默认 1.0" },
  { key: "effective_read", label: "有效阅读", polarity: "中正 · 默认 0.6" },
  { key: "click", label: "仅点击（含小组件）", polarity: "弱正 · 默认 0.2" },
  { key: "disagree", label: "反对", polarity: "弱正 · 默认 0.2" },
  { key: "dislike", label: "点踩", polarity: "强负 · 默认 1.0" },
  { key: "not_interested", label: "不感兴趣", polarity: "强负+话题惩罚 · 默认 1.5" },
  { key: "ignored_impression", label: "曝光 48h 未点击", polarity: "弱负 · 默认 0.05" },
];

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
  const [effectiveness, setEffectiveness] = useState<RecommenderEffectivenessResponse | null>(null);
  const [loadingEff, setLoadingEff] = useState(false);
  const [trendRange, setTrendRange] = useState<"7d" | "30d">("7d");

  const [blockRules, setBlockRules] = useState<BlockRuleDto[]>([]);
  const [loadingBlocks, setLoadingBlocks] = useState(false);
  const [newBlockKind, setNewBlockKind] = useState<BlockRuleKindDto>("source");
  const [newBlockValue, setNewBlockValue] = useState("");
  const [newBlockLabel, setNewBlockLabel] = useState("");
  const [blockBusy, setBlockBusy] = useState(false);

  const refreshEffectiveness = useCallback(async () => {
    setLoadingEff(true);
    try {
      const res = await getRecommenderEffectiveness();
      setEffectiveness(res);
    } catch (err) {
      onNotify(`加载推荐效果失败：${String(err)}`);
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
      onNotify(`加载屏蔽列表失败：${String(err)}`);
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
      onNotify(`已屏蔽${req.kind === "source" ? "来源" : "话题"}：${req.value}`);
    } catch (err) {
      onNotify(`添加屏蔽规则失败：${String(err)}`);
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
      onNotify(`已解除屏蔽：${rule.label || rule.value}`);
    } catch (err) {
      onNotify(`解除屏蔽失败：${String(err)}`);
    } finally {
      setBlockBusy(false);
    }
  };

  const activeSummary = effectiveness
    ? trendRange === "7d"
      ? effectiveness.last_7_days
      : effectiveness.last_30_days
    : null;
  const activeCards = activeSummary ? buildEffectivenessCards(activeSummary) : [];
  const trendSeries = activeSummary ? buildDailyTrendSeries(activeSummary.daily) : [];

  const rec = settings ? normalizeRecommendationConfig(settings.recommendation) : null;
  const validation = settings ? validateRecommendationConfig(settings.recommendation) : null;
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
              <span>推荐效果</span>
            </h2>
            <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              近 7 天与近 30 天的反馈转化率、入选池多样性与按天趋势。
            </p>
          </div>
          <div className="flex items-center gap-2">
            <div className="segmented" role="tablist" aria-label="统计周期">
              <button
                type="button"
                role="tab"
                aria-selected={trendRange === "7d"}
                onClick={() => setTrendRange("7d")}
                className="segmented-item"
              >
                近 7 天
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={trendRange === "30d"}
                onClick={() => setTrendRange("30d")}
                className="segmented-item"
              >
                近 30 天
              </button>
            </div>
            <button
              type="button"
              disabled={loadingEff}
              onClick={() => void refreshEffectiveness()}
              className="btn-base btn-secondary btn-sm"
            >
              <RefreshCw size={12} className={loadingEff ? "animate-spin" : ""} />
              <span>刷新</span>
            </button>
          </div>
        </div>

        {!effectiveness ? (
          <div className="py-4 text-[12.5px]" style={{ color: "var(--ink-muted)" }}>
            {loadingEff ? "正在加载推荐效果统计…" : "暂无推荐效果数据"}
          </div>
        ) : (
          <div className="space-y-3">
            {/* 7d vs 30d quick comparison strip */}
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              {(
                [
                  { label: "近 7 天汇总", data: effectiveness.last_7_days },
                  { label: "近 30 天汇总", data: effectiveness.last_30_days },
                ] as const
              ).map(({ label, data }) => (
                <div
                  key={label}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-[5px] border px-3 py-2 text-[11.5px] tabular-nums"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
                >
                  <span className="font-semibold" style={{ color: "var(--ink)" }}>
                    {label}
                  </span>
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5" style={{ color: "var(--ink-secondary)" }}>
                    <span>赞 {formatEffectivenessRate(data.like_rate)}</span>
                    <span>踩 {formatEffectivenessRate(data.dislike_rate)}</span>
                    <span>有效读 {formatEffectivenessRate(data.effective_read_rate)}</span>
                    <span>去重比 {formatDiversityMetric(data.avg_topic_dedup_ratio)}</span>
                    <span>余弦距 {formatDiversityMetric(data.avg_pairwise_cosine_distance)}</span>
                  </div>
                </div>
              ))}
            </div>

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
                  按天趋势（{activeSummary?.start_date} ~ {activeSummary?.end_date}）
                </span>
                <div className="flex items-center gap-3 text-[11px]" style={{ color: "var(--ink-secondary)" }}>
                  <span className="inline-flex items-center gap-1">
                    <span className="inline-block h-2 w-2 rounded-full" style={{ backgroundColor: "var(--success)" }} />
                    点赞率
                  </span>
                  <span className="inline-flex items-center gap-1">
                    <span className="inline-block h-2 w-2 rounded-full" style={{ backgroundColor: "var(--danger)" }} />
                    点踩率
                  </span>
                  <span className="inline-flex items-center gap-1">
                    <span className="inline-block h-2 w-2 rounded-full" style={{ backgroundColor: "var(--accent)" }} />
                    有效阅读率
                  </span>
                </div>
              </div>

              {trendSeries.length === 0 ? (
                <div className="py-5 text-center text-[12px]" style={{ color: "var(--ink-muted)" }}>
                  当前周期内暂无按天指标记录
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
                      const tooltip = [
                        pt.metric_date,
                        `入选池 ${pt.pool_size} / 曝光 ${pt.exposures}`,
                        `点赞率 ${formatEffectivenessRate(pt.like_rate)}`,
                        `点踩率 ${formatEffectivenessRate(pt.dislike_rate)}`,
                        `有效阅读率 ${formatEffectivenessRate(pt.effective_read_rate)}`,
                        `话题去重比 ${formatDiversityMetric(pt.topic_dedup_ratio)}`,
                        `平均两两余弦距 ${formatDiversityMetric(pt.avg_pairwise_cosine_distance)}`,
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
                            {pt.metric_date.slice(5)}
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
          {loadingSettings ? "正在读取推荐策略配置…" : "暂未读取到配置"}
        </div>
      ) : (
        <section
          className="space-y-4 rounded-[6px] border p-4"
          style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
        >
          <div>
            <h2 className="text-[14px] font-semibold">全局推荐参数</h2>
            <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              所有 Content Profile 共享同一套全局推荐分公式、预算上限与反馈信号权重；参数合法时输入完毕即自动生效并保存。
            </p>
          </div>

          {/* K / M budgets */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label className="block text-[12px]">
              <span className="font-medium">单日向量初筛预算 K（留空 = daily_max × 5）</span>
              <input
                type="number"
                min={1}
                step={1}
                placeholder={dailyMaxItems ? `默认 ${dailyMaxItems * 5}` : "默认 daily_max × 5"}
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
              <span className="font-medium">单日精排上限 M（默认 60）</span>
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
              <h3 className="text-[13px] font-semibold">五项全局推荐分权重</h3>
              <span
                className="font-mono text-[11.5px] tabular-nums"
                style={{ color: validation.rankWeightSum > 0 ? "var(--ink-muted)" : "var(--danger)" }}
              >
                合计 {validation.rankWeightSum.toFixed(2)}
              </span>
            </div>
            <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-5">
              {RANK_WEIGHT_FIELDS.map((field) => (
                <label key={field.key} className="block text-[12px]">
                  <span className="flex items-center justify-between gap-1">
                    <span className="font-medium">{field.label}</span>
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
                    {field.hint}
                  </span>
                </label>
              ))}
            </div>
          </div>

          {/* 9 feedback signal weights */}
          <div className="space-y-2 border-t pt-3" style={{ borderColor: "var(--border)" }}>
            <h3 className="text-[13px] font-semibold">9 项反馈信号权重</h3>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
              {FEEDBACK_WEIGHT_FIELDS.map((field) => (
                <label key={field.key} className="block text-[12px]">
                  <span className="flex items-center justify-between gap-1">
                    <span className="font-medium">{field.label}</span>
                    <span className="text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                      {field.polarity}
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
              {validation.errors.map((err, i) => (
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
              <span>屏蔽管理（来源 / 话题）</span>
            </h2>
            <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              屏蔽规则立即生效并持久化：被屏蔽来源与话题不进入排序，也不作为训练样本。
            </p>
          </div>
          <button
            type="button"
            disabled={loadingBlocks}
            onClick={() => void refreshBlockRules()}
            className="btn-base btn-secondary btn-sm"
          >
            <RefreshCw size={12} className={loadingBlocks ? "animate-spin" : ""} />
            <span>刷新</span>
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <select
            aria-label="屏蔽类型"
            value={newBlockKind}
            onChange={(e) => setNewBlockKind(e.target.value as BlockRuleKindDto)}
            className="input-desktop w-[108px]"
          >
            <option value="source">来源</option>
            <option value="topic">话题</option>
          </select>
          <input
            type="text"
            aria-label="屏蔽匹配值"
            value={newBlockValue}
            onChange={(e) => setNewBlockValue(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && newBlockValue.trim()) {
                e.preventDefault();
                void handleAddBlock();
              }
            }}
            placeholder={newBlockKind === "source" ? "域名或来源标识…" : "话题关键词…"}
            className="input-desktop min-w-[180px] flex-1"
          />
          <input
            type="text"
            aria-label="屏蔽备注标签"
            value={newBlockLabel}
            onChange={(e) => setNewBlockLabel(e.target.value)}
            placeholder="备注（可选）"
            className="input-desktop w-[150px]"
          />
          <button
            type="button"
            disabled={blockBusy || !newBlockValue.trim()}
            onClick={() => void handleAddBlock()}
            className="btn-base btn-secondary"
          >
            <Plus size={12} />
            <span>添加屏蔽</span>
          </button>
        </div>

        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          {(
            [
              { title: "已屏蔽来源", items: sourceRules },
              { title: "已屏蔽话题", items: topicRules },
            ] as const
          ).map(({ title, items }) => (
            <div
              key={title}
              className="rounded-[5px] border p-2.5"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
            >
              <div className="mb-2 flex items-center justify-between text-[12px] font-semibold">
                <span>{title}</span>
                <span className="tabular-nums text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {items.length} 条
                </span>
              </div>
              {items.length === 0 ? (
                <div className="py-2 text-[12px]" style={{ color: "var(--ink-muted)" }}>
                  暂无{title}
                </div>
              ) : (
                <div className="space-y-1.5">
                  {items.map((rule) => (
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
                          {rule.created_at.slice(0, 16).replace("T", " ")}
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
                        <span>解除屏蔽</span>
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
