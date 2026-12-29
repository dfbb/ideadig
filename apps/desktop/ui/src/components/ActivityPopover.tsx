import { useEffect, useRef, type RefObject } from "react";
import {
  Activity,
  Bookmark,
  Compass,
  ExternalLink,
  Languages,
  Play,
  Rss,
  Sparkles,
  X,
} from "lucide-react";
import { localizeBackendMessage, resolveStageLabel, useI18n } from "../i18n";
import type {
  AppStatus,
  ContentTranslationStatus,
  InterestGenerationEvent,
  SyncLogEntry,
  SyncProgressEvent,
} from "../lib/types";

interface ActivityPopoverProps {
  open: boolean;
  onClose: () => void;
  triggerRef?: RefObject<HTMLButtonElement | null>;
  status: AppStatus | null;
  syncing: boolean;
  activeSearchRunning: boolean;
  bookmarkSyncRunning: boolean;
  liveProgress: SyncProgressEvent | null;
  liveActiveSearchProgress: SyncProgressEvent | null;
  liveBookmarkProgress: SyncProgressEvent | null;
  liveInterestProgress: InterestGenerationEvent | null;
  liveTranslation: ContentTranslationStatus | null;
  syncLogs: SyncLogEntry[];
  onTriggerRssSync: () => void;
  onTriggerActiveSearch: () => void;
  onTriggerBookmarkSync: () => void;
  onOpenFullProgress: () => void;
}

