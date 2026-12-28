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
  formatBackoffUntilTime,
  INTEREST_PIPELINE_STAGES,
  LOG_STAGE_LABELS,
  resolveSyncLogCategory,
  RSS_PIPELINE_STAGES,
  type SyncLogCategory,
  TRANSLATION_TIER_LABELS,
} from "./settingsState";

const OPENCLI_EXTENSION_STORE_URL =
  "https://chromewebstore.google.com/detail/opencli/ildkmabpimmkaediidaifkhjpohdnifk";

const DITING_SOURCE_LABELS: Record<string, string> = {
  env_override: "环境变量",
  auto_updated: "自动更新",
  bundled: "内置",
  path: "PATH",
};

const SCHEDULE_INTERVAL_OPTIONS = [
  { value: 0, label: "仅手动" },
  { value: 30, label: "每 30 分钟" },
  { value: 60, label: "每 1 小时" },
  { value: 120, label: "每 2 小时" },
  { value: 240, label: "每 4 小时" },
  { value: 360, label: "每 6 小时" },
  { value: 720, label: "每 12 小时" },
  { value: 1440, label: "每 24 小时" },
] as const;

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

const PLATFORM_DISPLAY_NAMES: Record<string, string> = {
  twitter: "Twitter / X",
  zhihu: "知乎",
  weibo: "微博",
  reddit: "Reddit",
  hn: "Hacker News",
  arxiv: "arXiv",
  youtube: "YouTube",
};

function formatPlatformName(platform: string): string {
  return PLATFORM_DISPLAY_NAMES[platform.toLowerCase()] ?? platform.toUpperCase();
}

function formatLoginStatusMessage(message: string): string {
  if (message === "logged_in") return "会话有效（已登录）";
  if (message === "not_logged_in") return "未登录";
  return message;
}

const JOB_KIND_ZH: Record<string, string> = {
  daily_sync: "每日推荐同步",
  rss_sync: "RSS 同步",
  bookmark_sync: "社媒收藏同步",
  active_search: "主动搜索",
  cold_start: "冷启动关注点",
  persona_evolve: "兴趣画像演化",
  content_translation: "后台内容翻译",
};

const JOB_STATUS_ZH: Record<string, string> = {
  succeeded: "已完成",
  failed: "失败",
  running: "运行中",
  cancelled: "已取消",
};

