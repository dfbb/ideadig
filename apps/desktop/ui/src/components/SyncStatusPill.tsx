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
import { localizeBackendMessage, useI18n, type TranslationKey } from "../i18n";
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

const VIEW_TITLE_KEYS: Record<ViewId, TranslationKey> = {
  feed: "shell.menu.navFeed",
  wiki: "shell.menu.navWiki",
  chat: "shell.menu.navChat",
  studio: "shell.menu.navStudio",
  profile: "shell.menu.navProfile",
  settings: "chrome.sidebar.navSettings",
};

const STAGE_LABEL_KEYS: Record<string, TranslationKey> = {
  rss: "chrome.syncPill.stage.rss",
  active_search: "shell.translationTier.active_search",
  bookmarks: "chrome.syncPill.stage.bookmarks",
  dedupe: "chrome.syncPill.stage.dedupe",
  prefilter: "chrome.syncPill.stage.prefilter",
  understand: "shell.pipeline.stage.understand_score",
  coarse_rank: "shell.pipeline.stage.coarse_rank",
  rerank: "shell.pipeline.stage.llm_rerank",
  select_pool: "chrome.syncPill.stage.select_pool",
  enrich: "shell.pipeline.stage.deep_analysis",
  persona_evolve: "chrome.syncPill.stage.persona_evolve",
  hydrate: "chrome.syncPill.stage.hydrate",
  translate: "chrome.syncPill.stage.translate",
  summarize: "chrome.syncPill.stage.summarize",
  rank: "chrome.syncPill.stage.rank",
  wiki: "chrome.syncPill.stage.wiki",
  completed: "chrome.syncPill.stage.completed",
  cancelled: "chrome.syncPill.stage.cancelled",
  同步完成: "chrome.syncPill.stage.syncCompleted",
  corpus_scan: "chrome.syncPill.stage.corpus_scan",
  bookmark_cluster: "chrome.syncPill.stage.bookmark_cluster",
  doc_map: "chrome.syncPill.stage.doc_map",
  profile_reduce: "chrome.syncPill.stage.profile_reduce",
  wiki_seed: "chrome.syncPill.stage.wiki_seed",
  finalize: "chrome.syncPill.stage.finalize",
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
  const { t, formatDateTime } = useI18n();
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
    { running: syncing, name: t("chrome.syncPill.track.rss"), progress: liveProgress, stage: status?.sync_stage },
    { running: activeSearchRunning, name: t("chrome.syncPill.track.search"), progress: liveActiveSearchProgress, stage: status?.active_search_stage },
    { running: bookmarkSyncRunning, name: t("chrome.syncPill.track.bookmarks"), progress: liveBookmarkProgress, stage: status?.bookmark_sync_stage },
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
    ? formatDateTime(date, { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false })
    : scheduled;
  const viewTitle = t(VIEW_TITLE_KEYS[activeView]);
  const resolveStageLabel = (step: string | null | undefined) => {
    if (!step) return "";
    return STAGE_LABEL_KEYS[step] ? t(STAGE_LABEL_KEYS[step]) : localizeBackendMessage(step, t);
  };
  const trackTooltip = tracks
    .map(({ name, progress, stage }) => {
      const detail = progress?.detail
        ? localizeBackendMessage(progress.detail, t)
        : stage
          ? resolveStageLabel(stage)
          : t("chrome.syncPill.inProgress");
      return `${name} · ${detail}`;
    })
    .join("\n");
  const trackSummary = tracks
    .map(({ name, progress, stage }) => {
      const step = progress?.stage || stage || "";
      const label = tracks.length === 1 ? resolveStageLabel(step) : name;
      const count = progress && progress.total > 0 ? ` ${progress.completed}/${progress.total}` : "";
      return (label || name) + count;
    })
    .join(" · ");
  const interestStageLabel =
    liveInterestProgress?.stage && STAGE_LABEL_KEYS[liveInterestProgress.stage]
      ? ` · ${t(STAGE_LABEL_KEYS[liveInterestProgress.stage])}`
      : "";
  const interestLabel =
    t("chrome.syncPill.generatingInterests") +
    interestStageLabel +
    (liveInterestProgress && liveInterestProgress.total > 1
      ? ` ${liveInterestProgress.completed}/${liveInterestProgress.total}`
      : "") +
    (status && status.interest_gen_queued > 0
      ? t("chrome.syncPill.queuedSuffix", { count: status.interest_gen_queued })
      : "");
  const interestTooltip = liveInterestProgress?.detail
    ? localizeBackendMessage(liveInterestProgress.detail, t)
    : status?.interest_gen_stage
      ? resolveStageLabel(status.interest_gen_stage)
      : t("chrome.syncPill.interestGenDefaultTooltip");
  const personaLabel =
    t("chrome.syncPill.personaEvolving") +
    (status?.active_persona_version != null ? ` · v${status.active_persona_version}` : "");
  const personaTooltip = status
    ? status.active_persona_version != null
      ? t("chrome.syncPill.personaTooltipVersion", {
          version: status.active_persona_version,
          count: status.effective_interactions_since_persona,
        })
      : t("chrome.syncPill.personaTooltipInitial", {
          count: status.effective_interactions_since_persona,
        })
    : "";

  return (
    <header
      data-tauri-drag-region
      className={`chrome flex min-w-0 shrink-0 items-center justify-between gap-2 whitespace-nowrap border-b pr-4 ${
        sidebarCollapsed ? "titlebar-mac-gutter" : "pl-4"
      }`}
      style={{
        height: "var(--titlebar-h)",
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border)",
      }}
    >
      <div className="flex min-w-0 items-center gap-2">
        {sidebarCollapsed && onToggleSidebar && (
          <button
            type="button"
            onClick={onToggleSidebar}
            className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
            aria-label={t("chrome.syncPill.expandSidebar")}
            title={t("chrome.syncPill.expandSidebarTooltip", { shortcut: formatShortcut("Mod+\\") })}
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
              aria-label={t("chrome.syncPill.goBack")}
              title={t("chrome.syncPill.goBackTooltip", { shortcut: formatShortcut("Mod+[") })}
            >
              <ArrowLeft size={13} />
            </button>
            <button
              type="button"
              disabled={!canGoForward}
              onClick={onGoForward}
              className="btn-base btn-ghost btn-sm px-1"
              aria-label={t("chrome.syncPill.goForward")}
              title={t("chrome.syncPill.goForwardTooltip", { shortcut: formatShortcut("Mod+]") })}
            >
              <ArrowRight size={13} />
            </button>
          </div>
        )}
        <h1
          data-tauri-drag-region
          title={viewTitle}
          className="min-w-0 truncate text-[14px] font-semibold tracking-tight"
          style={{ color: "var(--ink)" }}
        >
          {viewTitle}
        </h1>

        {activeView === "feed" && feedDate && onChangeFeedDate && (
          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              onClick={() => onChangeFeedDate(shiftLocalDate(feedDate, -1))}
              className="btn-base btn-ghost btn-sm"
              aria-label={t("chrome.syncPill.prevDay")}
              title={t("chrome.syncPill.prevDay")}
            >
              <ChevronLeft size={14} />
            </button>
            <input
              type="date"
              value={feedDate}
              onChange={(e) => { if (e.target.value) onChangeFeedDate(e.target.value); }}
              aria-label={t("chrome.syncPill.pickDateAria")}
              className="input-desktop text-[12px] tabular-nums"
              style={{ height: "24px", padding: "0 6px" }}
            />
            <button
              type="button"
              onClick={() => onChangeFeedDate(shiftLocalDate(feedDate, 1))}
              className="btn-base btn-ghost btn-sm"
              aria-label={t("chrome.syncPill.nextDay")}
              title={t("chrome.syncPill.nextDay")}
            >
              <ChevronRight size={14} />
            </button>
            <button
              type="button"
              onClick={() => onChangeFeedDate(getTodayLocalDate())}
              className="btn-base btn-secondary btn-sm"
              disabled={feedDate === getTodayLocalDate()}
            >
              {t("chrome.syncPill.today")}
            </button>
          </div>
        )}
        {tracks.length > 0 && (
          <button
            type="button"
            onClick={() => setActivityOpen((prev) => !prev)}
            title={trackTooltip}
            className="btn-base btn-ghost btn-sm min-w-0 shrink tabular-nums"
            style={{ color: "var(--accent)" }}
          >
            <span className="truncate" title={trackTooltip}>
              {trackSummary}
            </span>
          </button>
        )}
      </div>

      <div data-tauri-drag-region className="min-w-[8px] flex-1 self-stretch" />

      {/* Interactive controls sit outside drag hit-test by handling clicks directly */}
      <div className="flex min-w-0 items-center justify-end gap-2 text-[12px]">
        {status?.interest_gen_running && (
          <button
            type="button"
            onClick={onOpenSyncProgress}
            title={interestTooltip}
            className="flex min-w-0 max-w-[220px] shrink items-center gap-1.5 rounded-[5px] border px-2 py-0.5 transition-colors hover:opacity-90"
            style={{
              borderColor: "var(--accent)",
              backgroundColor: "var(--accent-soft)",
              color: "var(--accent)",
            }}
          >
            <Sparkles size={12} className="shrink-0 animate-pulse" />
            <span className="truncate" title={interestTooltip}>
              {interestLabel}
            </span>
          </button>
        )}

        {status && !status.interests_ready && !status.interest_gen_running && (
          <button
            type="button"
            onClick={onOpenInterestSetup}
            title={t("chrome.syncPill.interestsPendingTooltip")}
            className="flex min-w-0 max-w-[160px] shrink items-center gap-1.5 rounded-[5px] border px-2 py-0.5 transition-colors hover:opacity-90"
            style={{
              borderColor: "var(--warning)",
              backgroundColor: "var(--warning-soft)",
              color: "var(--warning)",
            }}
          >
            <AlertTriangle size={12} className="shrink-0" />
            <span className="truncate" title={t("chrome.syncPill.interestsPendingTooltip")}>
              {t("chrome.syncPill.interestsPending")}
            </span>
          </button>
        )}

        {status?.persona_evolve_running && (
          <div
            title={personaTooltip}
            className="flex min-w-0 max-w-[180px] shrink items-center gap-1.5 rounded-[5px] border px-2 py-0.5 tabular-nums"
            style={{
              borderColor: "var(--accent)",
              backgroundColor: "var(--accent-soft)",
              color: "var(--accent)",
            }}
          >
            <Sparkles size={12} className="shrink-0 animate-pulse" />
            <span className="truncate" title={personaTooltip}>
              {personaLabel}
            </span>
          </div>
        )}

        {!running && nextRun && (
        <div
          title={scheduled ?? undefined}
          className="next-run flex shrink-0 items-center gap-1 text-[12px] tabular-nums"
          style={{ color: "var(--ink-muted)" }}
        >
          <Clock size={12} />
          <span>{t("chrome.syncPill.nextRun", { time: nextRun })}</span>
        </div>
        )}

        <button
          ref={activityBtnRef}
          type="button"
          onClick={() => setActivityOpen((prev) => !prev)}
          aria-expanded={activityOpen}
          title={t("chrome.syncPill.activityTooltip")}
          className="btn-base btn-ghost btn-sm relative shrink-0 px-2"
          aria-label={t("chrome.syncPill.activityAria")}
        >
          <Activity size={13} style={{ color: running ? "var(--accent)" : "var(--ink-secondary)" }} />
          <span
            className="text-[12px]"
            style={{ color: running ? "var(--accent)" : "var(--ink-secondary)" }}
          >
            {running ? t("chrome.syncPill.statusRunning") : t("chrome.syncPill.statusActivity")}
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
              ? t("chrome.syncPill.syncDisabledTooltip")
              : t("chrome.syncPill.syncTooltip")
          }
          className="btn-base btn-secondary btn-sm shrink-0"
        >
          <RefreshCw
            size={12}
            className={syncing || activeSearchRunning || bookmarkSyncRunning ? "animate-spin" : ""}
          />
          <span>{allTracksRunning ? t("chrome.syncPill.syncingAll") : t("shell.tray.syncNow")}</span>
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
