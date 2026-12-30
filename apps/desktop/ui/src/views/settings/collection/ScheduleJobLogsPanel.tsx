import { RefreshCw } from "lucide-react";
import { localizeBackendMessage, useI18n } from "../../../i18n";
import type { JobRunRecord, SettingsConfig } from "../../../lib/types";
import {
  formatJobStatsSummary,
  formatShortTimestamp,
  getJobKindLabel,
  getJobStatusLabel,
  SCHEDULE_INTERVAL_OPTIONS,
} from "./shared";

export interface ScheduleJobLogsPanelProps {
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  jobRuns: JobRunRecord[];
  loadingJobs: boolean;
  onCommitSettings: (
    next: SettingsConfig,
    opts?: { successMessage?: string; errorMessage?: string }
  ) => Promise<boolean>;
  onRefreshJobs: () => void;
}

export function ScheduleJobLogsPanel({
  settings,
  loadingSettings,
  jobRuns,
  loadingJobs,
  onCommitSettings,
  onRefreshJobs,
}: ScheduleJobLogsPanelProps) {
  const { t, formatDateTime, formatNumber } = useI18n();

  return (
        <div className="space-y-5">
          {!settings ? (
            <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
              {loadingSettings
                ? t("settingsSub.collection.schedule.loading")
                : t("settingsSub.collection.sources.empty")}
            </div>
          ) : (
            <section
              className="space-y-3 rounded-[6px] border p-4"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
            >
              <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.schedule.title")}</h2>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                <label className="block text-[12px]">
                  {t("settingsSub.collection.schedule.rssLabel")}
                  <select
                    value={settings.rss_interval_mins ?? 60}
                    onChange={(e) =>
                      void onCommitSettings({ ...settings, rss_interval_mins: Number(e.target.value) })
                    }
                    className="input-desktop mt-1 w-full text-[12px]"
                  >
                    {SCHEDULE_INTERVAL_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {t(opt.labelKey)}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="block text-[12px]">
                  {t("settingsSub.collection.schedule.bookmarksLabel")}
                  <select
                    value={settings.bookmark_interval_mins ?? 240}
                    onChange={(e) =>
                      void onCommitSettings({
                        ...settings,
                        bookmark_interval_mins: Number(e.target.value),
                      })
                    }
                    className="input-desktop mt-1 w-full text-[12px]"
                  >
                    {SCHEDULE_INTERVAL_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {t(opt.labelKey)}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="block text-[12px]">
                  {t("settingsSub.collection.schedule.searchLabel")}
                  <select
                    value={settings.active_search_schedule_mins ?? 720}
                    onChange={(e) =>
                      void onCommitSettings({
                        ...settings,
                        active_search_schedule_mins: Number(e.target.value),
                      })
                    }
                    className="input-desktop mt-1 w-full text-[12px]"
                  >
                    {SCHEDULE_INTERVAL_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {t(opt.labelKey)}
                      </option>
                    ))}
                  </select>
                </label>
              </div>

              <div
                className="rounded-[5px] border px-3 py-2 text-[12px]"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
              >
                <div className="font-medium" style={{ color: "var(--ink)" }}>
                  {t("settingsSub.collection.schedule.evolveTitle")}
                </div>
                <p className="mt-0.5 leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.schedule.evolveDesc")}
                </p>
              </div>

              <p className="text-[11.5px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
                {t("settingsSub.collection.schedule.runtimeNote")}
              </p>

              <div
                className="rounded-[5px] border px-3 py-2.5 text-[12px]"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
              >
                <label className="flex items-center gap-2 font-medium" style={{ color: "var(--ink)" }}>
                  <input
                    type="checkbox"
                    checked={Boolean(settings.debug_recommendation_log)}
                    onChange={(e) =>
                      void onCommitSettings({
                        ...settings,
                        debug_recommendation_log: e.target.checked,
                      })
                    }
                  />
                  <span>{t("settingsSub.collection.schedule.debugLabel")}</span>
                </label>
                <p className="mt-1 pl-5 text-[11.5px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.schedule.debugDesc")}
                </p>
              </div>
            </section>
          )}

          <section className="space-y-2">
            <div className="flex items-center justify-between">
              <h3 className="text-[13.5px] font-semibold">{t("settingsSub.collection.jobs.title")}</h3>
              <button
                type="button"
                disabled={loadingJobs}
                onClick={onRefreshJobs}
                className="btn-base btn-secondary btn-sm"
              >
                <RefreshCw size={12} className={loadingJobs ? "animate-spin" : ""} />
                <span>
                  {loadingJobs ? t("common.loading") : t("settingsSub.collection.jobs.refresh")}
                </span>
              </button>
            </div>

            {loadingJobs && jobRuns.length === 0 ? (
              <div
                className="rounded-[6px] border px-3 py-4 text-[12px]"
                style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
              >
                {t("settingsSub.collection.jobs.loading")}
              </div>
            ) : (
              <div className="overflow-x-auto rounded-[6px] border" style={{ borderColor: "var(--border)" }}>
                <table className="w-full table-fixed border-collapse text-[12px]">
                  <thead>
                    <tr style={{ backgroundColor: "var(--bg-canvas)", color: "var(--ink-secondary)" }}>
                      <th className="w-[124px] whitespace-nowrap border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>
                        {t("settingsSub.collection.jobs.colType")}
                      </th>
                      <th className="w-[72px] whitespace-nowrap border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>
                        {t("settingsSub.collection.jobs.colStatus")}
                      </th>
                      <th className="w-[104px] whitespace-nowrap border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>
                        {t("settingsSub.collection.jobs.colTime")}
                      </th>
                      <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>
                        {t("settingsSub.collection.jobs.colSummary")}
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {jobRuns.length === 0 && (
                      <tr>
                        <td colSpan={4} className="px-3 py-3 text-center" style={{ color: "var(--ink-muted)" }}>
                          {t("settingsSub.collection.jobs.empty")}
                        </td>
                      </tr>
                    )}
                    {jobRuns.map((job) => (
                      <tr key={job.id} className="border-b align-top last:border-b-0" style={{ borderColor: "var(--border)" }}>
                        <td className="whitespace-nowrap px-3 py-2 font-medium" title={job.job_kind}>
                          {getJobKindLabel(job.job_kind, t)}
                        </td>
                        <td className="whitespace-nowrap px-3 py-2">
                          <span
                            className="inline-flex items-center rounded px-1.5 py-[1px] text-[11px] font-medium"
                            style={{
                              backgroundColor:
                                job.status === "succeeded"
                                  ? "var(--success-soft)"
                                  : job.status === "failed"
                                    ? "var(--danger-soft)"
                                    : "var(--accent-soft)",
                              color:
                                job.status === "succeeded"
                                  ? "var(--success)"
                                  : job.status === "failed"
                                    ? "var(--danger)"
                                    : "var(--accent)",
                            }}
                          >
                            {getJobStatusLabel(job.status, t)}
                          </span>
                        </td>
                        <td className="whitespace-nowrap px-3 py-2 tabular-nums" style={{ color: "var(--ink-muted)" }}>
                          {formatShortTimestamp(job.started_at, formatDateTime)}
                        </td>
                        <td className="selectable break-words px-3 py-2 [overflow-wrap:anywhere]">
                          <div className="leading-snug">
                            {formatJobStatsSummary(job.stats_summary, t, formatNumber)}
                          </div>
                          {job.error_summary && (
                            <div role="alert" className="mt-1 break-all text-[11.5px] leading-snug" style={{ color: "var(--danger)" }}>
                              {localizeBackendMessage(job.error_summary, t)}
                            </div>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        </div>
  );
}
