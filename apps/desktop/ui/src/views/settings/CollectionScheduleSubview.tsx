import { type KeyboardEvent, type MouseEvent, useState } from "react";
import {
  AlertTriangle,
  Bookmark,
  CheckCircle2,
  Chrome,
  ExternalLink,
  Play,
  RefreshCw,
  Rss,
  Search,
  Square,
  Trash2,
  Upload,
  XCircle,
} from "lucide-react";
import {
  localizeBackendMessage,
  type TranslateFn,
  type TranslationKey,
  useI18n,
} from "../../i18n";
import { resolveContentProfileDisplayName } from "../../lib/contentProfiles";
import { Modal } from "../../components/Modal";
import { openExternalPath } from "../../lib/ipc";
import type {
  AppStatus,
  ChromeBridgeDiagnostics,
  CollectionTaskKind,
  ContentProfileDto,
  ContentTranslationStatus,
  InterestGenerationEvent,
  JobRunRecord,
  SettingsConfig,
  SyncLogEntry,
  SyncProgressEvent,
} from "../../lib/types";
import {
  ACTIVE_SEARCH_PIPELINE_STAGES,
  type CollectionTab,
  INTEREST_PIPELINE_STAGES,
  resolveSyncLogCategory,
  RSS_PIPELINE_STAGES,
  type SyncLogCategory,
} from "./settingsState";

const OPENCLI_EXTENSION_STORE_URL =
  "https://chromewebstore.google.com/detail/opencli/ildkmabpimmkaediidaifkhjpohdnifk";

// Backend protocol constant for terminal sync completion events (matches App.tsx).
const BACKEND_SYNC_DONE_STAGE = "同步完成";