export function ActivityPopover({
  open,
  onClose,
  triggerRef,
  status,
  syncing,
  activeSearchRunning,
  bookmarkSyncRunning,
  liveProgress,
  liveActiveSearchProgress,
  liveBookmarkProgress,
  liveInterestProgress,
  liveTranslation,
  syncLogs,
  onTriggerRssSync,
  onTriggerActiveSearch,
  onTriggerBookmarkSync,
  onOpenFullProgress,
}: ActivityPopoverProps) {
  const { t } = useI18n();
  const panelRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onMouseDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (panelRef.current?.contains(target)) return;
      if (triggerRef?.current?.contains(target)) return;
      onClose();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("mousedown", onMouseDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("mousedown", onMouseDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open, onClose, triggerRef]);

  if (!open) return null;

  const translationQueued = liveTranslation
    ? liveTranslation.remaining.active_search +
      liveTranslation.remaining.rss_pool +
      liveTranslation.remaining.bookmarks +
      liveTranslation.remaining.rss_rest
    : 0;
  const translationActive = Boolean(
    liveTranslation && (liveTranslation.phase === "running" || translationQueued > 0)
  );
  const formatStage = (raw: string) => {
    const label = resolveStageLabel(raw, t);
    return label !== raw ? label : localizeBackendMessage(raw, t);
  };
  const tracks = [
    {
      id: "interest",
      label: t("chrome.activity.track.interest"),
      icon: Sparkles,
      running: Boolean(status?.interest_gen_running),
      detail: liveInterestProgress?.detail
        ? localizeBackendMessage(liveInterestProgress.detail, t)
        : status?.interest_gen_stage
          ? formatStage(status.interest_gen_stage)
          : status?.interests_ready
            ? t("chrome.activity.interestReady")
            : t("chrome.activity.interestPending"),
      completed: liveInterestProgress?.completed ?? 0,
      total: liveInterestProgress?.total ?? 0,
      onRun: undefined as (() => void) | undefined,
    },
    {
      id: "rss",
      label: t("chrome.activity.track.rss"),
      icon: Rss,
      running: syncing,
      detail: liveProgress?.detail
        ? localizeBackendMessage(liveProgress.detail, t)
        : status?.sync_stage
          ? formatStage(status.sync_stage)
          : t("chrome.activity.idle"),
      completed: liveProgress?.completed ?? 0,
      total: liveProgress?.total ?? 0,
      onRun: !syncing && status?.interests_ready ? onTriggerRssSync : undefined,
    },
    {
      id: "search",
      label: t("chrome.activity.track.search"),
      icon: Compass,
      running: activeSearchRunning,
      detail: liveActiveSearchProgress?.detail
        ? localizeBackendMessage(liveActiveSearchProgress.detail, t)
        : status?.active_search_stage
          ? formatStage(status.active_search_stage)
          : t("chrome.activity.idle"),
      completed: liveActiveSearchProgress?.completed ?? 0,
      total: liveActiveSearchProgress?.total ?? 0,
      onRun: !activeSearchRunning && status?.interests_ready ? onTriggerActiveSearch : undefined,
    },
    {
      id: "bookmarks",
      label: t("chrome.activity.track.bookmarks"),
      icon: Bookmark,
      running: bookmarkSyncRunning,
      detail: liveBookmarkProgress?.detail
        ? localizeBackendMessage(liveBookmarkProgress.detail, t)
        : status?.bookmark_sync_stage
          ? formatStage(status.bookmark_sync_stage)
          : t("chrome.activity.idle"),
      completed: liveBookmarkProgress?.completed ?? 0,
      total: liveBookmarkProgress?.total ?? 0,
      onRun: !bookmarkSyncRunning ? onTriggerBookmarkSync : undefined,
    },
    {
      id: "translation",
      label: t("chrome.activity.track.translation"),
      icon: Languages,
      running: translationActive,
      detail: liveTranslation
        ? liveTranslation.phase === "running"
          ? liveTranslation.current_title
            ? t("chrome.activity.translatingWithTitle", {
                completed: liveTranslation.completed,
                total: liveTranslation.total,
                title: liveTranslation.current_title,
              })
            : t("chrome.activity.translating", {
                completed: liveTranslation.completed,
                total: liveTranslation.total,
              })
          : liveTranslation.phase === "backoff"
            ? t("chrome.activity.backoff", { count: translationQueued })
            : translationQueued > 0
              ? t("chrome.activity.queued", { count: translationQueued })
              : t("chrome.activity.idle")
        : t("chrome.activity.idle"),
      completed: liveTranslation?.completed ?? 0,
      total: liveTranslation?.total ?? 0,
      onRun: undefined,
    },
  ];

  const recentLogs = syncLogs.slice(-5).reverse();

  return (
    <div
      ref={panelRef}
      role="region"
      aria-label={t("chrome.activity.regionAria")}
      className="fixed right-4 top-[46px] z-50 w-[410px] max-w-[calc(100vw-2rem)] overflow-hidden rounded-[8px] border shadow-xl"
      style={{
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border-strong)",
      }}
    >
      <div
        className="flex items-center justify-between gap-2 border-b px-3.5 py-2"
        style={{ borderColor: "var(--border)" }}
      >
        <div className="flex min-w-0 items-center gap-1.5 text-[12.5px] font-semibold">
          <Activity size={13} className="shrink-0" style={{ color: "var(--accent)" }} />
          <span className="truncate" title={t("chrome.activity.title")}>
            {t("chrome.activity.title")}
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            onClick={() => {
              onClose();
              onOpenFullProgress();
            }}
            className="btn-base btn-ghost btn-sm text-[11.5px]"
          >
            <span>{t("chrome.activity.fullProgress")}</span>
            <ExternalLink size={11} />
          </button>
          <button
            type="button"
            onClick={onClose}
            className="btn-base btn-ghost btn-sm"
            aria-label={t("chrome.activity.closeAria")}
          >
            <X size={13} />
          </button>
        </div>
      </div>

      <div className="divide-y px-3 py-1" style={{ borderColor: "var(--border)" }}>
        {tracks.map((track) => {
          const Icon = track.icon;
          const pct =
            track.total > 0
              ? Math.min(100, Math.round((track.completed / track.total) * 100))
              : null;
          return (
            <div key={track.id} className="py-2">
              <div className="flex items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-1.5 text-[12px] font-medium">
                  <Icon
                    size={13}
                    style={{
                      color: track.running ? "var(--accent)" : "var(--ink-muted)",
                      flexShrink: 0,
                    }}
                  />
                  <span className="truncate" title={track.label}>
                    {track.label}
                  </span>
                  {track.running && (
                    <span
                      className="shrink-0 rounded px-1.5 py-0.5 text-[10px] font-medium tabular-nums"
                      style={{
                        backgroundColor: "var(--accent-soft)",
                        color: "var(--accent)",
                      }}
                    >
                      {pct !== null ? `${pct}%` : t("chrome.activity.running")}
                    </span>
                  )}
                </div>
                {track.onRun && (
                  <button
                    type="button"
                    onClick={track.onRun}
                    className="btn-base btn-ghost btn-sm shrink-0 text-[11px]"
                    title={t("chrome.activity.startTrackTooltip", { label: track.label })}
                  >
                    <Play size={10} />
                    <span>{t("chrome.activity.run")}</span>
                  </button>
                )}
              </div>
              <div
                className="mt-0.5 truncate pl-[19px] text-[11.5px]"
                style={{ color: "var(--ink-muted)" }}
                title={track.detail}
              >
                {track.detail}
              </div>
              {track.running && pct !== null && (
                <div
                  className="ml-[19px] mt-1.5 h-1 overflow-hidden rounded-full"
                  style={{ backgroundColor: "var(--bg-subtle)" }}
                >
                  <div
                    className="h-full transition-all"
                    style={{
                      width: `${pct}%`,
                      backgroundColor: "var(--accent)",
                    }}
                  />
                </div>
              )}
            </div>
          );
        })}
      </div>

      {recentLogs.length > 0 && (
        <div
          className="border-t px-3.5 py-2"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
          }}
        >
          <div
            className="mb-1 text-[10.5px] font-semibold uppercase tracking-wide"
            style={{ color: "var(--ink-muted)" }}
          >
            {t("chrome.activity.recentLogs")}
          </div>
          <ul className="m-0 list-none space-y-1 p-0 text-[11px] tabular-nums">
            {recentLogs.map((log) => {
              const detail = localizeBackendMessage(log.detail, t);
              return (
                <li
                  key={log.id}
                  className="flex items-start gap-1.5 leading-snug"
                  style={{
                    color:
                      log.level === "error"
                        ? "var(--danger)"
                        : log.level === "warn"
                          ? "var(--warning)"
                          : "var(--ink-secondary)",
                  }}
                  title={`${log.timestamp} ${detail}`}
                >
                  <span className="shrink-0 opacity-70">{log.timestamp}</span>
                  <span className="line-clamp-2 break-words">{detail}</span>
                </li>
              );
            })}
          </ul>
        </div>
      )}
    </div>
  );
}
