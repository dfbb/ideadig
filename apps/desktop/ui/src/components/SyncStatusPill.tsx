import { useRef, useState } from "react";
import {
  Activity,
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  ChevronLeft,
  ChevronRight,
  Clock,
  PanelLeftOpen,
  RefreshCw,
  Sparkles,
} from "lucide-react";
import { formatShortcut } from "../lib/desktopShell";
import { getTodayLocalDate, shiftLocalDate } from "../lib/ipc";
import type {
  AppStatus,
  ContentTranslationStatus,
  InterestGenerationEvent,
  SyncLogEntry,
  SyncProgressEvent,
  ViewId,
} from "../lib/types";
import { ActivityPopover } from "./ActivityPopover";

interface SyncStatusPillProps {
  activeView: ViewId;
  feedDate?: string;
  onChangeFeedDate?: (nextDate: string) => void;
  canGoBack?: boolean;
  canGoForward?: boolean;
  onGoBack?: () => void;
  onGoForward?: () => void;
  status: AppStatus | null;
  liveProgress: SyncProgressEvent | null;
  liveActiveSearchProgress?: SyncProgressEvent | null;
  liveBookmarkProgress?: SyncProgressEvent | null;
  liveInterestProgress?: InterestGenerationEvent | null;
  liveTranslation?: ContentTranslationStatus | null;
  syncLogs?: SyncLogEntry[];
  syncing: boolean;
  activeSearchRunning?: boolean;
  bookmarkSyncRunning?: boolean;
  onTriggerSync: () => void;
  onTriggerRssSync?: () => void;
  onTriggerActiveSearch?: () => void;
  onTriggerBookmarkSync?: () => void;
  onOpenSyncProgress?: () => void;
  onOpenInterestSetup?: () => void;
  sidebarCollapsed?: boolean;
  onToggleSidebar?: () => void;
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
  prefilter: "向量初筛",
  understand: "理解与评分",
  coarse_rank: "粗排",
  rerank: "精排",
  select_pool: "筛选入池",
  enrich: "深度分析",
  persona_evolve: "画像演化",
  hydrate: "全文抓取",
  translate: "内容翻译",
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
  canGoBack = false,
  canGoForward = false,
  onGoBack,
  onGoForward,
  status,
  liveProgress,
  liveActiveSearchProgress = null,
  liveBookmarkProgress = null,
  liveInterestProgress = null,
  liveTranslation = null,
  syncLogs = [],
  syncing,
  activeSearchRunning = false,
  bookmarkSyncRunning = false,
  onTriggerSync,
  onTriggerRssSync,
  onTriggerActiveSearch,
  onTriggerBookmarkSync,
  onOpenSyncProgress,
  onOpenInterestSetup,
  sidebarCollapsed = false,
  onToggleSidebar,
}: SyncStatusPillProps) {
  const [activityOpen, setActivityOpen] = useState(false);
  const activityBtnRef = useRef<HTMLButtonElement>(null);
  const allTracksRunning = syncing && activeSearchRunning && bookmarkSyncRunning;
  const translationActive = Boolean(
    liveTranslation &&
      (liveTranslation.phase === "running" ||
        liveTranslation.remaining.active_search +
          liveTranslation.remaining.rss_pool +
          liveTranslation.remaining.bookmarks +
          liveTranslation.remaining.rss_rest >
          0)
  );
  const tracks = [
    { running: syncing, name: "RSS", progress: liveProgress, stage: status?.sync_stage },
    { running: activeSearchRunning, name: "搜索", progress: liveActiveSearchProgress, stage: status?.active_search_stage },
    { running: bookmarkSyncRunning, name: "收藏", progress: liveBookmarkProgress, stage: status?.bookmark_sync_stage },
  ].filter((track) => track.running);
  const running =
    tracks.length > 0 ||
    translationActive ||
    status?.interest_gen_running ||
    status?.persona_evolve_running;
  const scheduled = status?.next_scheduled_sync;
  const date = scheduled && /^\d{4}-\d{2}-\d{2} \d{2}:\d{2} UTC$/.test(scheduled)
    ? new Date(scheduled.replace(" ", "T").replace(" UTC", ":00Z")) : null;
  const nextRun = date
    ? date.toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false })
    : scheduled;

  return (
    <header
      data-tauri-drag-region
      className={`chrome flex shrink-0 items-center justify-between whitespace-nowrap border-b pr-4 ${
        sidebarCollapsed ? "titlebar-mac-gutter" : "pl-4"
      }`}
      style={{
        height: "var(--titlebar-h)",
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border)",
      }}
    >
      <div className="flex items-center gap-2 min-w-0">
        {sidebarCollapsed && onToggleSidebar && (
          <button
            type="button"
            onClick={onToggleSidebar}
            className="btn-base btn-ghost btn-sm px-1.5"
            aria-label="展开侧边栏"
            title={`展开侧边栏 (${formatShortcut("Mod+\\")})`}
          >
            <PanelLeftOpen size={14} />
          </button>
        )}
        {(canGoBack || canGoForward) && onGoBack && onGoForward && (
          <div className="flex shrink-0 items-center gap-0.5">
            <button
              type="button"
              disabled={!canGoBack}
              onClick={onGoBack}
              className="btn-base btn-ghost btn-sm px-1"
              aria-label="返回上一个视图"
              title={`返回上一个视图 (${formatShortcut("Mod+[")})`}
            >
              <ArrowLeft size={13} />
            </button>
            <button
              type="button"
              disabled={!canGoForward}
              onClick={onGoForward}
              className="btn-base btn-ghost btn-sm px-1"
              aria-label="前进到下一个视图"
              title={`前进到下一个视图 (${formatShortcut("Mod+]")})`}
            >
              <ArrowRight size={13} />
            </button>
          </div>
        )}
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
            onClick={() => setActivityOpen((prev) => !prev)}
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

        {status?.persona_evolve_running && (
          <div
            title={
              `正在演化兴趣画像与个性化评分规则` +
              (status.active_persona_version != null ? `（当前 v${status.active_persona_version}` : "（首版生成中") +
              ` · 新增有效交互 ${status.effective_interactions_since_persona} 篇）`
            }
            className="flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 tabular-nums"
            style={{
              borderColor: "var(--accent)",
              backgroundColor: "var(--accent-soft)",
              color: "var(--accent)",
            }}
          >
            <Sparkles size={12} className="animate-pulse" />
            <span>
              演化兴趣画像中
              {status.active_persona_version != null ? ` · v${status.active_persona_version}` : ""}
            </span>
          </div>
        )}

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
          ref={activityBtnRef}
          type="button"
          onClick={() => setActivityOpen((prev) => !prev)}
          aria-expanded={activityOpen}
          title="查看后台采集、翻译进度与最近动态"
          className="btn-base btn-ghost btn-sm relative px-2"
          aria-label="后台任务与进度"
        >
          <Activity size={13} style={{ color: running ? "var(--accent)" : "var(--ink-secondary)" }} />
          <span
            className="text-[12px]"
            style={{ color: running ? "var(--accent)" : "var(--ink-secondary)" }}
          >
            {running ? "运行中" : "动态"}
          </span>
          {running && (
            <span
              className="h-1.5 w-1.5 rounded-full"
              style={{ backgroundColor: "var(--accent)" }}
            />
          )}
        </button>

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

      <ActivityPopover
        open={activityOpen}
        onClose={() => setActivityOpen(false)}
        triggerRef={activityBtnRef}
        status={status}
        syncing={syncing}
        activeSearchRunning={activeSearchRunning}
        bookmarkSyncRunning={bookmarkSyncRunning}
        liveProgress={liveProgress}
        liveActiveSearchProgress={liveActiveSearchProgress}
        liveBookmarkProgress={liveBookmarkProgress}
        liveInterestProgress={liveInterestProgress}
        liveTranslation={liveTranslation}
        syncLogs={syncLogs}
        onTriggerRssSync={() => onTriggerRssSync?.()}
        onTriggerActiveSearch={() => onTriggerActiveSearch?.()}
        onTriggerBookmarkSync={() => onTriggerBookmarkSync?.()}
        onOpenFullProgress={() => onOpenSyncProgress?.()}
      />
    </header>
  );
}