function formatJobStatsSummary(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "—";
  if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
    try {
      const obj = JSON.parse(trimmed) as Record<string, unknown>;
      const parts: string[] = [];
      if (typeof obj.trigger === "string") {
        const triggerMap: Record<string, string> = {
          scheduled: "定时触发",
          manual: "手动触发",
          startup: "启动补抓",
          catch_up: "启动补抓",
        };
        parts.push(triggerMap[obj.trigger] ?? obj.trigger);
      }
      if (typeof obj.rss_fetched === "number") parts.push(`RSS 抓取 ${obj.rss_fetched}`);
      if (typeof obj.search_fetched === "number") parts.push(`主动搜索 ${obj.search_fetched}`);
      if (typeof obj.bookmarks_fetched === "number") parts.push(`收藏同步 ${obj.bookmarks_fetched}`);
      if (typeof obj.fetched_count === "number") parts.push(`新增抓取 ${obj.fetched_count}`);
      if (typeof obj.total_bookmarks === "number") parts.push(`累计收藏 ${obj.total_bookmarks}`);
      if (typeof obj.selected_count === "number") parts.push(`入选推荐 ${obj.selected_count}`);
      if (typeof obj.new_items === "number") parts.push(`新条目 ${obj.new_items}`);
      if (typeof obj.deduped_count === "number") parts.push(`去重 ${obj.deduped_count}`);
      if (typeof obj.stage === "string" && obj.stage) parts.push(`阶段 ${obj.stage}`);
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
  return trimmed;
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
          successMessage: `已删除订阅源：${target.title}`,
          errorMessage: "删除订阅源失败",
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
      onNotify(`打开 Chrome 扩展商店失败：${String(err)}`);
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label="采集源、进度与调度子页签">
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "sources"}
            onClick={() => onTabChange("sources")}
            className="segmented-item"
          >
            采集配置
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "progress"}
            onClick={() => onTabChange("progress")}
            className="segmented-item"
          >
            采集进度
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "schedule"}
            onClick={() => onTabChange("schedule")}
            className="segmented-item"
          >
            调度与日志
          </button>
        </div>
      </div>

      {/* Sources */}
      {activeTab === "sources" && !settings && (
        <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingSettings ? "正在读取订阅源与采集配置…" : "暂未读取到配置"}
        </div>
      )}
      {activeTab === "sources" && settings && (
        <>
          <section className="space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="text-[14px] font-semibold">RSS 订阅源与 OPML 导入</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {`共 ${settings.rss_feeds.length} 个订阅源（已启用 ${settings.rss_feeds.filter((f) => f.enabled).length} 个）。`}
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
                      placeholder="筛选订阅源…"
                      aria-label="筛选 RSS 订阅源"
                      className="input-desktop w-[184px] text-[12px]"
                      style={{ height: "26px" }}
                    />
                  </div>
                )}
                <label className="btn-base btn-secondary">
                  <Upload size={12} />
                  <span>导入 OPML 文件</span>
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
                      <span>订阅源与站点</span>
                      <span className="pr-7">内容分类路由</span>
                    </div>
                  )}
                  <div className="max-h-[300px] overflow-auto">
                  {visibleFeeds.length === 0 ? (
                    <div className="px-3 py-4 text-center text-[12px]" style={{ color: "var(--ink-muted)" }}>
                      {q ? "未找到匹配的订阅源。" : "暂无 RSS 订阅源，可点击右上角导入 OPML 文件。"}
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
                              aria-label={`${feed.title} 的内容分类路由`}
                              title="指定此订阅源归属的内容分类，默认由 AI 自动匹配"
                              value={currentRoute}
                              onChange={(e) => {
                                const next = [...settings.rss_feeds];
                                next[idx] = { ...feed, profile_route: e.target.value || null };
                                void onCommitSettings({ ...settings, rss_feeds: next });
                              }}
                              className="input-desktop h-[22px] w-[124px] py-0 text-[11.5px]"
                            >
                              <option value="">自动匹配</option>
                              {isDisabledRoute && currentProfile && (
                                <option value={currentProfile.id} disabled>
                                  {currentProfile.display_name || currentProfile.name}（已停用）
                                </option>
                              )}
                              {enabledProfiles.map((p) => (
                                <option key={p.id} value={p.id}>
                                  {p.display_name || p.name}
                                </option>
                              ))}
                            </select>
                            <button
                              type="button"
                              onClick={() => setPendingDeleteFeed(feed)}
                              className="btn-base btn-ghost btn-sm px-1 opacity-45 transition-opacity group-hover:opacity-100 focus:opacity-100"
                              title="删除此订阅源"
                              aria-label="删除订阅源"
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
                        展开剩余 {hiddenCount} 个订阅源（共 {indexed.length} 个）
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
                        收起列表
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
                <h3 className="text-[13px] font-semibold">6 平台主动搜索开关</h3>
                <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  右侧指定内容分类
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
                        <span className="font-medium">{formatPlatformName(p.platform)}</span>
                      </label>
                      <select
                        aria-label={`${p.platform} 的内容分类路由`}
                        title="指定此平台归属的内容分类，默认自动匹配"
                        value={currentRoute}
                        onChange={(e) => {
                          const next = [...settings.active_search_platforms];
                          next[idx] = { ...p, profile_route: e.target.value || null };
                          void onCommitSettings({ ...settings, active_search_platforms: next });
                        }}
                        className="input-desktop h-[22px] w-[124px] shrink-0 py-0 text-[11.5px]"
                      >
                        <option value="">自动匹配</option>
                        {isDisabledRoute && currentProfile && (
                          <option value={currentProfile.id} disabled>
                            {currentProfile.display_name || currentProfile.name}（已停用）
                          </option>
                        )}
                        {enabledProfiles.map((cp) => (
                          <option key={cp.id} value={cp.id}>
                            {cp.display_name || cp.name}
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
                  <span>每平台每小时搜索次数上限（默认 15）</span>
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
                      次/时
                    </span>
                  </div>
                </label>
                <label className="flex items-center justify-between gap-2 text-[12.5px]">
                  <span>同平台搜索间隔（默认 2 分钟）</span>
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
                      分钟
                    </span>
                  </div>
                </label>
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  单平台达到每小时搜索上限后，将等待至下个小时再继续搜索。
                </div>
              </div>
            </div>

            <div>
              <div className="mb-2 flex items-center justify-between gap-2">
                <h3 className="text-[13px] font-semibold">4 平台外部收藏同步</h3>
                <button
                  type="button"
                  disabled={syncingBookmarks}
                  onClick={onSyncBookmarksClick}
                  onContextMenu={onSyncBookmarksContextMenu}
                  title="按住 Ctrl 点击可清空已抓取收藏并重新抓取"
                  className="btn-base btn-secondary btn-sm"
                >
                  <Bookmark size={12} />
                  <span>{syncingBookmarks ? "抓取中…" : "抓取社媒收藏"}</span>
                </button>
              </div>
              <div className="space-y-1.5">
                {settings.bookmark_platforms.map((p, idx) => {
                  const scopeHint =
                    p.platform === "weibo"
                      ? "收藏 + 点赞"
                      : p.platform === "twitter"
                        ? "书签 + 喜欢"
                        : p.platform === "zhihu"
                          ? "全部收藏夹"
                          : p.platform === "reddit"
                            ? "已保存帖子"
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
                        <span className="font-medium">{formatPlatformName(p.platform)}</span>
                        {scopeHint && (
                          <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                            {scopeHint}
                          </span>
                        )}
                      </span>
                      <span
                        className="shrink-0 text-[11.5px] tabular-nums"
                        style={{ color: "var(--ink-secondary)" }}
                        title={`历史已缓存 ${fetchedCount} 条 / 平台收藏总数 ${remoteTotal ?? "尚未获取"}（单次同步拉取上限受下方配置约束，历史记录会保留）`}
                      >
                        已存 {fetchedCount} / {remoteTotal ?? "—"}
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
                  <span>单次同步拉取上限（≤ 500）</span>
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
                  每次增量抓取最多拉取该上限条数；历史已保存记录会累计保留。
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
                <h2 className="text-[14px] font-semibold">浏览器引擎（Diting / Chrome 19825）实时诊断</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  默认使用内置 Diting 引擎执行只读检索，登录态或风控场景按需回退到本地 Chrome 扩展桥。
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
                  <span>{checkingChrome ? "检测中…" : "重新检测"}</span>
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
                      : "Diting 未运行"}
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
                      {DITING_SOURCE_LABELS[src] ?? src}
                    </span>
                  );
                })()}
                <span className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  · Chrome 扩展：
                  {(chromeDiag?.extension_connected ?? status?.extension_connected)
                    ? "已连接"
                    : "未连接，按需回退"}
                </span>
                {!(chromeDiag?.extension_connected ?? status?.extension_connected) && (
                  <button
                    type="button"
                    onClick={() => void handleOpenExtensionStore()}
                    className="btn-base btn-ghost btn-sm inline-flex items-center gap-1 px-1.5 text-[11.5px]"
                    style={{ color: "var(--accent)" }}
                  >
                    <ExternalLink size={11} />
                    <span>安装 OpenCLI 扩展</span>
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
                  <span>自动更新 Diting</span>
                </label>
                <button
                  type="button"
                  disabled={checkingDitingUpdate}
                  onClick={onCheckDitingUpdate}
                  className="btn-base btn-secondary btn-sm"
                >
                  <RefreshCw size={11} className={checkingDitingUpdate ? "animate-spin" : ""} />
                  <span>{checkingDitingUpdate ? "检查中…" : "检查更新"}</span>
                </button>
              </div>
            </div>

            {checkingChrome && !chromeDiag && (
              <div
                className="rounded-[6px] border px-4 py-3 text-[12.5px]"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)", color: "var(--ink-muted)" }}
              >
                正在检测浏览器引擎（Diting 与本地 Chrome 扩展桥 127.0.0.1:19825）及平台登录态…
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
                          ? `Diting L1 就绪 · Chrome 扩展${
                              chromeDiag.extension_connected
                                ? `已连接（v${chromeDiag.extension_version ?? "unknown"}）`
                                : "未连接（按需回退）"
                            }`
                          : chromeDiag.connected
                            ? `已连接本地 Chrome 桥（${chromeDiag.endpoint} · 扩展 v${chromeDiag.extension_version ?? "unknown"}）`
                            : `浏览器引擎离线（未检测到 Diting 与 Chrome 扩展桥 ${chromeDiag.endpoint}）`}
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
                              {formatPlatformName(p.platform)}
                            </div>
                            <div className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                              {p.account_hint ? `${p.account_hint} · ` : ""}
                              {formatLoginStatusMessage(p.message)}
                            </div>
                          </div>
                        </div>

                        <button
                          type="button"
                          onClick={() => onPlatformLogin(p.platform)}
                          className={`btn-base btn-sm ${p.logged_in ? "btn-secondary" : "btn-primary"}`}
                        >
                          {p.logged_in ? "刷新会话" : "一键登录"}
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
                <h2 className="text-[14px] font-semibold">关注点生成进度（排他单例）</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  展示本地文档扫描、社媒收藏聚类、P01 分批提取、P02 归约、初始 Wiki 演化与导入 RSS 源自动分类的实时进度与排队状态。
                </p>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={isInterestRunning || clearingProfileWiki || switchingDir || !settings}
                  onClick={onColdStartClick}
                  onContextMenu={onColdStartContextMenu}
                  title="按住 Ctrl 点击可清空已抓取内容并重新冷启动"
                  className="btn-base btn-primary btn-sm"
                >
                  <Play size={12} className={isInterestRunning ? "animate-pulse" : ""} />
                  <span>{isInterestRunning ? "冷启动/生成中…" : "执行分阶段认知冷启动"}</span>
                </button>
                {isInterestRunning && (
                  <button
                    type="button"
                    disabled={cancellingTask === "cold_start"}
                    onClick={() => onCancelTask("cold_start")}
                    title="中断执行"
                    aria-label="中断执行"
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
                  title="清除自动生成的兴趣方向、用户立场与个人知识库（保留自定义关键词与本地/上传原文档）"
                  className="btn-base btn-secondary btn-sm"
                >
                  <Trash2 size={12} />
                  <span>{clearingProfileWiki ? "清除中…" : "清除"}</span>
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
                INTEREST_PIPELINE_STAGES.find((s) => s.id === liveInterestProgress?.stage)?.label ??
                (liveInterestProgress?.stage === "interest_queue"
                  ? "排队等待更新"
                  : interestRunning
                    ? "正在生成关注点"
                    : interestFailed
                      ? "关注点生成失败"
                      : interestCancelled
                        ? "已中断"
                        : status?.interests_ready
                          ? "关注点已就绪"
                          : "待生成关注点");
              const detailText =
                liveInterestProgress?.detail ??
                status?.interest_gen_stage ??
                (status?.interests_ready
                  ? "关注点已生成，可直接触发采集或等待定时任务"
                  : "选择本地文档目录、上传写作内容或抓取社媒收藏后将自动启动生成");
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
                          排队 +{interestQueued}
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
                            ? "失败"
                            : interestCancelled
                              ? "已中断"
                              : status?.interests_ready
                                ? "已就绪"
                                : "待触发"}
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
                          {st.label}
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
                <h2 className="text-[14px] font-semibold">RSS 每日采集与推荐进度（独立线程）</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  独立拉取 RSS 订阅源并执行三层去重、向量初筛、理解与评分、粗排/精排、入选池筛选与深度分析。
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
                    <span>{isRssSyncing ? "RSS 采集中…" : "立即抓取 RSS"}</span>
                  </button>
                )}
                {isRssSyncing && (
                  <button
                    type="button"
                    disabled={cancellingTask === "rss_sync"}
                    onClick={() => onCancelTask("rss_sync")}
                    title="中断执行"
                    aria-label="中断执行"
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
                  <span>{clearingFetched ? "清除中…" : "清除抓取"}</span>
                </button>
              </div>
            </div>
            {(() => {
              const isFailed = liveProgress?.stage === "failed";
              const isCancelled = !isRssSyncing && liveProgress?.stage === "cancelled";
              const isDone = !isRssSyncing && liveProgress?.stage === "同步完成";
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
              const stageName =
                RSS_PIPELINE_STAGES.find((s) => s.id === liveProgress?.stage)?.label ??
                LOG_STAGE_LABELS[liveProgress?.stage ?? ""] ??
                liveProgress?.stage ??
                (isRssSyncing ? "正在启动 RSS 采集" : "等待开始");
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
                          — {liveProgress.detail}
                        </span>
                      )}
                    </div>
                    <span className="shrink-0 font-mono text-[11.5px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                      {isRssSyncing && liveProgress && liveProgress.total > 0
                        ? `${liveProgress.completed}/${liveProgress.total} (${pct}%)`
                        : isRssSyncing
                          ? `${pct}%`
                          : isFailed
                            ? "失败"
                            : isCancelled
                              ? "已中断"
                              : isDone
                                ? "已完成"
                                : "空闲"}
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
                          {st.label}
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
                <h2 className="text-[14px] font-semibold">6 平台主动搜索进度（独立线程）</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  按本地兴趣分动态规划 P03 查询、按每小时频控抓取 6 平台线索，并走同一新推荐管线入流。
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
                    <span>{isActiveSearching ? "主动搜索中…" : "立即主动搜索"}</span>
                  </button>
                )}
                {isActiveSearching && (
                  <button
                    type="button"
                    disabled={cancellingTask === "active_search"}
                    onClick={() => onCancelTask("active_search")}
                    title="中断执行"
                    aria-label="中断执行"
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
                  <span>{clearingActiveSearch ? "清除中…" : "清除抓取"}</span>
                </button>
              </div>
            </div>
            {(() => {
              const isFailed = liveActiveSearchProgress?.stage === "failed";
              const isCancelled =
                !isActiveSearching && liveActiveSearchProgress?.stage === "cancelled";
              const isDone = !isActiveSearching && liveActiveSearchProgress?.stage === "同步完成";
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
              const stageName =
                ACTIVE_SEARCH_PIPELINE_STAGES.find(
                  (s) => s.id === liveActiveSearchProgress?.stage
                )?.label ??
                LOG_STAGE_LABELS[liveActiveSearchProgress?.stage ?? ""] ??
                liveActiveSearchProgress?.stage ??
                (isActiveSearching ? "正在启动主动搜索" : "等待开始");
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
                          — {liveActiveSearchProgress.detail}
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
                            ? "失败"
                            : isCancelled
                              ? "已中断"
                              : isDone
                                ? "已完成"
                                : "空闲"}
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
                          {st.label}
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
                <h2 className="text-[14px] font-semibold">4 平台外部收藏抓取进度（独立线程）</h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  独立抓取 Twitter / 知乎 / 微博 / Reddit 外部收藏与点赞并作为强正样本入库，不进入推荐排序。
                </p>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={syncingBookmarks || anyCollectionRunning || switchingDir}
                  onClick={() => onRequestReset("bookmarks")}
                  title="清空本地已抓取的外部收藏并重新全量抓取"
                  className="btn-base btn-secondary btn-sm"
                >
                  <Trash2 size={12} />
                  <span>清空重抓</span>
                </button>
                <button
                  type="button"
                  disabled={syncingBookmarks}
                  onClick={onSyncBookmarksClick}
                  onContextMenu={onSyncBookmarksContextMenu}
                  className="btn-base btn-primary btn-sm"
                >
                  <Bookmark size={12} className={syncingBookmarks ? "animate-pulse" : ""} />
                  <span>{syncingBookmarks ? "抓取收藏中…" : "抓取社媒收藏"}</span>
                </button>
              </div>
            </div>
            {(() => {
              const isFailed = liveBookmarkProgress?.stage === "failed";
              const isDone = !syncingBookmarks && liveBookmarkProgress?.stage === "同步完成";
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
              const stageName =
                LOG_STAGE_LABELS[liveBookmarkProgress?.stage ?? ""] ??
                liveBookmarkProgress?.stage ??
                (syncingBookmarks ? "正在抓取社媒收藏" : "等待开始");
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
                          — {liveBookmarkProgress.detail}
                        </span>
                      )}
                    </div>
                    <span className="shrink-0 font-mono text-[11.5px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                      {syncingBookmarks && liveBookmarkProgress && liveBookmarkProgress.total > 0
                        ? `${liveBookmarkProgress.completed}/${liveBookmarkProgress.total} (${pct}%)`
                        : syncingBookmarks
                          ? `${pct}%`
                          : isFailed
                            ? "失败"
                            : isDone
                              ? "已完成"
                              : "空闲"}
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
            const backoffTime = formatBackoffUntilTime(translationStatus?.backoff_until);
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
              ? "已全部翻译"
              : isRunning
                ? "翻译中"
                : isBackoff
                  ? backoffTime
                    ? `冷却中 · ${backoffTime} 恢复`
                    : "冷却中"
                  : isPaused
                    ? "已中断"
                    : isDone
                      ? `已完成 · 成功 ${succeeded} / 失败 ${failed}`
                      : "空闲";
            const counterText =
              total > 0
                ? `${completed}/${total} (${pct}%)`
                : showIdleHint
                  ? "已全部翻译"
                  : isDone
                    ? "已完成"
                    : isBackoff
                      ? "冷却中"
                      : isPaused
                        ? "已中断"
                        : "空闲";
            return (
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">内容翻译进度（独立线程）</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      仅使用免费翻译服务，按 主动搜索 &gt; RSS 推荐 &gt; 外部收藏 &gt; RSS 其余 依次翻译标题与正文。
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
                      <span>{isRunning ? "翻译中…" : "立即翻译"}</span>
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
                      <span>中断</span>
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
                            [{TRANSLATION_TIER_LABELS[translationStatus.active_tier]}]
                          </span>
                        )}
                        <span>{translationStatus.current_title ?? ""}</span>
                      </div>
                    )}
                  <div
                    className="text-[11.5px] tabular-nums"
                    style={{ color: "var(--ink-secondary)" }}
                  >
                    主动搜索 {remaining.active_search} · RSS 推荐 {remaining.rss_pool} · 外部收藏{" "}
                    {remaining.bookmarks} · RSS 其余 {remaining.rss_rest}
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
                    实时运行日志（{filteredLogs.length} 条）
                  </h3>
                  <div className="flex flex-wrap items-center gap-1.5 text-[11.5px]">
                    {(
                      [
                        { id: "all", label: `全部 (${syncLogs.length})` },
                        { id: "interest_gen", label: `关注点生成 (${interestLogCount})` },
                        { id: "daily_sync", label: `RSS 采集 (${rssLogCount})` },
                        { id: "active_search", label: `主动搜索 (${searchLogCount})` },
                        { id: "bookmark_sync", label: `平台收藏 (${bookmarkLogCount})` },
                        { id: "content_translation", label: `内容翻译 (${translationLogCount})` },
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
                        清空日志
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
                      暂无匹配的实时日志。触发关注点生成、RSS 采集、6 平台主动搜索、抓取社媒收藏或内容翻译后，将在此实时输出各阶段进度与报错详情。
                    </div>
                  ) : (
                    <div className="space-y-1">
                      {[...filteredLogs].reverse().map((entry) => {
                        const stageLabel = LOG_STAGE_LABELS[entry.stage] ?? entry.stage;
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
                              {entry.detail}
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
              {loadingSettings ? "正在读取定时调度配置…" : "暂未读取到配置"}
            </div>
          ) : (
            <section
              className="space-y-3 rounded-[6px] border p-4"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
            >
              <h2 className="text-[14px] font-semibold">自动调度周期</h2>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                <label className="block text-[12px]">
                  RSS 每日采集与推荐
                  <select
                    value={settings.rss_interval_mins ?? 60}
                    onChange={(e) =>
                      void onCommitSettings({ ...settings, rss_interval_mins: Number(e.target.value) })
                    }
                    className="input-desktop mt-1 w-full text-[12px]"
                  >
                    {SCHEDULE_INTERVAL_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="block text-[12px]">
                  4 平台外部收藏抓取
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
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="block text-[12px]">
                  6 平台主动搜索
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
                        {opt.label}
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
                  兴趣画像与关注点周期演化
                </div>
                <p className="mt-0.5 leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
                  每日首轮采集完成后，距上一版本新增有效交互满 10 篇自动演化新版自然语言兴趣画像与各 Content Profile 个性化评分规则；也可在「内容配置」中手动立即演化。
                </p>
              </div>

              <p className="text-[11.5px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
                启动及休眠唤醒后延迟 5 分钟后台执行；本机回环模型在 Mac GPU &gt; 50% 时自动按优先级单发排队；仅在异常时发送系统通知。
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
                  <span>调试推荐系统</span>
                </label>
                <p className="mt-1 pl-5 text-[11.5px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
                  开启后，新采集的文章将在数据目录 filter-logs/ 下记录每一轮三层去重、向量初筛、理解与评分、粗排/精排、入选池与深度分析日志；在「今日阅读流」条目标题右键「查看流日志」可查看。
                </p>
              </div>
            </section>
          )}

          <section className="space-y-2">
            <div className="flex items-center justify-between">
              <h3 className="text-[13.5px] font-semibold">后台任务运行日志</h3>
              <button
                type="button"
                disabled={loadingJobs}
                onClick={onRefreshJobs}
                className="btn-base btn-secondary btn-sm"
              >
                <RefreshCw size={12} className={loadingJobs ? "animate-spin" : ""} />
                <span>{loadingJobs ? "加载中…" : "刷新日志"}</span>
              </button>
            </div>

            {loadingJobs && jobRuns.length === 0 ? (
              <div
                className="rounded-[6px] border px-3 py-4 text-[12px]"
                style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
              >
                正在加载后台任务日志…
              </div>
            ) : (
              <div className="overflow-x-auto rounded-[6px] border" style={{ borderColor: "var(--border)" }}>
                <table className="w-full table-fixed border-collapse text-[12px]">
                  <thead>
                    <tr style={{ backgroundColor: "var(--bg-canvas)", color: "var(--ink-secondary)" }}>
                      <th className="w-[124px] whitespace-nowrap border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>任务类型</th>
                      <th className="w-[72px] whitespace-nowrap border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>状态</th>
                      <th className="w-[104px] whitespace-nowrap border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>时间</th>
                      <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>摘要 / 错误</th>
                    </tr>
                  </thead>
                  <tbody>
                    {jobRuns.length === 0 && (
                      <tr>
                        <td colSpan={4} className="px-3 py-3 text-center" style={{ color: "var(--ink-muted)" }}>
                          暂无后台任务记录
                        </td>
                      </tr>
                    )}
                    {jobRuns.map((job) => (
                      <tr key={job.id} className="border-b align-top last:border-b-0" style={{ borderColor: "var(--border)" }}>
                        <td className="whitespace-nowrap px-3 py-2 font-medium" title={job.job_kind}>
                          {JOB_KIND_ZH[job.job_kind] ?? job.job_kind}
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
                            {JOB_STATUS_ZH[job.status] ?? job.status}
                          </span>
                        </td>
                        <td className="whitespace-nowrap px-3 py-2 tabular-nums" style={{ color: "var(--ink-muted)" }}>
                          {job.started_at.slice(5, 16).replace("T", " ")}
                        </td>
                        <td className="selectable break-words px-3 py-2 [overflow-wrap:anywhere]">
                          <div className="leading-snug">{formatJobStatsSummary(job.stats_summary)}</div>
                          {job.error_summary && (
                            <div role="alert" className="mt-1 break-all text-[11.5px] leading-snug" style={{ color: "var(--danger)" }}>
                              {job.error_summary}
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
                删除 RSS 订阅源
              </h2>
            </div>
            <p className="mb-2 text-[12.5px]" style={{ color: "var(--ink-secondary)" }}>
              确认删除订阅源「<strong style={{ color: "var(--ink)" }}>{pendingDeleteFeed.title}</strong>」？删除后将立即保存并不再抓取该源。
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
                取消
              </button>
              <button
                type="button"
                disabled={deletingFeed}
                onClick={() => void handleConfirmDeleteFeed()}
                className="btn-base btn-danger btn-sm"
              >
                {deletingFeed ? "删除中…" : "确认删除"}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
