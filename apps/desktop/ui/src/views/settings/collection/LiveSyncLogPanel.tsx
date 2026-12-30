import { useState } from "react";
import { localizeBackendMessage, useI18n } from "../../../i18n";
import type { SyncLogEntry } from "../../../lib/types";
import { resolveSyncLogCategory, type SyncLogCategory } from "../settingsState";

export interface LiveSyncLogPanelProps {
  syncLogs: SyncLogEntry[];
  logStageLabels: Record<string, string>;
  onClearSyncLogs?: () => void;
}

export function LiveSyncLogPanel({
  syncLogs,
  logStageLabels,
  onClearSyncLogs,
}: LiveSyncLogPanelProps) {
  const { t, formatNumber } = useI18n();
  const [logFilter, setLogFilter] = useState<"all" | SyncLogCategory>("all");
  return (
    <>
          {(() => {
            const interestLogCount = syncLogs.filter(
              (e) => resolveSyncLogCategory(e) === "interest_gen"
            ).length;
            const rssLogCount = syncLogs.filter(
              (e) => resolveSyncLogCategory(e) === "daily_sync"
            ).length;
            const searchLogCount = syncLogs.filter(
              (e) => resolveSyncLogCategory(e) === "active_search"
            ).length;
            const bookmarkLogCount = syncLogs.filter(
              (e) => resolveSyncLogCategory(e) === "bookmark_sync"
            ).length;
            const translationLogCount = syncLogs.filter(
              (e) => resolveSyncLogCategory(e) === "content_translation"
            ).length;
            const filteredLogs = syncLogs.filter((entry) =>
              logFilter === "all" ? true : resolveSyncLogCategory(entry) === logFilter
            );
            return (
              <section className="space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h3 className="text-[13px] font-semibold">
                    {t("settingsSub.collection.logs.title", { count: filteredLogs.length })}
                  </h3>
                  <div className="flex flex-wrap items-center gap-1.5 text-[11.5px]">
                    {(
                      [
                        {
                          id: "all",
                          label: t("settingsSub.collection.logs.filterAll", {
                            count: formatNumber(syncLogs.length),
                          }),
                        },
                        {
                          id: "interest_gen",
                          label: t("settingsSub.collection.logs.filterInterest", {
                            count: formatNumber(interestLogCount),
                          }),
                        },
                        {
                          id: "daily_sync",
                          label: t("settingsSub.collection.logs.filterRss", {
                            count: formatNumber(rssLogCount),
                          }),
                        },
                        {
                          id: "active_search",
                          label: t("settingsSub.collection.logs.filterSearch", {
                            count: formatNumber(searchLogCount),
                          }),
                        },
                        {
                          id: "bookmark_sync",
                          label: t("settingsSub.collection.logs.filterBookmarks", {
                            count: formatNumber(bookmarkLogCount),
                          }),
                        },
                        {
                          id: "content_translation",
                          label: t("settingsSub.collection.logs.filterTranslation", {
                            count: formatNumber(translationLogCount),
                          }),
                        },
                      ] as const
                    ).map((tab) => (
                      <button
                        key={tab.id}
                        type="button"
                        onClick={() => setLogFilter(tab.id)}
                        className="rounded-[4px] border px-2 py-0.5 transition-colors"
                        style={{
                          borderColor: logFilter === tab.id ? "var(--accent)" : "var(--border)",
                          backgroundColor:
                            logFilter === tab.id ? "var(--accent-soft)" : "var(--bg-surface)",
                          color:
                            logFilter === tab.id ? "var(--accent)" : "var(--ink-secondary)",
                          fontWeight: logFilter === tab.id ? 600 : 400,
                        }}
                      >
                        {tab.label}
                      </button>
                    ))}
                    {onClearSyncLogs && (
                      <button
                        type="button"
                        disabled={syncLogs.length === 0}
                        onClick={onClearSyncLogs}
                        className="btn-base btn-secondary btn-sm ml-1"
                      >
                        {t("settingsSub.collection.logs.clear")}
                      </button>
                    )}
                  </div>
                </div>
                <div
                  className="selectable max-h-[340px] overflow-auto rounded-[6px] border p-3 font-mono text-[11.5px] leading-relaxed"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  {filteredLogs.length === 0 ? (
                    <div style={{ color: "var(--ink-muted)" }}>
                      {t("settingsSub.collection.logs.empty")}
                    </div>
                  ) : (
                    <div className="space-y-1">
                      {[...filteredLogs].reverse().map((entry) => {
                        const stageLabel = logStageLabels[entry.stage] ?? entry.stage;
                        const isInterest = resolveSyncLogCategory(entry) === "interest_gen";
                        return (
                          <div key={entry.id} className="flex items-start gap-2">
                            <span className="shrink-0 tabular-nums" style={{ color: "var(--ink-muted)" }}>
                              {entry.timestamp}
                            </span>
                            <span
                              className="shrink-0 rounded px-1 text-[10.5px]"
                              style={{
                                backgroundColor:
                                  entry.level === "error"
                                    ? "var(--danger-soft)"
                                    : entry.level === "warn"
                                      ? "var(--warning-soft)"
                                      : isInterest
                                        ? "var(--accent-soft)"
                                        : "var(--bg-subtle)",
                                color:
                                  entry.level === "error"
                                    ? "var(--danger)"
                                    : entry.level === "warn"
                                      ? "var(--warning)"
                                      : isInterest
                                        ? "var(--accent)"
                                        : "var(--ink-secondary)",
                              }}
                            >
                              {stageLabel}
                            </span>
                            <span
                              className="min-w-0 break-all"
                              style={{
                                color:
                                  entry.level === "error"
                                    ? "var(--danger)"
                                    : entry.level === "warn"
                                      ? "var(--warning)"
                                      : "var(--ink)",
                              }}
                            >
                              {localizeBackendMessage(entry.detail, t)}
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              </section>
            );
          })()}
    </>
  );
}
