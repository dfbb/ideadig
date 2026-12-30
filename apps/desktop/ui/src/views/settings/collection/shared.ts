import { localizeBackendMessage, type TranslateFn, type TranslationKey } from "../../../i18n";
import { getLocalizedLogStageLabels } from "../settingsState";

export const OPENCLI_EXTENSION_STORE_URL =
  "https://chromewebstore.google.com/detail/opencli/ildkmabpimmkaediidaifkhjpohdnifk";

// Re-export backend protocol constant from canonical runtime event reducer.
export { BACKEND_SYNC_DONE_STAGE } from "../../../lib/runtimeEventStore";

export type PendingResetAction =
  | "bookmarks"
  | "cold_start"
  | "fetched_feed"
  | "fetched_active_search"
  | "clear_profile_wiki";

export function getDitingSourceLabel(source: string, t: TranslateFn): string {
  switch (source) {
    case "env_override":
      return t("settingsSub.collection.ditingSource.envOverride");
    case "auto_updated":
      return t("settingsSub.collection.ditingSource.autoUpdated");
    case "bundled":
      return t("settingsSub.collection.ditingSource.bundled");
    case "path":
      return "PATH";
    default:
      return source;
  }
}

export const SCHEDULE_INTERVAL_OPTIONS: ReadonlyArray<{ value: number; labelKey: TranslationKey }> = [
  { value: 0, labelKey: "settingsSub.collection.schedule.manualOnly" },
  { value: 30, labelKey: "settingsSub.collection.schedule.every30Mins" },
  { value: 60, labelKey: "settingsSub.collection.schedule.every1Hour" },
  { value: 120, labelKey: "settingsSub.collection.schedule.every2Hours" },
  { value: 240, labelKey: "settingsSub.collection.schedule.every4Hours" },
  { value: 360, labelKey: "settingsSub.collection.schedule.every6Hours" },
  { value: 720, labelKey: "settingsSub.collection.schedule.every12Hours" },
  { value: 1440, labelKey: "settingsSub.collection.schedule.every24Hours" },
];

export function formatPlatformName(platform: string, t: TranslateFn): string {
  switch (platform.toLowerCase()) {
    case "twitter":
      return "Twitter / X";
    case "zhihu":
      return t("desktop.source.zhihu");
    case "weibo":
      return t("settingsSub.collection.platform.weibo");
    case "reddit":
      return "Reddit";
    case "hn":
      return "Hacker News";
    case "arxiv":
      return "arXiv";
    case "youtube":
      return "YouTube";
    default:
      return platform.toUpperCase();
  }
}

export function formatLoginStatusMessage(message: string, t: TranslateFn): string {
  if (message === "logged_in") return t("settingsSub.collection.login.loggedIn");
  if (message === "not_logged_in") return t("settingsSub.collection.login.notLoggedIn");
  return localizeBackendMessage(message, t);
}

export function getJobKindLabel(kind: string, t: TranslateFn): string {
  switch (kind) {
    case "daily_sync":
      return t("settingsSub.collection.jobKind.dailySync");
    case "rss_sync":
      return t("settingsSub.collection.jobKind.rssSync");
    case "bookmark_sync":
      return t("settingsSub.collection.jobKind.bookmarkSync");
    case "active_search":
      return t("desktop.source.activeSearch");
    case "cold_start":
      return t("settingsSub.collection.jobKind.coldStart");
    case "persona_evolve":
      return t("settingsSub.collection.jobKind.personaEvolve");
    case "content_translation":
      return t("settingsSub.collection.jobKind.contentTranslation");
    default:
      return kind;
  }
}

export function getJobStatusLabel(status: string, t: TranslateFn): string {
  switch (status) {
    case "succeeded":
      return t("settingsSub.collection.jobStatus.succeeded");
    case "failed":
      return t("settingsSub.collection.jobStatus.failed");
    case "running":
      return t("settingsSub.collection.jobStatus.running");
    case "cancelled":
      return t("settingsSub.collection.jobStatus.cancelled");
    default:
      return status;
  }
}

export function formatShortTimestamp(
  raw: string,
  formatDateTime: (value: Date | number | string, options?: Intl.DateTimeFormatOptions) => string
): string {
  const normalized = raw.includes(" ") && !raw.includes("T") ? raw.replace(" ", "T") : raw;
  const parsed = new Date(normalized);
  if (Number.isNaN(parsed.getTime())) return raw.slice(5, 16).replace("T", " ");
  return formatDateTime(parsed, {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

export function formatJobStatsSummary(
  raw: string,
  t: TranslateFn,
  formatNumber: (value: number) => string
): string {
  const trimmed = raw.trim();
  if (!trimmed) return "—";
  if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
    try {
      const obj = JSON.parse(trimmed) as Record<string, unknown>;
      const parts: string[] = [];
      if (typeof obj.trigger === "string") {
        if (obj.trigger === "scheduled") {
          parts.push(t("settingsSub.collection.jobStats.triggerScheduled"));
        } else if (obj.trigger === "manual") {
          parts.push(t("settingsSub.collection.jobStats.triggerManual"));
        } else if (obj.trigger === "startup" || obj.trigger === "catch_up") {
          parts.push(t("settingsSub.collection.jobStats.triggerStartup"));
        } else {
          parts.push(obj.trigger);
        }
      }
      if (typeof obj.rss_fetched === "number") {
        parts.push(t("settingsSub.collection.jobStats.rssFetched", { count: formatNumber(obj.rss_fetched) }));
      }
      if (typeof obj.search_fetched === "number") {
        parts.push(t("settingsSub.collection.jobStats.searchFetched", { count: formatNumber(obj.search_fetched) }));
      }
      if (typeof obj.bookmarks_fetched === "number") {
        parts.push(t("settingsSub.collection.jobStats.bookmarksFetched", { count: formatNumber(obj.bookmarks_fetched) }));
      }
      if (typeof obj.fetched_count === "number") {
        parts.push(t("settingsSub.collection.jobStats.fetchedCount", { count: formatNumber(obj.fetched_count) }));
      }
      if (typeof obj.total_bookmarks === "number") {
        parts.push(t("settingsSub.collection.jobStats.totalBookmarks", { count: formatNumber(obj.total_bookmarks) }));
      }
      if (typeof obj.selected_count === "number") {
        parts.push(t("settingsSub.collection.jobStats.selectedCount", { count: formatNumber(obj.selected_count) }));
      }
      if (typeof obj.new_items === "number") {
        parts.push(t("settingsSub.collection.jobStats.newItems", { count: formatNumber(obj.new_items) }));
      }
      if (typeof obj.deduped_count === "number") {
        parts.push(t("settingsSub.collection.jobStats.dedupedCount", { count: formatNumber(obj.deduped_count) }));
      }
      if (typeof obj.stage === "string" && obj.stage) {
        parts.push(
          t("settingsSub.collection.jobStats.stage", {
            stage: getLocalizedLogStageLabels(t)[obj.stage] ?? obj.stage,
          })
        );
      }
      if (parts.length > 0) return parts.join(" · ");
      const compactKeys = Object.entries(obj)
        .filter(([k, v]) => k !== "job_id" && (typeof v === "number" || typeof v === "string" || typeof v === "boolean"))
        .slice(0, 4)
        .map(([k, v]) => `${k}: ${String(v)}`);
      if (compactKeys.length > 0) return compactKeys.join(" · ");
    } catch {
      // fall back to raw string
    }
  }
  return localizeBackendMessage(trimmed, t);
}
