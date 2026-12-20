import { AlertTriangle, Clock, RefreshCw, ShieldCheck, Sparkles } from "lucide-react";
import type {
  AppStatus,
  InterestGenerationEvent,
  SyncProgressEvent,
  ViewId,
} from "../lib/types";

interface SyncStatusPillProps {
  activeView: ViewId;
  status: AppStatus | null;
  liveProgress: SyncProgressEvent | null;
  liveInterestProgress?: InterestGenerationEvent | null;
  syncing: boolean;
  onTriggerSync: () => void;
  onOpenSyncProgress?: () => void;
  onOpenInterestSetup?: () => void;
}

const VIEW_TITLES: Record<ViewId, string> = {
  feed: "今日阅读流",
  wiki: "个人知识库",
  chat: "知识对话",
  studio: "创作台",
  profile: "认知与兴趣",
  settings: "采集与设置",
};

const STAGE_LABELS: Record<string, string> = {
  rss: "RSS 拉取",
  active_search: "主动搜索",
  bookmarks: "平台收藏",
  dedupe: "去重聚类",
  jev: "智能筛选",
  hydrate: "全文抓取",
  summarize: "LLM 摘要",
  rank: "排序入库",
  wiki: "写入知识库",
  completed: "采集完成",
  同步完成: "同步完成",
  corpus_scan: "扫描文档",
  bookmark_cluster: "收藏聚类",
  doc_map: "P01 提取",
  profile_reduce: "P02 归约",
  wiki_seed: "Wiki 演化",
  finalize: "生成完成",
};

export function SyncStatusPill({
  activeView,
  status,
  liveProgress,
  liveInterestProgress = null,
  syncing,
  onTriggerSync,
  onOpenSyncProgress,
  onOpenInterestSetup,
}: SyncStatusPillProps) {
  const jevDegraded = liveProgress?.jev_degraded ?? status?.jev_degraded ?? false;
  const pct =
    liveProgress && liveProgress.total > 0
      ? Math.min(100, Math.round((liveProgress.completed / liveProgress.total) * 100))
      : status?.sync_progress_pct ?? null;
  const stageLabel = liveProgress
    ? STAGE_LABELS[liveProgress.stage] ?? liveProgress.stage
    : status?.sync_stage
      ? STAGE_LABELS[status.sync_stage] ?? status.sync_stage
      : "正在同步";

  return (
    <header
      data-tauri-drag-region
      className="chrome flex shrink-0 items-center justify-between border-b px-4"
      style={{
        height: "var(--titlebar-h)",
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border)",
      }}
    >
      <div data-tauri-drag-region className="flex items-center gap-3 min-w-0">
        <h1
          data-tauri-drag-region
          className="truncate font-semibold tracking-tight"
          style={{ fontSize: "14px", color: "var(--ink)" }}
        >
          {VIEW_TITLES[activeView]}
        </h1>
        {syncing && (
          <button
            type="button"
            onClick={onOpenSyncProgress}
            title={liveProgress?.detail || "点击查看实时采集进度与日志"}
            className="flex min-w-0 items-center gap-2 rounded-[5px] border px-2 py-0.5 text-[12px] transition-colors hover:opacity-90"
            style={{
              borderColor: "var(--border)",
              backgroundColor: "var(--bg-canvas)",
              color: "var(--ink-secondary)",
            }}
          >
            <span className="shrink-0 font-medium" style={{ color: "var(--accent)" }}>
              {stageLabel}
            </span>
            {liveProgress && liveProgress.total > 0 && (
              <span className="shrink-0 tabular-nums font-mono text-[11px]">
                {liveProgress.completed}/{liveProgress.total}
                {pct !== null ? ` (${pct}%)` : ""}
              </span>
            )}
            {liveProgress?.detail && (
              <span className="hidden md:inline truncate max-w-[220px] text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                {liveProgress.detail}
              </span>
            )}
          </button>
        )}
      </div>

      {/* Interactive controls sit outside drag hit-test by handling clicks directly */}
      <div className="flex items-center gap-2 text-[12px]">
        {status?.interest_gen_running && (
          <button
            type="button"
            onClick={onOpenSyncProgress}
            title={
              liveInterestProgress?.detail ??
              status.interest_gen_stage ??
              "点击查看关注点生成实时进度与日志"
            }
            className="flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 transition-colors hover:opacity-90"
            style={{
              borderColor: "var(--accent)",
              backgroundColor: "var(--accent-soft)",
              color: "var(--accent)",
            }}
          >
            <Sparkles size={12} className="animate-pulse" />
            <span>
              生成关注点中
              {liveInterestProgress?.stage && STAGE_LABELS[liveInterestProgress.stage]
                ? ` · ${STAGE_LABELS[liveInterestProgress.stage]}`
                : ""}
              {liveInterestProgress && liveInterestProgress.total > 1
                ? ` ${liveInterestProgress.completed}/${liveInterestProgress.total}`
                : ""}
              {status.interest_gen_queued > 0 ? `（排队 +${status.interest_gen_queued}）` : ""}
            </span>
          </button>
        )}

        {status && !status.interests_ready && !status.interest_gen_running && (
          <button
            type="button"
            onClick={onOpenInterestSetup}
            title="尚未生成关注点：添加本地个人文档或抓取社媒收藏后自动生成"
            className="flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 transition-colors hover:opacity-90"
            style={{
              borderColor: "var(--warning)",
              backgroundColor: "var(--warning-soft)",
              color: "var(--warning)",
            }}
          >
            <AlertTriangle size={12} />
            <span>待生成关注点</span>
          </button>
        )}

        <div
          className="flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 tabular-nums"
          style={{
            borderColor: jevDegraded ? "var(--warning)" : "var(--border)",
            backgroundColor: jevDegraded ? "var(--warning-soft)" : "var(--bg-canvas)",
            color: jevDegraded ? "var(--warning)" : "var(--ink-secondary)",
          }}
          title={
            jevDegraded
              ? "筛选端点不可用或限流，已自动降级至主 LLM 批量初筛"
              : status?.jev_mode === "local_cpu"
                ? `BM25 本地混合排序模式（默认）：BM25F + ${status.jev_model} + Rocchio（零 API 消耗）`
                : `JEV 模型：${status?.jev_model ?? "cloudflare/clef-flash"}`
          }
        >
          {jevDegraded ? <AlertTriangle size={12} /> : <ShieldCheck size={12} />}
          <span>
            {jevDegraded
              ? "筛选已降级"
              : status?.jev_mode === "local_cpu"
                ? "BM25 · blink-64M"
                : status?.jev_model ?? "cloudflare/clef-flash"}
          </span>
        </div>

        <div
          className="hidden sm:flex items-center gap-1 text-[12px] tabular-nums"
          style={{ color: "var(--ink-muted)" }}
        >
          <Clock size={12} />
          <span>下次 {status?.next_scheduled_sync ?? "07:00"}</span>
        </div>

        <button
          type="button"
          onClick={onTriggerSync}
          disabled={syncing}
          title={
            status && !status.interests_ready
              ? "请先生成关注点后再开始抓取"
              : "立即触发每日内容抓取与推荐"
          }
          className="btn-base btn-secondary btn-sm"
        >
          <RefreshCw size={12} className={syncing ? "animate-spin" : ""} />
          <span>{syncing ? "同步中" : "立即同步"}</span>
        </button>
      </div>
    </header>
  );
}
