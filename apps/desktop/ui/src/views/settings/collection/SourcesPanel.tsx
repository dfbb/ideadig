import { type KeyboardEvent, type MouseEvent } from "react";
import {
  Bookmark,
  CheckCircle2,
  Chrome,
  ExternalLink,
  RefreshCw,
  XCircle,
} from "lucide-react";
import { localizeBackendMessage, useI18n } from "../../../i18n";
import { resolveContentProfileDisplayName } from "../../../lib/contentProfiles";
import { openExternalPath } from "../../../lib/ipc";
import type {
  AppStatus,
  ChromeBridgeDiagnostics,
  ContentProfileDto,
  SettingsConfig,
} from "../../../lib/types";
import {
  formatLoginStatusMessage,
  formatPlatformName,
  getDitingSourceLabel,
  OPENCLI_EXTENSION_STORE_URL,
} from "./shared";

export interface SourcesPanelProps {
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  contentProfilesList: ContentProfileDto[];
  status: AppStatus | null;
  chromeDiag: ChromeBridgeDiagnostics | null;
  checkingChrome: boolean;
  checkingDitingUpdate: boolean;
  syncingBookmarks: boolean;
  onCommitSettings: (
    next: SettingsConfig,
    opts?: { successMessage?: string; errorMessage?: string }
  ) => Promise<boolean>;
  onScheduleSettingsSave: (next: SettingsConfig) => void;
  onFlushSettingsSave: () => void;
  onRefreshChrome: () => void;
  onCheckDitingUpdate: () => void;
  onPlatformLogin: (platform: string) => void;
  onSyncBookmarksClick: (e: MouseEvent<HTMLButtonElement>) => void;
  onSyncBookmarksContextMenu: (e: MouseEvent<HTMLButtonElement>) => void;
  onNotify: (msg: string) => void;
}

export function SourcesPanel({
  settings,
  loadingSettings,
  contentProfilesList,
  status,
  chromeDiag,
  checkingChrome,
  checkingDitingUpdate,
  syncingBookmarks,
  onCommitSettings,
  onScheduleSettingsSave,
  onFlushSettingsSave,
  onRefreshChrome,
  onCheckDitingUpdate,
  onPlatformLogin,
  onSyncBookmarksClick,
  onSyncBookmarksContextMenu,
  onNotify,
}: SourcesPanelProps) {
  const { locale, t, formatNumber } = useI18n();

  const handleNumberKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      onFlushSettingsSave();
      e.currentTarget.blur();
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
    <>
      {/* Sources */}
      {!settings && (
        <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingSettings
            ? t("settingsSub.collection.sources.loading")
            : t("settingsSub.collection.sources.empty")}
        </div>
      )}
      {settings && (
        <>
          <section className="grid grid-cols-1 gap-5 md:grid-cols-2">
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
    </>
  );
}
