import {
  AlertTriangle,
  ChevronLeft,
  ChevronRight,
  Clock,
  RefreshCw,
  ShieldCheck,
  Sparkles,
} from "lucide-react";
import { getTodayLocalDate, shiftLocalDate } from "../lib/ipc";
import type {
  AppStatus,
  InterestGenerationEvent,
  SyncProgressEvent,
  ViewId,
} from "../lib/types";

interface SyncStatusPillProps {
  activeView: ViewId;
  feedDate?: string;
  onChangeFeedDate?: (nextDate: string) => void;
  status: AppStatus | null;
  liveProgress: SyncProgressEvent | null;
  liveActiveSearchProgress?: SyncProgressEvent | null;
  liveBookmarkProgress?: SyncProgressEvent | null;
  liveInterestProgress?: InterestGenerationEvent | null;
  syncing: boolean;
  activeSearchRunning?: boolean;
  bookmarkSyncRunning?: boolean;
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
  translate: "英文翻译",
  summarize: "LLM 摘要",
  rank: "排序入库",
  wiki: "写入知识库",
  completed: "采集完成",
  cancelled: "已中断",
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
  feedDate,
  onChangeFeedDate,
  status,
  liveProgress,
  liveActiveSearchProgress = null,
  liveBookmarkProgress = null,
  liveInterestProgress = null,
  syncing,
  activeSearchRunning = false,
  bookmarkSyncRunning = false,
  onTriggerSync,
  onOpenSyncProgress,
  onOpenInterestSetup,
}: SyncStatusPillProps) {
  const jevDegraded = !!(status?.jev_degraded || (syncing && liveProgress?.jev_degraded) ||
    (activeSearchRunning && liveActiveSearchProgress?.jev_degraded));
  const allTracksRunning = syncing && activeSearchRunning && bookmarkSyncRunning;
  const tracks = [
    { running: syncing, name: "RSS", progress: liveProgress, stage: status?.sync_stage },
    { running: activeSearchRunning, name: "搜索", progress: liveActiveSearchProgress, stage: status?.active_search_stage },
    { running: bookmarkSyncRunning, name: "收藏", progress: liveBookmarkProgress, stage: status?.bookmark_sync_stage },
  ].filter((track) => track.running);
  const running = tracks.length > 0 || status?.interest_gen_running;
  const scheduled = status?.next_scheduled_sync;
  const date = scheduled && /^\d{4}-\d{2}-\d{2} \d{2}:\d{2} UTC$/.test(scheduled)
    ? new Date(scheduled.replace(" ", "T").replace(" UTC", ":00Z")) : null;
  const nextRun = date
    ? date.toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false })
    : scheduled;

  return (
    <header
      data-tauri-drag-region
      className="chrome flex shrink-0 items-center justify-between whitespace-nowrap border-b px-4"
      style={{
        height: "var(--titlebar-h)",
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border)",
      }}
    >
      <div className="flex items-center gap-2.5 min-w-0">
        <h1
          data-tauri-drag-region
          className="shrink-0 truncate text-[14px] font-semibold tracking-tight"
          style={{ color: "var(--ink)" }}
        >
          {VIEW_TITLES[activeView]}
        </h1>

        {activeView === "feed" && feedDate && onChangeFeedDate && (
          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              onClick={() => onChangeFeedDate(shiftLocalDate(feedDate, -1))}
              className="btn-base btn-ghost btn-sm"
              aria-label="上一天"
              title="上一天"
            >
              <ChevronLeft size={14} />
            </button>
            <input
              type="date"
              value={feedDate}
              onChange={(e) => { if (e.target.value) onChangeFeedDate(e.target.value); }}
              aria-label="选择阅读日期"
              className="input-desktop text-[12px] tabular-nums"
              style={{ height: "24px", padding: "0 6px" }}
            />
            <button
              type="button"
              onClick={() => onChangeFeedDate(shiftLocalDate(feedDate, 1))}
              className="btn-base btn-ghost btn-sm"
              aria-label="下一天"
              title="下一天"
            >
              <ChevronRight size={14} />
            </button>
            <button
              type="button"
              onClick={() => onChangeFeedDate(getTodayLocalDate())}
              className="btn-base btn-secondary btn-sm"
              disabled={feedDate === getTodayLocalDate()}
            >
              今天
            </button>
          </div>
        )}
        {tracks.length > 0 && (
          <button
            type="button"
            onClick={onOpenSyncProgress}
            title={tracks.map(({ name, progress, stage }) =>
              name + " · " + (progress?.detail || stage || "进行中")).join("\n")}
            className="btn-base btn-ghost btn-sm min-w-0 tabular-nums"
            style={{ color: "var(--accent)" }}
          >
            <span className="truncate">
              {tracks.map(({ name, progress, stage }) => {
                const step = progress?.stage || stage || "";
                const label = tracks.length === 1 ? STAGE_LABELS[step] || step : name;
                const count = progress && progress.total > 0 ? ` ${progress.completed}/${progress.total}` : "";
                return (label || name) + count;
              }).join(" · ")}
            </span>
          </button>
        )}
      </div>

      <div data-tauri-drag-region className="min-w-[12px] flex-1 self-stretch" />

      {/* Interactive controls sit outside drag hit-test by handling clicks directly */}
      <div className="flex shrink-0 items-center gap-2 text-[12px]">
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
          className={`model-status max-w-[185px] items-center gap-1.5 rounded-[5px] border px-2 py-0.5 tabular-nums ${running && !jevDegraded ? "hidden" : "flex"}`}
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
          <span className="truncate">
            {jevDegraded
              ? "筛选已降级"
              : status?.jev_mode === "local_cpu"
                ? "BM25 · blink-64M"
                : status?.jev_model ?? "载入中…"}
          </span>
        </div>

        {!running && nextRun && (
        <div
          title={scheduled ?? undefined}
          className="next-run flex items-center gap-1 text-[12px] tabular-nums"
          style={{ color: "var(--ink-muted)" }}
        >
          <Clock size={12} />
          <span>下次 {nextRun}</span>
        </div>
        )}

        <button
          type="button"
          onClick={onTriggerSync}
          disabled={allTracksRunning}
          title={
            status && !status.interests_ready
              ? "请先生成关注点后再开始抓取"
              : "并行启动 RSS、6 平台主动搜索与社媒收藏独立抓取线程"
          }
          className="btn-base btn-secondary btn-sm"
        >
          <RefreshCw
            size={12}
            className={syncing || activeSearchRunning || bookmarkSyncRunning ? "animate-spin" : ""}
          />
          <span>{allTracksRunning ? "全部同步中" : "立即同步"}</span>
        </button>
      </div>
    </header>
  );
}
