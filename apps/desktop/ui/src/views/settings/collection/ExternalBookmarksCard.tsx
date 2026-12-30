import type { MouseEvent } from "react";
import { Bookmark, Trash2 } from "lucide-react";
import { localizeBackendMessage, useI18n } from "../../../i18n";
import type { AppStatus, SyncProgressEvent } from "../../../lib/types";
import { BACKEND_SYNC_DONE_STAGE, type PendingResetAction } from "./shared";

export interface ExternalBookmarksCardProps {
  status: AppStatus | null;
  syncingBookmarks: boolean;
  anyCollectionRunning: boolean;
  switchingDir: boolean;
  liveBookmarkProgress: SyncProgressEvent | null;
  logStageLabels: Record<string, string>;
  onSyncBookmarksClick: (e: MouseEvent<HTMLButtonElement>) => void;
  onSyncBookmarksContextMenu: (e: MouseEvent<HTMLButtonElement>) => void;
  onRequestReset: (action: PendingResetAction) => void;
}

export function ExternalBookmarksCard({
  status,
  syncingBookmarks,
  anyCollectionRunning,
  switchingDir,
  liveBookmarkProgress,
  logStageLabels,
  onSyncBookmarksClick,
  onSyncBookmarksContextMenu,
  onRequestReset,
}: ExternalBookmarksCardProps) {
  const { t } = useI18n();
  return (
          <section
            className="space-y-3 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.bookmarksProgress.title")}</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.bookmarksProgress.subtitle")}
                </p>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={syncingBookmarks || anyCollectionRunning || switchingDir}
                  onClick={() => onRequestReset("bookmarks")}
                  title={t("settingsSub.collection.bookmarksProgress.resetTooltip")}
                  className="btn-base btn-secondary btn-sm"
                >
                  <Trash2 size={12} />
                  <span>{t("settingsSub.collection.bookmarksProgress.reset")}</span>
                </button>
                <button
                  type="button"
                  disabled={syncingBookmarks}
                  onClick={onSyncBookmarksClick}
                  onContextMenu={onSyncBookmarksContextMenu}
                  className="btn-base btn-primary btn-sm"
                >
                  <Bookmark size={12} className={syncingBookmarks ? "animate-pulse" : ""} />
                  <span>
                    {syncingBookmarks
                      ? t("settingsSub.collection.bookmarksProgress.running")
                      : t("settingsSub.collection.bookmarks.sync")}
                  </span>
                </button>
              </div>
            </div>
            {(() => {
              const isFailed = liveBookmarkProgress?.stage === "failed";
              const isDone =
                !syncingBookmarks && liveBookmarkProgress?.stage === BACKEND_SYNC_DONE_STAGE;
              const pct = isFailed
                ? 0
                : liveBookmarkProgress && liveBookmarkProgress.total > 0
                  ? Math.min(
                      100,
                      Math.round((liveBookmarkProgress.completed / liveBookmarkProgress.total) * 100)
                    )
                  : syncingBookmarks
                    ? status?.bookmark_sync_progress_pct ?? 0
                    : isDone
                      ? 100
                      : 0;
              const stageName = liveBookmarkProgress?.stage
                ? logStageLabels[liveBookmarkProgress.stage] ?? liveBookmarkProgress.stage
                : syncingBookmarks
                  ? t("settingsSub.collection.bookmarksProgress.starting")
                  : t("settingsSub.collection.status.waiting");
              return (
                <div className="space-y-3">
                  <div className="flex items-center justify-between text-[12px]">
                    <div className="flex min-w-0 items-center gap-2">
                      <span
                        className="inline-block h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: isFailed
                            ? "var(--danger)"
                            : syncingBookmarks
                              ? "var(--accent)"
                              : isDone
                                ? "var(--success)"
                                : "var(--ink-muted)",
                        }}
                      />
                      <span className="shrink-0 font-medium">{stageName}</span>
                      {liveBookmarkProgress?.detail && (
                        <span className="truncate" style={{ color: "var(--ink-secondary)" }}>
                          — {localizeBackendMessage(liveBookmarkProgress.detail, t)}
                        </span>
                      )}
                    </div>
                    <span className="shrink-0 font-mono text-[11.5px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                      {syncingBookmarks && liveBookmarkProgress && liveBookmarkProgress.total > 0
                        ? `${liveBookmarkProgress.completed}/${liveBookmarkProgress.total} (${pct}%)`
                        : syncingBookmarks
                          ? `${pct}%`
                          : isFailed
                            ? t("settingsSub.collection.jobStatus.failed")
                            : isDone
                              ? t("settingsSub.collection.jobStatus.succeeded")
                              : t("settingsSub.collection.status.idle")}
                    </span>
                  </div>
                  <div className="h-2 w-full overflow-hidden rounded-full" style={{ backgroundColor: "var(--bg-subtle)" }}>
                    <div
                      className="h-full transition-all duration-200"
                      style={{
                        width: `${pct}%`,
                        backgroundColor: isFailed
                          ? "var(--danger)"
                          : isDone
                            ? "var(--success)"
                            : "var(--accent)",
                      }}
                    />
                  </div>
                </div>
              );
            })()}
          </section>
  );
}