function getDitingSourceLabel(source: string, t: TranslateFn): string {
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

const SCHEDULE_INTERVAL_OPTIONS: ReadonlyArray<{ value: number; labelKey: TranslationKey }> = [
  { value: 0, labelKey: "settingsSub.collection.schedule.manualOnly" },
  { value: 30, labelKey: "settingsSub.collection.schedule.every30Mins" },
  { value: 60, labelKey: "settingsSub.collection.schedule.every1Hour" },
  { value: 120, labelKey: "settingsSub.collection.schedule.every2Hours" },
  { value: 240, labelKey: "settingsSub.collection.schedule.every4Hours" },
  { value: 360, labelKey: "settingsSub.collection.schedule.every6Hours" },
  { value: 720, labelKey: "settingsSub.collection.schedule.every12Hours" },
  { value: 1440, labelKey: "settingsSub.collection.schedule.every24Hours" },
];

export type PendingResetAction =
  | "bookmarks"
  | "cold_start"
  | "fetched_feed"
  | "fetched_active_search"
  | "clear_profile_wiki";

interface CollectionScheduleSubviewProps {
  activeTab: CollectionTab;
  onTabChange: (tab: CollectionTab) => void;
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  contentProfilesList: ContentProfileDto[];
  status?: AppStatus | null;
  chromeDiag: ChromeBridgeDiagnostics | null;
  checkingChrome: boolean;
  checkingDitingUpdate: boolean;
  isInterestRunning: boolean;
  isRssSyncing: boolean;
  isActiveSearching: boolean;
  syncingBookmarks: boolean;
  anyCollectionRunning: boolean;
  switchingDir: boolean;
  clearingFetched: boolean;
  clearingActiveSearch: boolean;
  clearingProfileWiki: boolean;
  cancellingTask: CollectionTaskKind | null;
  liveProgress?: SyncProgressEvent | null;
  liveActiveSearchProgress?: SyncProgressEvent | null;
  liveBookmarkProgress?: SyncProgressEvent | null;
  liveInterestProgress?: InterestGenerationEvent | null;
  translationStatus?: ContentTranslationStatus | null;
  translationActionPending?: boolean;
  translationIdleHint?: boolean;
  syncLogs?: SyncLogEntry[];
  jobRuns: JobRunRecord[];
  loadingJobs: boolean;
  onCommitSettings: (
    next: SettingsConfig,
    opts?: { successMessage?: string; errorMessage?: string }
  ) => Promise<boolean>;
  onScheduleSettingsSave: (next: SettingsConfig) => void;
  onFlushSettingsSave: () => void;
  onOpmlFile: (file: File) => void;
  onRefreshChrome: () => void;
  onCheckDitingUpdate: () => void;
  onPlatformLogin: (platform: string) => void;
  onSyncBookmarksClick: (e: MouseEvent<HTMLButtonElement>) => void;
  onSyncBookmarksContextMenu: (e: MouseEvent<HTMLButtonElement>) => void;
  onColdStartClick: (e: MouseEvent<HTMLButtonElement>) => void;
  onColdStartContextMenu: (e: MouseEvent<HTMLButtonElement>) => void;
  onCancelTask: (task: CollectionTaskKind) => void;
  onRequestReset: (action: PendingResetAction) => void;
  onClearSyncLogs?: () => void;
  onTriggerRssSync?: () => void;
  onTriggerActiveSearch?: () => void;
  onTriggerTranslation?: () => void;
  onPauseTranslation?: () => void;
  onRefreshJobs: () => void;
  onNotify: (msg: string) => void;
}

function formatPlatformName(platform: string, t: TranslateFn): string {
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

function formatLoginStatusMessage(message: string, t: TranslateFn): string {
  if (message === "logged_in") return t("settingsSub.collection.login.loggedIn");
  if (message === "not_logged_in") return t("settingsSub.collection.login.notLoggedIn");
  return localizeBackendMessage(message, t);
}

function getJobKindLabel(kind: string, t: TranslateFn): string {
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

function getJobStatusLabel(status: string, t: TranslateFn): string {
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

function getPipelineStageLabel(stageId: string, t: TranslateFn): string | undefined {
  switch (stageId) {
    case "rss":
      return t("settingsSub.collection.stage.rss");
    case "active_search":
      return t("desktop.source.activeSearch");
    case "dedupe":
      return t("settingsSub.collection.stage.dedupe");
    case "prefilter":
      return t("shell.pipeline.stage.vector_prefilter");
    case "understand":
      return t("shell.pipeline.stage.understand_score");
    case "coarse_rank":
      return t("shell.pipeline.stage.coarse_rank");
    case "rerank":
      return t("shell.pipeline.stage.llm_rerank");
    case "select_pool":
      return t("settingsSub.collection.stage.selectPool");
    case "enrich":
      return t("shell.pipeline.stage.deep_analysis");
    case "corpus_scan":
      return t("settingsSub.collection.stage.corpusScan");
    case "bookmark_cluster":
      return t("settingsSub.collection.stage.bookmarkCluster");
    case "doc_map":
      return t("settingsSub.collection.stage.docMap");
    case "profile_reduce":
      return t("settingsSub.collection.stage.profileReduce");
    case "wiki_seed":
      return t("settingsSub.collection.stage.wikiSeed");
    case "rss_classify":
      return t("settingsSub.collection.stage.rssClassify");
    case "finalize":
      return t("settingsSub.collection.stage.finalize");
    default:
      return undefined;
  }
}

function getLogStageLabel(stage: string, t: TranslateFn): string {
  if (stage === BACKEND_SYNC_DONE_STAGE) return t("settingsSub.collection.logStage.syncDone");
  switch (stage) {
    case "rss":
      return t("settingsSub.collection.stage.rss");
    case "active_search":
      return t("desktop.source.activeSearch");
    case "bookmarks":
    case "bookmark_sync":
      return t("settingsSub.collection.logStage.bookmarks");
    case "dedupe":
      return t("settingsSub.collection.stage.dedupe");
    case "prefilter":
      return t("shell.pipeline.stage.vector_prefilter");
    case "understand":
      return t("shell.pipeline.stage.understand_score");
    case "coarse_rank":
      return t("shell.pipeline.stage.coarse_rank");
    case "rerank":
      return t("shell.pipeline.stage.llm_rerank");
    case "select_pool":
    case "rank":
      return t("settingsSub.collection.stage.selectPool");
    case "enrich":
    case "summarize":
      return t("shell.pipeline.stage.deep_analysis");
    case "hydrate":
      return t("settingsSub.collection.logStage.hydrate");
    case "translate":
      return t("settingsSub.collection.logStage.translate");
    case "persona_evolve":
      return t("settingsSub.collection.logStage.personaEvolve");
    case "cancelled":
    case "tq_paused":
      return t("settingsSub.collection.logStage.cancelled");
    case "failed":
      return t("settingsSub.collection.logStage.failed");
    case "corpus_scan":
      return t("settingsSub.collection.stage.corpusScan");
    case "bookmark_cluster":
      return t("settingsSub.collection.stage.bookmarkCluster");
    case "doc_map":
      return t("settingsSub.collection.logStage.docMapShort");
    case "profile_reduce":
      return t("settingsSub.collection.logStage.profileReduceShort");
    case "wiki_seed":
      return t("settingsSub.collection.stage.wikiSeed");
    case "interest_bootstrap":
      return t("settingsSub.collection.logStage.interestBootstrap");
    case "rss_classify":
      return t("settingsSub.collection.stage.rssClassify");
    case "finalize":
      return t("settingsSub.collection.logStage.finalizeShort");
    case "interest_queue":
      return t("settingsSub.collection.logStage.interestQueue");
    case "interest_gen":
      return t("settingsSub.collection.logStage.interestGen");
    case "cold_start":
      return t("settingsSub.collection.logStage.coldStart");
    case "daily_sync":
      return t("settingsSub.collection.logStage.dailySync");
    case "tq_enqueue":
      return t("settingsSub.collection.logStage.tqEnqueue");
    case "tq_probe":
      return t("settingsSub.collection.logStage.tqProbe");
    case "tq_start":
      return t("settingsSub.collection.logStage.tqStart");
    case "tq_item":
      return t("settingsSub.collection.logStage.tqItem");
    case "tq_titles":
      return t("settingsSub.collection.logStage.tqTitles");
    case "tq_failed":
      return t("settingsSub.collection.logStage.tqFailed");
    case "tq_backoff":
      return t("settingsSub.collection.logStage.tqBackoff");
    case "tq_preempt":
      return t("settingsSub.collection.logStage.tqPreempt");
    case "tq_completed":
      return t("settingsSub.collection.logStage.tqCompleted");
    case "tq_evicted":
      return t("settingsSub.collection.logStage.tqEvicted");
    case "tq_idle":
      return t("settingsSub.collection.logStage.tqIdle");
    case "tq_cancelled":
      return t("settingsSub.collection.logStage.tqCancelled");
    default:
      return stage;
  }
}

function getTranslationTierLabel(tier: string, t: TranslateFn): string {
  switch (tier) {
    case "active_search":
      return t("shell.translationTier.active_search");
    case "rss_pool":
      return t("shell.translationTier.rss_pool");
    case "bookmarks":
      return t("shell.translationTier.bookmarks");
    case "rss_rest":
      return t("shell.translationTier.rss_rest");
    default:
      return tier;
  }
}

function formatShortTimestamp(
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

function formatJobStatsSummary(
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
            stage: getLogStageLabel(obj.stage, t),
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

export function CollectionScheduleSubview({
  activeTab,
  onTabChange,
  settings,
  loadingSettings,
  contentProfilesList,
  status = null,
  chromeDiag,
  checkingChrome,
  checkingDitingUpdate,
  isInterestRunning,
  isRssSyncing,
  isActiveSearching,
  syncingBookmarks,
  anyCollectionRunning,
  switchingDir,
  clearingFetched,
  clearingActiveSearch,
  clearingProfileWiki,
  cancellingTask,
  liveProgress = null,
  liveActiveSearchProgress = null,
  liveBookmarkProgress = null,
  liveInterestProgress = null,
  translationStatus = null,
  translationActionPending = false,
  translationIdleHint = false,
  syncLogs = [],
  jobRuns,
  loadingJobs,
  onCommitSettings,
  onScheduleSettingsSave,
  onFlushSettingsSave,
  onOpmlFile,
  onRefreshChrome,
  onCheckDitingUpdate,
  onPlatformLogin,
  onSyncBookmarksClick,
  onSyncBookmarksContextMenu,
  onColdStartClick,
  onColdStartContextMenu,
  onCancelTask,
  onRequestReset,
  onClearSyncLogs,
  onTriggerRssSync,
  onTriggerActiveSearch,
  onTriggerTranslation,
  onPauseTranslation,
  onRefreshJobs,
  onNotify,
}: CollectionScheduleSubviewProps) {
  const { locale, t, formatDateTime, formatNumber } = useI18n();
  const [logFilter, setLogFilter] = useState<"all" | SyncLogCategory>("all");
  const [rssFilter, setRssFilter] = useState("");
  const [rssExpanded, setRssExpanded] = useState(false);
  const [pendingDeleteFeed, setPendingDeleteFeed] = useState<
    SettingsConfig["rss_feeds"][number] | null
  >(null);
  const [deletingFeed, setDeletingFeed] = useState(false);

  const handleNumberKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      onFlushSettingsSave();
      e.currentTarget.blur();
    }
  };

  const handleConfirmDeleteFeed = async () => {
    if (!settings || !pendingDeleteFeed || deletingFeed) return;
    setDeletingFeed(true);
    try {
      const target = pendingDeleteFeed;
      const ok = await onCommitSettings(
        {
          ...settings,
          rss_feeds: settings.rss_feeds.filter((f) => f.id !== target.id),
        },
        {
          successMessage: t("settingsSub.collection.deleteFeed.success", { title: target.title }),
          errorMessage: t("settingsSub.collection.deleteFeed.error"),
        }
      );
      if (ok) setPendingDeleteFeed(null);
    } finally {
      setDeletingFeed(false);
    }
  };

  const handleOpenExtensionStore = async () => {
    try {
      await openExternalPath({ target: OPENCLI_EXTENSION_STORE_URL });
    } catch (err) {
      onNotify(
        t("settingsSub.collection.openExtStoreFailed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label={t("settingsSub.collection.tabs.ariaLabel")}>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "sources"}
            onClick={() => onTabChange("sources")}
            className="segmented-item"
          >
            {t("settingsSub.collection.tabs.sources")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "progress"}
            onClick={() => onTabChange("progress")}
            className="segmented-item"
          >
            {t("settingsSub.collection.tabs.progress")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "schedule"}
            onClick={() => onTabChange("schedule")}
            className="segmented-item"
          >
            {t("settingsSub.collection.tabs.schedule")}
          </button>
        </div>
      </div>

      {/* Sources */}
      {activeTab === "sources" && !settings && (
        <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingSettings
            ? t("settingsSub.collection.sources.loading")
            : t("settingsSub.collection.sources.empty")}
        </div>
      )}
      {activeTab === "sources" && settings && (
        <>
          <section className="space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.rss.title")}</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.rss.summary", {
                    total: settings.rss_feeds.length,
                    enabled: settings.rss_feeds.filter((f) => f.enabled).length,
                  })}
                </p>
              </div>
              <div className="flex items-center gap-2">
                {settings.rss_feeds.length > 6 && (
                  <div className="search-field relative flex items-center">
                    <Search
                      size={12}
                      className="pointer-events-none absolute left-2.5"
                      style={{ color: "var(--ink-muted)" }}
                    />
                    <input
                      type="text"
                      value={rssFilter}
                      onChange={(e) => setRssFilter(e.target.value)}
                      placeholder={t("settingsSub.collection.rss.filterPlaceholder")}
                      aria-label={t("settingsSub.collection.rss.filterAriaLabel")}
                      className="input-desktop w-[184px] text-[12px]"
                      style={{ height: "26px" }}
                    />
                  </div>
                )}
                <label className="btn-base btn-secondary">
                  <Upload size={12} />
                  <span>{t("settingsSub.collection.rss.importOpml")}</span>
                  <input
                    type="file"
                    accept=".opml,.xml"
                    className="hidden"
                    onChange={(e) => {
                      const file = e.target.files?.[0];
                      if (file) onOpmlFile(file);
                    }}
                  />
                </label>
              </div>
            </div>

            {(() => {
              const q = rssFilter.trim().toLowerCase();
              const indexed = settings.rss_feeds
                .map((feed, idx) => ({ feed, idx }))
                .filter(
                  ({ feed }) =>
                    !q ||
                    feed.title.toLowerCase().includes(q) ||
                    feed.xml_url.toLowerCase().includes(q)
                );
              const DEFAULT_VISIBLE = 8;
              const visibleFeeds =
                q || rssExpanded ? indexed : indexed.slice(0, DEFAULT_VISIBLE);
              const hiddenCount = indexed.length - visibleFeeds.length;
              return (
                <div
                  className="overflow-hidden rounded-[6px] border"
                  style={{ borderColor: "var(--border)" }}
                >
                  {visibleFeeds.length > 0 && (
                    <div
                      className="flex items-center justify-between border-b px-3 py-1 text-[11px] font-medium"
                      style={{
                        borderColor: "var(--border)",
                        backgroundColor: "var(--bg-canvas)",
                        color: "var(--ink-muted)",
                      }}
                    >
                      <span>{t("settingsSub.collection.rss.headerSource")}</span>
                      <span className="pr-7">{t("settingsSub.collection.rss.headerRoute")}</span>
                    </div>
                  )}
                  <div className="max-h-[300px] overflow-auto">
                  {visibleFeeds.length === 0 ? (
                    <div className="px-3 py-4 text-center text-[12px]" style={{ color: "var(--ink-muted)" }}>
                      {q
                        ? t("settingsSub.collection.rss.emptyFiltered")
                        : t("settingsSub.collection.rss.emptyNone")}
                    </div>
                  ) : (
                    visibleFeeds.map(({ feed, idx }) => {
                      const currentRoute = feed.profile_route ?? "";
                      const enabledProfiles = contentProfilesList.filter((p) => p.rules.enabled);
                      const currentProfile = currentRoute
                        ? contentProfilesList.find((p) => p.id === currentRoute)
                        : undefined;
                      const isDisabledRoute = Boolean(
                        currentProfile && !currentProfile.rules.enabled
                      );
                      const hostLabel = (() => {
                        try {
                          return new URL(feed.xml_url).hostname.replace(/^www\./, "");
                        } catch {
                          return feed.xml_url;
                        }
                      })();
                      return (
                        <div
                          key={feed.id}
                          className="group flex items-center justify-between gap-2 border-b px-3 py-1.5 text-[12.5px] last:border-b-0"
                          style={{ borderColor: "var(--border)" }}
                        >
                          <label className="flex min-w-0 flex-1 items-center gap-2">
                            <input
                              type="checkbox"
                              checked={feed.enabled}
                              onChange={(e) => {
                                const next = [...settings.rss_feeds];
                                next[idx] = { ...feed, enabled: e.target.checked };
                                void onCommitSettings({ ...settings, rss_feeds: next });
                              }}
                            />
                            <Rss size={12} style={{ color: "var(--accent)", flexShrink: 0 }} />
                            <span className="truncate font-medium">{feed.title}</span>
                            <span
                              className="truncate text-[11px]"
                              style={{ color: "var(--ink-muted)" }}
                              title={feed.xml_url}
                            >
                              {hostLabel}
                            </span>
                          </label>
                          <div className="flex shrink-0 items-center gap-1.5">
                            <select
                              aria-label={t("settingsSub.collection.rss.routeAriaLabel", {
                                name: feed.title,
                              })}
                              title={t("settingsSub.collection.rss.routeTitle")}
                              value={currentRoute}
                              onChange={(e) => {
                                const next = [...settings.rss_feeds];
                                next[idx] = { ...feed, profile_route: e.target.value || null };
                                void onCommitSettings({ ...settings, rss_feeds: next });
                              }}
                              className="input-desktop h-[22px] w-[124px] py-0 text-[11.5px]"
                            >
                              <option value="">{t("settingsSub.collection.rss.routeAuto")}</option>
                              {isDisabledRoute && currentProfile && (
                                <option value={currentProfile.id} disabled>
                                  {t("settingsSub.collection.rss.routeDisabled", {
                                    name: resolveContentProfileDisplayName(currentProfile, locale),
                                  })}
                                </option>
                              )}
                              {enabledProfiles.map((p) => (
                                <option key={p.id} value={p.id}>
                                  {resolveContentProfileDisplayName(p, locale)}
                                </option>
                              ))}
                            </select>
                            <button
                              type="button"
                              onClick={() => setPendingDeleteFeed(feed)}
                              className="btn-base btn-ghost btn-sm px-1 opacity-45 transition-opacity group-hover:opacity-100 focus:opacity-100"
                              title={t("settingsSub.collection.rss.deleteTitle")}
                              aria-label={t("settingsSub.collection.rss.deleteAriaLabel")}
                            >
                              <Trash2 size={12} />
                            </button>
                          </div>
                        </div>
                      );
                    })
                  )}
                  </div>
                  {hiddenCount > 0 && (
                    <div
                      className="border-t px-3 py-1.5 text-center"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <button
                        type="button"
                        onClick={() => setRssExpanded(true)}
                        className="btn-base btn-ghost btn-sm text-[12px]"
                        style={{ color: "var(--accent)" }}
                      >
                        {t("settingsSub.collection.rss.expandMore", {
                          hidden: hiddenCount,
                          total: indexed.length,
                        })}
                      </button>
                    </div>
                  )}
                  {!q && rssExpanded && indexed.length > DEFAULT_VISIBLE && (
                    <div
                      className="border-t px-3 py-1.5 text-center"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <button
                        type="button"
                        onClick={() => setRssExpanded(false)}
                        className="btn-base btn-ghost btn-sm text-[12px]"
                        style={{ color: "var(--ink-muted)" }}
                      >
                        {t("settingsSub.collection.rss.collapse")}
                      </button>
                    </div>
                  )}
                </div>
              );
            })()}
          </section>

          <section
            className="grid grid-cols-1 gap-5 border-t pt-5 md:grid-cols-2"
            style={{ borderColor: "var(--border)" }}
          >
            <div>
              <div className="mb-2 flex items-center justify-between gap-2">
                <h3 className="text-[13px] font-semibold">{t("settingsSub.collection.search.title")}</h3>
                <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.collection.search.routeHint")}
                </span>
              </div>
              <div className="space-y-1.5">
                {settings.active_search_platforms.map((p, idx) => {
                  const currentRoute = p.profile_route ?? "";
                  const enabledProfiles = contentProfilesList.filter((cp) => cp.rules.enabled);
                  const currentProfile = currentRoute
                    ? contentProfilesList.find((cp) => cp.id === currentRoute)
                    : undefined;
                  const isDisabledRoute = Boolean(
                    currentProfile && !currentProfile.rules.enabled
                  );
                  return (
                    <div
                      key={p.platform}
                      className="flex items-center justify-between gap-2 rounded-[5px] border px-3 py-1.5 text-[12.5px]"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <label className="flex min-w-0 flex-1 items-center gap-2">
                        <input
                          type="checkbox"
                          checked={p.enabled}
                          onChange={(e) => {
                            const next = [...settings.active_search_platforms];
                            next[idx] = { ...p, enabled: e.target.checked };
                            void onCommitSettings({ ...settings, active_search_platforms: next });
                          }}
                        />
                        <span className="font-medium">{formatPlatformName(p.platform, t)}</span>
                      </label>
                      <select
                        aria-label={t("settingsSub.collection.rss.routeAriaLabel", {
                          name: formatPlatformName(p.platform, t),
                        })}
                        title={t("settingsSub.collection.search.platformRouteTitle")}
                        value={currentRoute}
                        onChange={(e) => {
                          const next = [...settings.active_search_platforms];
                          next[idx] = { ...p, profile_route: e.target.value || null };
                          void onCommitSettings({ ...settings, active_search_platforms: next });
                        }}
                        className="input-desktop h-[22px] w-[124px] shrink-0 py-0 text-[11.5px]"
                      >
                        <option value="">{t("settingsSub.collection.rss.routeAuto")}</option>
                        {isDisabledRoute && currentProfile && (
                          <option value={currentProfile.id} disabled>
                            {t("settingsSub.collection.rss.routeDisabled", {
                              name: resolveContentProfileDisplayName(currentProfile, locale),
                            })}
                          </option>
                        )}
                        {enabledProfiles.map((cp) => (
                          <option key={cp.id} value={cp.id}>
                            {resolveContentProfileDisplayName(cp, locale)}
                          </option>
                        ))}
                      </select>
                    </div>
                  );
                })}
              </div>

              <div
                className="mt-3 space-y-2 rounded-[5px] border p-3"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <label className="flex items-center justify-between gap-2 text-[12.5px]">
                  <span>{t("settingsSub.collection.search.maxPerHourLabel")}</span>
                  <div className="flex items-center gap-1.5">
                    <input
                      type="number"
                      min={1}
                      max={500}
                      value={settings.active_search_max_per_hour}
                      onChange={(e) => {
                        const v = Math.max(1, Math.min(500, Number(e.target.value) || 1));
                        onScheduleSettingsSave({ ...settings, active_search_max_per_hour: v });
                      }}
                      onBlur={onFlushSettingsSave}
                      onKeyDown={handleNumberKeyDown}
                      className="input-desktop w-[72px] text-right tabular-nums"
                    />
                    <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                      {t("settingsSub.collection.search.maxPerHourUnit")}
                    </span>
                  </div>
                </label>
                <label className="flex items-center justify-between gap-2 text-[12.5px]">
                  <span>{t("settingsSub.collection.search.intervalLabel")}</span>
                  <div className="flex items-center gap-1.5">
                    <input
                      type="number"
                      min={0}
                      max={60}
                      value={settings.active_search_interval_mins}
                      onChange={(e) => {
                        const raw = Number(e.target.value);
                        const v = Number.isFinite(raw) ? Math.max(0, Math.min(60, Math.floor(raw))) : 2;
                        onScheduleSettingsSave({ ...settings, active_search_interval_mins: v });
                      }}
                      onBlur={onFlushSettingsSave}
                      onKeyDown={handleNumberKeyDown}
                      className="input-desktop w-[72px] text-right tabular-nums"
                    />
                    <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                      {t("settingsSub.collection.search.intervalUnit")}
                    </span>
                  </div>
                </label>
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.collection.search.rateLimitHint")}
                </div>
              </div>
            </div>

            <div>
              <div className="mb-2 flex items-center justify-between gap-2">
                <h3 className="text-[13px] font-semibold">{t("settingsSub.collection.bookmarks.title")}</h3>
                <button
                  type="button"
                  disabled={syncingBookmarks}
                  onClick={onSyncBookmarksClick}
                  onContextMenu={onSyncBookmarksContextMenu}
                  title={t("settingsSub.collection.bookmarks.syncTooltip")}
                  className="btn-base btn-secondary btn-sm"
                >
                  <Bookmark size={12} />
                  <span>
                    {syncingBookmarks
                      ? t("settingsSub.collection.bookmarks.syncing")
                      : t("settingsSub.collection.bookmarks.sync")}
                  </span>
                </button>
              </div>
              <div className="space-y-1.5">
                {settings.bookmark_platforms.map((p, idx) => {
                  const scopeHint =
                    p.platform === "weibo"
                      ? t("settingsSub.collection.bookmarks.scopeWeibo")
                      : p.platform === "twitter"
                        ? t("settingsSub.collection.bookmarks.scopeTwitter")
                        : p.platform === "zhihu"
                          ? t("settingsSub.collection.bookmarks.scopeZhihu")
                          : p.platform === "reddit"
                            ? t("settingsSub.collection.bookmarks.scopeReddit")
                            : "";
                  const stat = settings.bookmark_platform_stats?.find(
                    (s) => s.platform === p.platform
                  );
                  const fetchedCount = stat?.fetched_count ?? 0;
                  const remoteTotal = stat?.remote_total ?? null;
                  return (
                    <label
                      key={p.platform}
                      className="flex items-center justify-between gap-2 rounded-[5px] border px-3 py-1.5 text-[12.5px]"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <input
                          type="checkbox"
                          checked={p.enabled}
                          onChange={(e) => {
                            const next = [...settings.bookmark_platforms];
                            next[idx] = { ...p, enabled: e.target.checked };
                            void onCommitSettings({ ...settings, bookmark_platforms: next });
                          }}
                        />
                        <span className="font-medium">{formatPlatformName(p.platform, t)}</span>
                        {scopeHint && (
                          <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                            {scopeHint}
                          </span>
                        )}
                      </span>
                      <span
                        className="shrink-0 text-[11.5px] tabular-nums"
                        style={{ color: "var(--ink-secondary)" }}
                        title={t("settingsSub.collection.bookmarks.cachedTitle", {
                          fetched: formatNumber(fetchedCount),
                          total:
                            remoteTotal !== null
                              ? formatNumber(remoteTotal)
                              : t("settingsSub.collection.bookmarks.remoteUnknown"),
                        })}
                      >
                        {t("settingsSub.collection.bookmarks.cachedBadge", {
                          fetched: formatNumber(fetchedCount),
                          total: remoteTotal !== null ? formatNumber(remoteTotal) : "—",
                        })}
                      </span>
                    </label>
                  );
                })}
              </div>

              <div
                className="mt-3 space-y-1.5 rounded-[5px] border p-3"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <label className="flex items-center justify-between text-[12.5px]">
                  <span>{t("settingsSub.collection.bookmarks.maxLabel")}</span>
                  <input
                    type="number"
                    min={1}
                    max={500}
                    value={settings.max_bookmarks_per_platform}
                    onChange={(e) => {
                      const v = Math.max(1, Math.min(500, Number(e.target.value) || 1));
                      onScheduleSettingsSave({ ...settings, max_bookmarks_per_platform: v });
                    }}
                    onBlur={onFlushSettingsSave}
                    onKeyDown={handleNumberKeyDown}
                    className="input-desktop w-[84px] text-right tabular-nums"
                  />
                </label>
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.collection.bookmarks.maxHint")}
                </div>
              </div>
            </div>
          </section>

          <section
            id="chrome-bridge-diagnostics"
            className="space-y-4 border-t pt-5"
            style={{ borderColor: "var(--border)" }}
          >
            <div className="flex items-center justify-between">
              <div>
                <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.chrome.title")}</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.chrome.subtitle")}
                </p>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={checkingChrome}
                  onClick={onRefreshChrome}
                  className="btn-base btn-secondary"
                >
                  <RefreshCw size={12} className={checkingChrome ? "animate-spin" : ""} />
                  <span>
                    {checkingChrome
                      ? t("settingsSub.collection.chrome.checking")
                      : t("settingsSub.collection.chrome.recheck")}
                  </span>
                </button>
              </div>
            </div>

            <div
              className="flex flex-wrap items-center justify-between gap-3 rounded-[6px] border px-4 py-3"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
            >
              <div className="flex flex-wrap items-center gap-2 text-[12.5px]">
                <span className="font-semibold">
                  {chromeDiag?.diting_running
                    ? `Diting v${chromeDiag.diting_version ?? "unknown"}`
                    : status?.diting_running
                      ? `Diting v${status.diting_version ?? "unknown"}`
                      : t("settingsSub.collection.chrome.ditingStopped")}
                </span>
                {(() => {
                  const src = chromeDiag?.diting_source ?? status?.diting_source ?? null;
                  if (!src) return null;
                  return (
                    <span
                      className="rounded-[4px] border px-1.5 py-0.5 text-[11px] font-medium"
                      style={{
                        borderColor: "var(--border)",
                        backgroundColor: "var(--bg-surface)",
                        color: "var(--ink-secondary)",
                      }}
                    >
                      {getDitingSourceLabel(src, t)}
                    </span>
                  );
                })()}
                <span className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {(chromeDiag?.extension_connected ?? status?.extension_connected)
                    ? t("settingsSub.collection.chrome.extConnected")
                    : t("settingsSub.collection.chrome.extDisconnected")}
                </span>
                {!(chromeDiag?.extension_connected ?? status?.extension_connected) && (
                  <button
                    type="button"
                    onClick={() => void handleOpenExtensionStore()}
                    className="btn-base btn-ghost btn-sm inline-flex items-center gap-1 px-1.5 text-[11.5px]"
                    style={{ color: "var(--accent)" }}
                  >
                    <ExternalLink size={11} />
                    <span>{t("settingsSub.collection.chrome.installExt")}</span>
                  </button>
                )}
              </div>

              <div className="flex items-center gap-3">
                <label className="flex items-center gap-1.5 text-[12px]">
                  <input
                    type="checkbox"
                    checked={settings.diting_auto_update}
                    onChange={(e) =>
                      void onCommitSettings({ ...settings, diting_auto_update: e.target.checked })
                    }
                  />
                  <span>{t("settingsSub.collection.chrome.autoUpdateDiting")}</span>
                </label>
                <button
                  type="button"
                  disabled={checkingDitingUpdate}
                  onClick={onCheckDitingUpdate}
                  className="btn-base btn-secondary btn-sm"
                >
                  <RefreshCw size={11} className={checkingDitingUpdate ? "animate-spin" : ""} />
                  <span>
                    {checkingDitingUpdate
                      ? t("settingsSub.collection.chrome.checkingUpdate")
                      : t("settingsSub.collection.chrome.checkUpdate")}
                  </span>
                </button>
              </div>
            </div>

            {checkingChrome && !chromeDiag && (
              <div
                className="rounded-[6px] border px-4 py-3 text-[12.5px]"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)", color: "var(--ink-muted)" }}
              >
                {t("settingsSub.collection.chrome.detecting")}
              </div>
            )}

            {chromeDiag && (() => {
              const diagHealthy = chromeDiag.connected || chromeDiag.diting_running;
              return (
                <>
                  <div
                    className="flex items-center justify-between rounded-[6px] border px-4 py-3"
                    style={{
                      borderColor: diagHealthy ? "var(--success)" : "var(--danger)",
                      backgroundColor: diagHealthy ? "var(--success-soft)" : "var(--danger-soft)",
                    }}
                  >
                    <div className="flex items-center gap-2 text-[13px] font-medium">
                      <Chrome size={15} />
                      <span>
                        {chromeDiag.diting_running
                          ? chromeDiag.extension_connected
                            ? t("settingsSub.collection.chrome.banner.ditingWithExt", {
                                version: chromeDiag.extension_version ?? "unknown",
                              })
                            : t("settingsSub.collection.chrome.banner.ditingNoExt")
                          : chromeDiag.connected
                            ? t("settingsSub.collection.chrome.banner.chromeOnly", {
                                endpoint: chromeDiag.endpoint,
                                version: chromeDiag.extension_version ?? "unknown",
                              })
                            : t("settingsSub.collection.chrome.banner.offline", {
                                endpoint: chromeDiag.endpoint,
                              })}
                      </span>
                    </div>
                  </div>

                  <div className="space-y-2">
                    {chromeDiag.platforms.map((p) => (
                      <div
                        key={p.platform}
                        className="flex items-center justify-between rounded-[6px] border px-3.5 py-2.5"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                      >
                        <div className="flex items-center gap-2.5">
                          {p.logged_in ? (
                            <CheckCircle2 size={15} style={{ color: "var(--success)" }} />
                          ) : (
                            <XCircle size={15} style={{ color: "var(--danger)" }} />
                          )}
                          <div>
                            <div className="text-[13px] font-semibold">
                              {formatPlatformName(p.platform, t)}
                            </div>
                            <div className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                              {p.account_hint ? `${p.account_hint} · ` : ""}
                              {formatLoginStatusMessage(p.message, t)}
                            </div>
                          </div>
                        </div>

                        <button
                          type="button"
                          onClick={() => onPlatformLogin(p.platform)}
                          className={`btn-base btn-sm ${p.logged_in ? "btn-secondary" : "btn-primary"}`}
                        >
                          {p.logged_in
                            ? t("settingsSub.collection.chrome.refreshSession")
                            : t("settingsSub.collection.chrome.login")}
                        </button>
                      </div>
                    ))}
                  </div>
                </>
              );
            })()}
          </section>
        </>
      )}

      {/* Progress */}
      {activeTab === "progress" && (
        <div className="space-y-5">
          {/* Interest generation / cold start */}
          <section
            className="space-y-3 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.interest.title")}</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.interest.subtitle")}
                </p>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={isInterestRunning || clearingProfileWiki || switchingDir || !settings}
                  onClick={onColdStartClick}
                  onContextMenu={onColdStartContextMenu}
                  title={t("settingsSub.collection.interest.coldStartTooltip")}
                  className="btn-base btn-primary btn-sm"
                >
                  <Play size={12} className={isInterestRunning ? "animate-pulse" : ""} />
                  <span>
                    {isInterestRunning
                      ? t("settingsSub.collection.interest.running")
                      : t("settingsSub.collection.interest.start")}
                  </span>
                </button>
                {isInterestRunning && (
                  <button
                    type="button"
                    disabled={cancellingTask === "cold_start"}
                    onClick={() => onCancelTask("cold_start")}
                    title={t("settingsSub.collection.action.cancelRun")}
                    aria-label={t("settingsSub.collection.action.cancelRun")}
                    className="btn-base btn-secondary btn-sm px-2"
                    style={{ borderColor: "var(--danger)", color: "var(--danger)" }}
                  >
                    <Square size={12} />
                  </button>
                )}
                <button
                  type="button"
                  disabled={anyCollectionRunning || clearingProfileWiki || switchingDir}
                  onClick={() => onRequestReset("clear_profile_wiki")}
                  title={t("settingsSub.collection.interest.clearTooltip")}
                  className="btn-base btn-secondary btn-sm"
                >
                  <Trash2 size={12} />
                  <span>
                    {clearingProfileWiki
                      ? t("settingsSub.collection.status.clearing")
                      : t("settingsSub.collection.interest.clear")}
                  </span>
                </button>
              </div>
            </div>

            {(() => {
              const interestRunning = Boolean(status?.interest_gen_running);
              const interestQueued = status?.interest_gen_queued ?? 0;
              const interestFailed = liveInterestProgress?.kind === "failed";
              const interestCancelled =
                !interestRunning && liveInterestProgress?.kind === "cancelled";
              const interestCompleted =
                !interestRunning &&
                !interestCancelled &&
                (liveInterestProgress?.kind === "completed" || Boolean(status?.interests_ready));
              const stageIdx = INTEREST_PIPELINE_STAGES.findIndex(
                (s) => s.id === liveInterestProgress?.stage
              );
              const pct = (() => {
                if (interestFailed || interestCancelled) return 0;
                if (!interestRunning && liveInterestProgress?.kind === "completed") return 100;
                if (stageIdx >= 0) {
                  const subRatio =
                    liveInterestProgress && liveInterestProgress.total > 0
                      ? Math.min(1, liveInterestProgress.completed / liveInterestProgress.total)
                      : 0;
                  return Math.min(
                    99,
                    Math.round(((stageIdx + subRatio) / INTEREST_PIPELINE_STAGES.length) * 100)
                  );
                }
                if (interestRunning) return 5;
                return status?.interests_ready ? 100 : 0;
              })();
              const stageName =
                (liveInterestProgress?.stage
                  ? getPipelineStageLabel(liveInterestProgress.stage, t)
                  : undefined) ??
                (liveInterestProgress?.stage === "interest_queue"
                  ? t("settingsSub.collection.interest.stageQueue")
                  : interestRunning
                    ? t("settingsSub.collection.interest.stageRunning")
                    : interestFailed
                      ? t("settingsSub.collection.interest.stageFailed")
                      : interestCancelled
                        ? t("settingsSub.collection.logStage.cancelled")
                        : status?.interests_ready
                          ? t("settingsSub.collection.interest.stageReady")
                          : t("settingsSub.collection.interest.stagePending"));
              const rawDetailText = liveInterestProgress?.detail ?? status?.interest_gen_stage;
              const detailText = rawDetailText
                ? localizeBackendMessage(rawDetailText, t)
                : status?.interests_ready
                  ? t("settingsSub.collection.interest.detailReady")
                  : t("settingsSub.collection.interest.detailPending");
              const seenInterestStages = new Set(
                syncLogs
                  .filter(
                    (l) =>
                      l.category === "interest_gen" ||
                      l.job_id === "interest_gen" ||
                      INTEREST_PIPELINE_STAGES.some((s) => s.id === l.stage)
                  )
                  .map((l) => l.stage)
              );
              const activeInterestStage = interestRunning ? liveInterestProgress?.stage : null;
              return (
                <div className="space-y-3">
                  <div className="flex items-center justify-between gap-2 text-[12px]">
                    <div className="flex min-w-0 items-center gap-2">
                      <span
                        className="inline-block h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: interestFailed
                            ? "var(--danger)"
                            : interestRunning
                              ? "var(--accent)"
                              : interestCompleted
                                ? "var(--success)"
                                : "var(--warning)",
                        }}
                      />
                      <span className="shrink-0 font-medium">{stageName}</span>
                      {interestQueued > 0 && (
                        <span
                          className="shrink-0 rounded-[4px] border px-1.5 py-0.2 text-[10.5px]"
                          style={{
                            borderColor: "var(--accent)",
                            backgroundColor: "var(--accent-soft)",
                            color: "var(--accent)",
                          }}
                        >
                          {t("settingsSub.collection.interest.queuedBadge", {
                            count: formatNumber(interestQueued),
                          })}
                        </span>
                      )}
                      {detailText && (
                        <span className="truncate" style={{ color: "var(--ink-secondary)" }}>
                          — {detailText}
                        </span>
                      )}
                    </div>
                    <span className="shrink-0 font-mono text-[11.5px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                      {interestRunning && liveInterestProgress && liveInterestProgress.total > 0
                        ? `${liveInterestProgress.completed}/${liveInterestProgress.total} (${pct}%)`
                        : interestRunning
                          ? `${pct}%`
                          : interestFailed
                            ? t("settingsSub.collection.jobStatus.failed")
                            : interestCancelled
                              ? t("settingsSub.collection.logStage.cancelled")
                              : status?.interests_ready
                                ? t("settingsSub.collection.interest.badgeReady")
                                : t("settingsSub.collection.interest.badgePending")}
                    </span>
                  </div>
                  <div className="h-2 w-full overflow-hidden rounded-full" style={{ backgroundColor: "var(--bg-subtle)" }}>
                    <div
                      className="h-full transition-all duration-200"
                      style={{
                        width: `${pct}%`,
                        backgroundColor: interestFailed
                          ? "var(--danger)"
                          : interestCompleted
                            ? "var(--success)"
                            : "var(--accent)",
                      }}
                    />
                  </div>
                  <div className="flex flex-wrap gap-1.5 pt-1">
                    {INTEREST_PIPELINE_STAGES.map((st) => {
                      const isCurrent = activeInterestStage === st.id;
                      const isSeen = seenInterestStages.has(st.id) || interestCompleted;
                      return (
                        <span
                          key={st.id}
                          className="rounded-[4px] border px-2 py-0.5 text-[11px]"
                          style={{
                            borderColor: isCurrent
                              ? "var(--accent)"
                              : isSeen
                                ? "var(--success)"
                                : "var(--border)",
                            backgroundColor: isCurrent
                              ? "var(--accent-soft)"
                              : isSeen
                                ? "var(--success-soft)"
                                : "var(--bg-surface)",
                            color: isCurrent
                              ? "var(--accent)"
                              : isSeen
                                ? "var(--success)"
                                : "var(--ink-muted)",
                            fontWeight: isCurrent ? 600 : 400,
                          }}
                        >
                          {getPipelineStageLabel(st.id, t) ?? st.label}
                        </span>
                      );
                    })}
                  </div>
                </div>
              );
            })()}
          </section>

          {/* RSS track */}
          <section
            className="space-y-3 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.rssProgress.title")}</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.rssProgress.subtitle")}
                </p>
              </div>
              <div className="flex items-center gap-2">
                {onTriggerRssSync && (
                  <button
                    type="button"
                    disabled={Boolean(isRssSyncing || clearingFetched || clearingProfileWiki || switchingDir)}
                    onClick={onTriggerRssSync}
                    className="btn-base btn-primary btn-sm"
                  >
                    <RefreshCw size={12} className={isRssSyncing ? "animate-spin" : ""} />
                    <span>
                      {isRssSyncing
                        ? t("settingsSub.collection.rssProgress.running")
                        : t("settingsSub.collection.rssProgress.start")}
                    </span>
                  </button>
                )}
                {isRssSyncing && (
                  <button
                    type="button"
                    disabled={cancellingTask === "rss_sync"}
                    onClick={() => onCancelTask("rss_sync")}
                    title={t("settingsSub.collection.action.cancelRun")}
                    aria-label={t("settingsSub.collection.action.cancelRun")}
                    className="btn-base btn-secondary btn-sm px-2"
                    style={{ borderColor: "var(--danger)", color: "var(--danger)" }}
                  >
                    <Square size={12} />
                  </button>
                )}
                <button
                  type="button"
                  disabled={Boolean(isRssSyncing || switchingDir || clearingFetched || clearingProfileWiki)}
                  onClick={() => onRequestReset("fetched_feed")}
                  className="btn-base btn-secondary btn-sm"
                >
                  <Trash2 size={12} />
                  <span>
                    {clearingFetched
                      ? t("settingsSub.collection.status.clearing")
                      : t("settingsSub.collection.progress.clearFetched")}
                  </span>
                </button>
              </div>
            </div>
            {(() => {
              const isFailed = liveProgress?.stage === "failed";
              const isCancelled = !isRssSyncing && liveProgress?.stage === "cancelled";
              const isDone = !isRssSyncing && liveProgress?.stage === BACKEND_SYNC_DONE_STAGE;
              const pct =
                isFailed || isCancelled
                  ? 0
                  : liveProgress && liveProgress.total > 0
                    ? Math.min(100, Math.round((liveProgress.completed / liveProgress.total) * 100))
                    : isRssSyncing
                      ? status?.sync_progress_pct ?? 0
                      : isDone
                        ? 100
                        : 0;
              const stageName = liveProgress?.stage
                ? getLogStageLabel(liveProgress.stage, t)
                : isRssSyncing
                  ? t("settingsSub.collection.rssProgress.starting")
                  : t("settingsSub.collection.status.waiting");
              const seenStages = new Set(
                syncLogs.filter((l) => l.category === "daily_sync").map((l) => l.stage)
              );
              const activeStage = isRssSyncing ? liveProgress?.stage : null;
              return (
                <div className="space-y-3">
                  <div className="flex items-center justify-between text-[12px]">
                    <div className="flex min-w-0 items-center gap-2">
                      <span
                        className="inline-block h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: isFailed
                            ? "var(--danger)"
                            : isCancelled
                              ? "var(--warning)"
                              : isRssSyncing
                                ? "var(--accent)"
                                : isDone
                                  ? "var(--success)"
                                  : "var(--ink-muted)",
                        }}
                      />
                      <span className="shrink-0 font-medium">{stageName}</span>
                      {liveProgress?.detail && (
                        <span className="truncate" style={{ color: "var(--ink-secondary)" }}>
                          — {localizeBackendMessage(liveProgress.detail, t)}
                        </span>
                      )}
                    </div>
                    <span className="shrink-0 font-mono text-[11.5px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                      {isRssSyncing && liveProgress && liveProgress.total > 0
                        ? `${liveProgress.completed}/${liveProgress.total} (${pct}%)`
                        : isRssSyncing
                          ? `${pct}%`
                          : isFailed
                            ? t("settingsSub.collection.jobStatus.failed")
                            : isCancelled
                              ? t("settingsSub.collection.logStage.cancelled")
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
                  <div className="flex flex-wrap gap-1.5 pt-1">
                    {RSS_PIPELINE_STAGES.map((st) => {
                      const isCurrent = activeStage === st.id;
                      const isSeen = seenStages.has(st.id) || isDone;
                      return (
                        <span
                          key={st.id}
                          className="rounded-[4px] border px-2 py-0.5 text-[11px]"
                          style={{
                            borderColor: isCurrent
                              ? "var(--accent)"
                              : isSeen
                                ? "var(--success)"
                                : "var(--border)",
                            backgroundColor: isCurrent
                              ? "var(--accent-soft)"
                              : isSeen
                                ? "var(--success-soft)"
                                : "var(--bg-surface)",
                            color: isCurrent
                              ? "var(--accent)"
                              : isSeen
                                ? "var(--success)"
                                : "var(--ink-muted)",
                            fontWeight: isCurrent ? 600 : 400,
                          }}
                        >
                          {getPipelineStageLabel(st.id, t) ?? st.label}
                        </span>
                      );
                    })}
                  </div>
                </div>
              );
            })()}
          </section>

          {/* Active search track */}
          <section
            className="space-y-3 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.searchProgress.title")}</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsSub.collection.searchProgress.subtitle")}
                </p>
              </div>
              <div className="flex items-center gap-2">
                {onTriggerActiveSearch && (
                  <button
                    type="button"
                    disabled={Boolean(isActiveSearching || clearingActiveSearch || clearingProfileWiki || switchingDir)}
                    onClick={onTriggerActiveSearch}
                    className="btn-base btn-primary btn-sm"
                  >
                    <Search size={12} className={isActiveSearching ? "animate-pulse" : ""} />
                    <span>
                      {isActiveSearching
                        ? t("settingsSub.collection.searchProgress.running")
                        : t("settingsSub.collection.searchProgress.start")}
                    </span>
                  </button>
                )}
                {isActiveSearching && (
                  <button
                    type="button"
                    disabled={cancellingTask === "active_search"}
                    onClick={() => onCancelTask("active_search")}
                    title={t("settingsSub.collection.action.cancelRun")}
                    aria-label={t("settingsSub.collection.action.cancelRun")}
                    className="btn-base btn-secondary btn-sm px-2"
                    style={{ borderColor: "var(--danger)", color: "var(--danger)" }}
                  >
                    <Square size={12} />
                  </button>
                )}
                <button
                  type="button"
                  disabled={Boolean(isActiveSearching || switchingDir || clearingActiveSearch || clearingProfileWiki)}
                  onClick={() => onRequestReset("fetched_active_search")}
                  className="btn-base btn-secondary btn-sm"
                >
                  <Trash2 size={12} />
                  <span>
                    {clearingActiveSearch
                      ? t("settingsSub.collection.status.clearing")
                      : t("settingsSub.collection.progress.clearFetched")}
                  </span>
                </button>
              </div>
            </div>
            {(() => {
              const isFailed = liveActiveSearchProgress?.stage === "failed";
              const isCancelled =
                !isActiveSearching && liveActiveSearchProgress?.stage === "cancelled";
              const isDone =
                !isActiveSearching && liveActiveSearchProgress?.stage === BACKEND_SYNC_DONE_STAGE;
              const pct =
                isFailed || isCancelled
                  ? 0
                  : liveActiveSearchProgress && liveActiveSearchProgress.total > 0
                    ? Math.min(
                        100,
                        Math.round(
                          (liveActiveSearchProgress.completed / liveActiveSearchProgress.total) *
                            100
                        )
                      )
                    : isActiveSearching
                      ? status?.active_search_progress_pct ?? 0
                      : isDone
                        ? 100
                        : 0;
              const stageName = liveActiveSearchProgress?.stage
                ? getLogStageLabel(liveActiveSearchProgress.stage, t)
                : isActiveSearching
                  ? t("settingsSub.collection.searchProgress.starting")
                  : t("settingsSub.collection.status.waiting");
              const seenStages = new Set(
                syncLogs.filter((l) => l.category === "active_search").map((l) => l.stage)
              );
              const activeStage = isActiveSearching ? liveActiveSearchProgress?.stage : null;
              return (
                <div className="space-y-3">
                  <div className="flex items-center justify-between text-[12px]">
                    <div className="flex min-w-0 items-center gap-2">
                      <span
                        className="inline-block h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: isFailed
                            ? "var(--danger)"
                            : isCancelled
                              ? "var(--warning)"
                              : isActiveSearching
                                ? "var(--accent)"
                                : isDone
                                  ? "var(--success)"
                                  : "var(--ink-muted)",
                        }}
                      />
                      <span className="shrink-0 font-medium">{stageName}</span>
                      {liveActiveSearchProgress?.detail && (
                        <span className="truncate" style={{ color: "var(--ink-secondary)" }}>
                          — {localizeBackendMessage(liveActiveSearchProgress.detail, t)}
                        </span>
                      )}
                    </div>
                    <span className="shrink-0 font-mono text-[11.5px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                      {isActiveSearching &&
                      liveActiveSearchProgress &&
                      liveActiveSearchProgress.total > 0
                        ? `${liveActiveSearchProgress.completed}/${liveActiveSearchProgress.total} (${pct}%)`
                        : isActiveSearching
                          ? `${pct}%`
                          : isFailed
                            ? t("settingsSub.collection.jobStatus.failed")
                            : isCancelled
                              ? t("settingsSub.collection.logStage.cancelled")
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
                  <div className="flex flex-wrap gap-1.5 pt-1">
                    {ACTIVE_SEARCH_PIPELINE_STAGES.map((st) => {
                      const isCurrent = activeStage === st.id;
                      const isSeen = seenStages.has(st.id) || isDone;
                      return (
                        <span
                          key={st.id}
                          className="rounded-[4px] border px-2 py-0.5 text-[11px]"
                          style={{
                            borderColor: isCurrent
                              ? "var(--accent)"
                              : isSeen
                                ? "var(--success)"
                                : "var(--border)",
                            backgroundColor: isCurrent
                              ? "var(--accent-soft)"
                              : isSeen
                                ? "var(--success-soft)"
                                : "var(--bg-surface)",
                            color: isCurrent
                              ? "var(--accent)"
                              : isSeen
                                ? "var(--success)"
                                : "var(--ink-muted)",
                            fontWeight: isCurrent ? 600 : 400,
                          }}
                        >
                          {getPipelineStageLabel(st.id, t) ?? st.label}
                        </span>
                      );
                    })}
                  </div>
                </div>
              );
            })()}
          </section>

          {/* Bookmarks track */}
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
                ? getLogStageLabel(liveBookmarkProgress.stage, t)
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

          {/* Content translation queue track */}
          {(() => {
            const phase = translationStatus?.phase ?? "idle";
            const isIdle = phase === "idle";
            const isRunning = phase === "running";
            const isBackoff = phase === "backoff";
            const isPaused = phase === "paused";
            const isDone = phase === "done";
            const showIdleHint = translationIdleHint && (isIdle || isDone);
            const remaining = translationStatus?.remaining ?? {
              active_search: 0,
              rss_pool: 0,
              bookmarks: 0,
              rss_rest: 0,
            };
            const remainingTotal =
              remaining.active_search +
              remaining.rss_pool +
              remaining.bookmarks +
              remaining.rss_rest;
            const total = translationStatus?.total ?? 0;
            const completed = translationStatus?.completed ?? 0;
            const succeeded = translationStatus?.succeeded ?? 0;
            const failed = translationStatus?.failed ?? 0;
            const pct =
              total > 0 ? Math.min(100, Math.round((completed / total) * 100)) : isDone ? 100 : 0;
            const backoffTime = (() => {
              const iso = translationStatus?.backoff_until;
              if (!iso) return null;
              const parsed = new Date(iso);
              if (Number.isNaN(parsed.getTime())) return null;
              return formatDateTime(parsed, {
                hour: "2-digit",
                minute: "2-digit",
                hour12: false,
              });
            })();
            const canPause =
              !translationActionPending && (isRunning || isBackoff || remainingTotal > 0);
            const dotColor = showIdleHint
              ? "var(--success)"
              : isRunning
                ? "var(--accent)"
                : isBackoff
                  ? "var(--warning)"
                  : isDone
                    ? "var(--success)"
                    : "var(--ink-muted)";
            const barColor = showIdleHint
              ? "var(--success)"
              : isBackoff
                ? "var(--warning)"
                : isDone
                  ? "var(--success)"
                  : isPaused
                    ? "var(--ink-muted)"
                    : "var(--accent)";
            const badgeText = showIdleHint
              ? t("settingsSub.collection.logStage.tqIdle")
              : isRunning
                ? t("settingsSub.collection.translation.runningBadge")
                : isBackoff
                  ? backoffTime
                    ? t("settingsSub.collection.translation.backoffWithTime", { time: backoffTime })
                    : t("settingsSub.collection.translation.backoff")
                  : isPaused
                    ? t("settingsSub.collection.logStage.cancelled")
                    : isDone
                      ? t("settingsSub.collection.translation.doneSummary", {
                          succeeded: formatNumber(succeeded),
                          failed: formatNumber(failed),
                        })
                      : t("settingsSub.collection.status.idle");
            const counterText =
              total > 0
                ? `${completed}/${total} (${pct}%)`
                : showIdleHint
                  ? t("settingsSub.collection.logStage.tqIdle")
                  : isDone
                    ? t("settingsSub.collection.jobStatus.succeeded")
                    : isBackoff
                      ? t("settingsSub.collection.translation.backoff")
                      : isPaused
                        ? t("settingsSub.collection.logStage.cancelled")
                        : t("settingsSub.collection.status.idle");
            return (
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.translation.title")}</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      {t("settingsSub.collection.translation.subtitle")}
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={Boolean(
                        isRunning ||
                          translationActionPending ||
                          switchingDir ||
                          !onTriggerTranslation
                      )}
                      onClick={onTriggerTranslation}
                      className="btn-base btn-primary btn-sm"
                    >
                      <Play size={12} className={isRunning ? "animate-pulse" : ""} />
                      <span>
                        {isRunning
                          ? t("settingsSub.collection.translation.running")
                          : t("settingsSub.collection.translation.start")}
                      </span>
                    </button>
                    <button
                      type="button"
                      disabled={Boolean(!canPause || !onPauseTranslation)}
                      onClick={onPauseTranslation}
                      className="btn-base btn-secondary btn-sm"
                      style={
                        canPause
                          ? { borderColor: "var(--danger)", color: "var(--danger)" }
                          : undefined
                      }
                    >
                      <Square size={12} />
                      <span>{t("settingsSub.collection.translation.pause")}</span>
                    </button>
                  </div>
                </div>
                <div className="space-y-3">
                  <div className="flex items-center justify-between gap-2 text-[12px]">
                    <div className="flex min-w-0 items-center gap-2">
                      <span
                        className="inline-block h-2 w-2 shrink-0 rounded-full"
                        style={{ backgroundColor: dotColor }}
                      />
                      <span className="shrink-0 font-medium">{badgeText}</span>
                    </div>
                    <span
                      className="shrink-0 font-mono text-[11.5px] tabular-nums"
                      style={{ color: "var(--ink-secondary)" }}
                    >
                      {counterText}
                    </span>
                  </div>
                  <div
                    className="h-2 w-full overflow-hidden rounded-full"
                    style={{ backgroundColor: "var(--bg-subtle)" }}
                  >
                    <div
                      className="h-full transition-all duration-200"
                      style={{ width: `${pct}%`, backgroundColor: barColor }}
                    />
                  </div>
                  {isRunning &&
                    (translationStatus?.active_tier || translationStatus?.current_title) && (
                      <div
                        className="truncate text-[12px]"
                        style={{ color: "var(--ink-secondary)" }}
                      >
                        {translationStatus.active_tier && (
                          <span className="mr-1.5 font-medium" style={{ color: "var(--ink)" }}>
                            [{getTranslationTierLabel(translationStatus.active_tier, t)}]
                          </span>
                        )}
                        <span>{translationStatus.current_title ?? ""}</span>
                      </div>
                    )}
                  <div
                    className="text-[11.5px] tabular-nums"
                    style={{ color: "var(--ink-secondary)" }}
                  >
                    {t("settingsSub.collection.translation.remaining", {
                      activeSearch: formatNumber(remaining.active_search),
                      rssPool: formatNumber(remaining.rss_pool),
                      bookmarks: formatNumber(remaining.bookmarks),
                      rssRest: formatNumber(remaining.rss_rest),
                    })}
                  </div>
                </div>
              </section>
            );
          })()}

          {/* Live streaming logs */}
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
                        const stageLabel = getLogStageLabel(entry.stage, t);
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
        </div>
      )}

      {/* Schedule & Job Logs */}
      {activeTab === "schedule" && (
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
      )}

      {/* RSS Feed Delete Confirmation Modal */}
      {pendingDeleteFeed && (
        <Modal
          labelledBy="delete-rss-feed-modal-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (!deletingFeed) setPendingDeleteFeed(null);
          }}
        >
          <div
            className="w-full max-w-[440px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <div className="mb-2 flex items-center gap-2">
              <AlertTriangle size={16} style={{ color: "var(--warning)" }} />
              <h2 id="delete-rss-feed-modal-title" className="text-[14px] font-semibold">
                {t("settingsSub.collection.deleteFeed.title")}
              </h2>
            </div>
            <p className="mb-2 text-[12.5px]" style={{ color: "var(--ink-secondary)" }}>
              {t("settingsSub.collection.deleteFeed.confirmBefore")}
              <strong style={{ color: "var(--ink)" }}>{pendingDeleteFeed.title}</strong>
              {t("settingsSub.collection.deleteFeed.confirmAfter")}
            </p>
            <div
              className="selectable mb-4 truncate rounded-[5px] border px-2.5 py-1.5 font-mono text-[11.5px]"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-canvas)",
                color: "var(--ink-muted)",
              }}
              title={pendingDeleteFeed.xml_url}
            >
              {pendingDeleteFeed.xml_url}
            </div>
            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={deletingFeed}
                onClick={() => setPendingDeleteFeed(null)}
                className="btn-base btn-secondary btn-sm"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={deletingFeed}
                onClick={() => void handleConfirmDeleteFeed()}
                className="btn-base btn-danger btn-sm"
              >
                {deletingFeed
                  ? t("settingsSub.collection.deleteFeed.deleting")
                  : t("settingsSub.collection.deleteFeed.confirm")}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
