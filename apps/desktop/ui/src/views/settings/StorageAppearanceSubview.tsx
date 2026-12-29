import { useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  FolderOpen,
  FolderPlus,
  HardDrive,
  Pencil,
  RefreshCw,
  RotateCcw,
  Sparkles,
  Trash2,
} from "lucide-react";
import {
  detectBrowserLocale,
  LOCALE_REGISTRY,
  useI18n,
  type LocalePreference,
  type TranslationKey,
} from "../../i18n";
import {
  computeWidgetMinSize,
  FONT_FAMILY_PRESETS,
  getLocalizedFontFamilyPresets,
  getLocalizedThemeOptions,
  type ThemePreference,
} from "../../lib/desktopShell";
import type {
  AppStatus,
  SettingsConfig,
  StorageDirectoriesStatus,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
} from "../../lib/types";
import type { StorageAppearanceTab } from "./settingsState";

const CUSTOM_FONT_OPTION = "__custom__";

const STORAGE_SUBDIR_KEYS: Record<string, { label: TranslationKey; desc: TranslationKey }> = {
  config: {
    label: "shell.storage.subdir.config.label",
    desc: "shell.storage.subdir.config.desc",
  },
  db: {
    label: "shell.storage.subdir.db.label",
    desc: "shell.storage.subdir.db.desc",
  },
  wiki: {
    label: "shell.storage.subdir.wiki.label",
    desc: "shell.storage.subdir.wiki.desc",
  },
  cache: {
    label: "shell.storage.subdir.cache.label",
    desc: "shell.storage.subdir.cache.desc",
  },
  media: {
    label: "shell.storage.subdir.media.label",
    desc: "shell.storage.subdir.media.desc",
  },
  uploads: {
    label: "shell.storage.subdir.uploads.label",
    desc: "shell.storage.subdir.uploads.desc",
  },
  exports: {
    label: "shell.storage.subdir.exports.label",
    desc: "shell.storage.subdir.exports.desc",
  },
  sessions: {
    label: "shell.storage.subdir.sessions.label",
    desc: "shell.storage.subdir.sessions.desc",
  },
  "filter-logs": {
    label: "shell.storage.subdir.filter-logs.label",
    desc: "shell.storage.subdir.filter-logs.desc",
  },
};

function isPresetFontFamily(value: string): boolean {
  return FONT_FAMILY_PRESETS.some((p) => p.value === value);
}

function formatFontSizeLabel(size: number): string {
  return `${Number.isInteger(size) ? size : size.toFixed(1)}px`;
}

interface StorageAppearanceSubviewProps {
  activeTab: StorageAppearanceTab;
  onTabChange: (tab: StorageAppearanceTab) => void;
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  status?: AppStatus | null;
  storageDirs: StorageDirectoriesStatus | null;
  loadingStorageDirs: boolean;
  pickingStorageDir: boolean;
  editingStoragePathOpen: boolean;
  editingStoragePath: string;
  switchingDir: boolean;
  pendingRestartNotice: string | null;
  restartingApp: boolean;
  newCorpusDir: string;
  newSkillDir: string;
  pickingCorpusDir: boolean;
  pickingSkillDir: boolean;
  saving: boolean;
  appearance: UiPrefsConfig | null;
  uiFontCustomOpen: boolean;
  uiFontCustomDraft: string;
  widgetFontCustomOpen: boolean;
  widgetFontCustomDraft: string;
  widgetIntervalDraft: string;
  onRefreshStorageDirs: () => void;
  onPickStorageDir: () => void;
  onToggleEditStoragePath: (open: boolean, initialValue?: string) => void;
  onChangeEditingStoragePath: (value: string) => void;
  onOpenStorageSwitchModal: (rawTargetPath: string | null) => void;
  onRestartApp: () => void;
  onChangeNewCorpusDir: (value: string) => void;
  onPickCorpusDir: () => void;
  onAddCorpusDir: (rawPath: string) => void;
  onRemoveCorpusDir: (idx: number) => void;
  onChangeNewSkillDir: (value: string) => void;
  onPickSkillDir: () => void;
  onAddSkillDir: (rawPath: string) => void;
  onRemoveSkillDir: (idx: number) => void;
  onApplyAppearancePatch: (
    patch: UiAppearanceUpdateRequest,
    successMessage?: string
  ) => Promise<void>;
  onChangeUiFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetIntervalDraft: (raw: string) => void;
  onBlurWidgetIntervalDraft: () => void;
  onNotify?: (msg: string) => void;
}

export function StorageAppearanceSubview({
  activeTab,
  onTabChange,
  settings,
  loadingSettings,
  status = null,
  storageDirs,
  loadingStorageDirs,
  pickingStorageDir,
  editingStoragePathOpen,
  editingStoragePath,
  switchingDir,
  pendingRestartNotice,
  restartingApp,
  newCorpusDir,
  newSkillDir,
  pickingCorpusDir,
  pickingSkillDir,
  saving,
  appearance,
  uiFontCustomOpen,
  uiFontCustomDraft,
  widgetFontCustomOpen,
  widgetFontCustomDraft,
  widgetIntervalDraft,
  onRefreshStorageDirs,
  onPickStorageDir,
  onToggleEditStoragePath,
  onChangeEditingStoragePath,
  onOpenStorageSwitchModal,
  onRestartApp,
  onChangeNewCorpusDir,
  onPickCorpusDir,
  onAddCorpusDir,
  onRemoveCorpusDir,
  onChangeNewSkillDir,
  onPickSkillDir,
  onAddSkillDir,
  onRemoveSkillDir,
  onApplyAppearancePatch,
  onChangeUiFontCustom,
  onChangeWidgetFontCustom,
  onChangeWidgetIntervalDraft,
  onBlurWidgetIntervalDraft,
  onNotify,
}: StorageAppearanceSubviewProps) {
  const { t, preference, setPreference } = useI18n();
  const [systemLocale, setSystemLocale] = useState(() => detectBrowserLocale());

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onLanguageChange = () => setSystemLocale(detectBrowserLocale());
    window.addEventListener("languagechange", onLanguageChange);
    return () => window.removeEventListener("languagechange", onLanguageChange);
  }, []);

  const systemAutonym =
    LOCALE_REGISTRY.find((entry) => entry.code === systemLocale)?.autonym ?? systemLocale;
  const themeOptions = useMemo(() => getLocalizedThemeOptions(t), [t]);
  const fontPresets = useMemo(() => getLocalizedFontFamilyPresets(t), [t]);

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label={t("settingsCore.storage.tabsAria")}>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "corpus"}
            onClick={() => onTabChange("corpus")}
            className="segmented-item"
          >
            {t("settingsCore.storage.tabCorpus")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "appearance"}
            onClick={() => onTabChange("appearance")}
            className="segmented-item"
          >
            {t("settingsCore.storage.tabAppearance")}
          </button>
        </div>
      </div>

      {activeTab === "corpus" && !settings && (
        <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingSettings
            ? t("settingsCore.storage.loadingSettings")
            : t("settingsCore.storage.noSettings")}
        </div>
      )}
      {activeTab === "corpus" && settings && (
        <div className="space-y-6">
          {status && (
            <div
              className="flex flex-wrap items-center justify-between gap-2 rounded-[6px] border px-3.5 py-2.5 text-[12.5px]"
              style={{
                borderColor: status.interest_gen_running
                  ? "var(--accent)"
                  : status.interests_ready
                    ? "var(--success)"
                    : "var(--warning)",
                backgroundColor: status.interest_gen_running
                  ? "var(--accent-soft)"
                  : status.interests_ready
                    ? "var(--success-soft)"
                    : "var(--warning-soft)",
              }}
            >
              <div className="flex min-w-0 items-center gap-2">
                <Sparkles
                  size={14}
                  className={status.interest_gen_running ? "shrink-0 animate-pulse" : "shrink-0"}
                />
                <span className="truncate">
                  {status.interest_gen_running
                    ? `${status.interest_gen_stage ?? t("settingsCore.storage.interestGeneratingFallback")}${
                        status.interest_gen_queued > 0
                          ? t("settingsCore.storage.interestQueued", {
                              count: status.interest_gen_queued,
                            })
                          : ""
                      }`
                    : status.interests_ready
                      ? t("settingsCore.storage.interestReady")
                      : t("settingsCore.storage.interestNotReady")}
                </span>
              </div>
            </div>
          )}

          {pendingRestartNotice && (
            <div
              role="status"
              className="flex flex-wrap items-center justify-between gap-2 rounded-[6px] border px-3.5 py-2.5 text-[12.5px]"
              style={{
                borderColor: "var(--warning)",
                backgroundColor: "var(--warning-soft)",
                color: "var(--warning)",
              }}
            >
              <div className="flex min-w-0 items-center gap-2">
                <AlertTriangle size={14} className="shrink-0" />
                <span className="selectable">
                  {t("settingsCore.storage.restartBanner", { notice: pendingRestartNotice })}
                </span>
              </div>
              <button
                type="button"
                disabled={restartingApp}
                onClick={onRestartApp}
                className="btn-base btn-primary btn-sm shrink-0"
              >
                <RefreshCw size={12} className={restartingApp ? "animate-spin" : ""} />
                <span>
                  {restartingApp
                    ? t("settingsCore.storage.restarting")
                    : t("settingsCore.storage.restartApp")}
                </span>
              </button>
            </div>
          )}

          <section className="space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="flex items-center gap-1.5 text-[14px] font-semibold">
                  <HardDrive size={14} style={{ color: "var(--accent)" }} />
                  <span>{t("settingsCore.storage.rootTitle")}</span>
                </h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("settingsCore.storage.rootDesc")}
                </p>
              </div>
              <button
                type="button"
                disabled={loadingStorageDirs}
                onClick={onRefreshStorageDirs}
                className="btn-base btn-secondary btn-sm"
              >
                <RefreshCw size={12} className={loadingStorageDirs ? "animate-spin" : ""} />
                <span>
                  {loadingStorageDirs
                    ? t("settingsCore.storage.refreshing")
                    : t("settingsCore.storage.refreshDirs")}
                </span>
              </button>
            </div>

            {loadingStorageDirs && !storageDirs ? (
              <div
                className="rounded-[6px] border px-3.5 py-3 text-[12.5px]"
                style={{
                  borderColor: "var(--border)",
                  backgroundColor: "var(--bg-canvas)",
                  color: "var(--ink-muted)",
                }}
              >
                {t("settingsCore.storage.loadingRoot")}
              </div>
            ) : storageDirs ? (
              <div
                className="rounded-[6px] border"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="space-y-2 px-3.5 py-3">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="min-w-0 flex-1 space-y-0.5">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                          {t("settingsCore.storage.currentRoot")}
                        </span>
                        <span
                          className="rounded-[4px] border px-1.5 py-0 text-[10.5px] font-medium"
                          style={
                            storageDirs.is_custom
                              ? {
                                  borderColor: "var(--accent)",
                                  backgroundColor: "var(--accent-soft)",
                                  color: "var(--accent)",
                                }
                              : {
                                  borderColor: "var(--border)",
                                  backgroundColor: "var(--bg-surface)",
                                  color: "var(--ink-muted)",
                                }
                          }
                        >
                          {storageDirs.is_custom
                            ? t("settingsCore.storage.badgeCustom")
                            : t("settingsCore.storage.badgeDefault")}
                        </span>
                        {storageDirs.requires_restart && (
                          <span
                            className="rounded-[4px] border px-1.5 py-0 text-[10.5px] font-medium"
                            style={{
                              borderColor: "var(--warning)",
                              backgroundColor: "var(--warning-soft)",
                              color: "var(--warning)",
                            }}
                          >
                            {t("settingsCore.storage.badgeRestartSuggested")}
                          </span>
                        )}
                      </div>
                      <div
                        className="selectable truncate pt-0.5 font-mono text-[12.5px]"
                        style={{ color: "var(--ink)" }}
                        title={storageDirs.current_path}
                      >
                        {storageDirs.current_path}
                      </div>
                      {storageDirs.is_custom && (
                        <div
                          className="selectable truncate font-mono text-[11px]"
                          style={{ color: "var(--ink-muted)" }}
                          title={storageDirs.default_path}
                        >
                          {t("settingsCore.storage.defaultPath", {
                            path: storageDirs.default_path,
                          })}
                        </div>
                      )}
                      <div
                        className="selectable truncate font-mono text-[11px]"
                        style={{ color: "var(--ink-muted)" }}
                        title={storageDirs.bootstrap_config_path}
                      >
                        {t("settingsCore.storage.bootstrapConfig", {
                          path: storageDirs.bootstrap_config_path,
                        })}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      <button
                        type="button"
                        disabled={pickingStorageDir || switchingDir}
                        onClick={onPickStorageDir}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <FolderOpen size={12} />
                        <span>
                          {pickingStorageDir
                            ? t("settingsCore.storage.picking")
                            : t("settingsCore.storage.changeRoot")}
                        </span>
                      </button>
                      <button
                        type="button"
                        disabled={switchingDir}
                        onClick={() =>
                          editingStoragePathOpen
                            ? onToggleEditStoragePath(false)
                            : onToggleEditStoragePath(true, storageDirs.current_path)
                        }
                        className="btn-base btn-ghost btn-sm"
                        title={t("settingsCore.storage.inputPathTooltip")}
                      >
                        <Pencil size={12} />
                        <span>{t("settingsCore.storage.inputPath")}</span>
                      </button>
                      {storageDirs.is_custom && (
                        <button
                          type="button"
                          disabled={switchingDir}
                          onClick={() => onOpenStorageSwitchModal(null)}
                          className="btn-base btn-ghost btn-sm"
                          style={{ color: "var(--accent)" }}
                        >
                          <RotateCcw size={12} />
                          <span>{t("settingsCore.storage.restoreDefault")}</span>
                        </button>
                      )}
                    </div>
                  </div>

                  {editingStoragePathOpen && (
                    <div className="flex items-center gap-2 pt-1">
                      <input
                        type="text"
                        value={editingStoragePath}
                        onChange={(e) => onChangeEditingStoragePath(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                          if (e.key === "Enter" && editingStoragePath.trim()) {
                            e.preventDefault();
                            onOpenStorageSwitchModal(editingStoragePath);
                          } else if (e.key === "Escape") {
                            e.preventDefault();
                            onToggleEditStoragePath(false);
                          }
                        }}
                        placeholder={t("settingsCore.storage.inputPathPlaceholder")}
                        spellCheck={false}
                        autoComplete="off"
                        className="input-desktop flex-1 font-mono text-[12px]"
                      />
                      <button
                        type="button"
                        disabled={!editingStoragePath.trim() || switchingDir}
                        onClick={() => onOpenStorageSwitchModal(editingStoragePath)}
                        className="btn-base btn-primary btn-sm shrink-0"
                      >
                        {t("settingsCore.storage.nextStep")}
                      </button>
                      <button
                        type="button"
                        onClick={() => onToggleEditStoragePath(false)}
                        className="btn-base btn-ghost btn-sm shrink-0"
                      >
                        {t("common.cancel")}
                      </button>
                    </div>
                  )}
                </div>

                {storageDirs.subdirectories.length > 0 && (
                  <div
                    className="space-y-1.5 border-t px-3.5 py-2.5"
                    style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
                  >
                    <div
                      className="text-[11px] font-medium"
                      style={{ color: "var(--ink-muted)" }}
                    >
                      {t("settingsCore.storage.subdirectoriesHeading")}
                    </div>
                    <div className="grid grid-cols-1 gap-x-4 gap-y-1.5 sm:grid-cols-2">
                      {storageDirs.subdirectories.map((sub) => {
                        const keys = STORAGE_SUBDIR_KEYS[sub.name];
                        const label = keys ? t(keys.label) : sub.label;
                        const desc = keys ? t(keys.desc) : sub.description;
                        return (
                          <div
                            key={sub.name}
                            className="min-w-0 rounded-[4px] border px-2.5 py-1.5 text-[11.5px]"
                            style={{
                              borderColor: "var(--border)",
                              backgroundColor: "var(--bg-canvas)",
                            }}
                          >
                            <div className="flex items-center justify-between gap-2">
                              <span
                                className="truncate font-medium"
                                style={{ color: "var(--ink)" }}
                                title={label}
                              >
                                {label}
                              </span>
                              <span
                                className="shrink-0 font-mono text-[10.5px]"
                                style={{ color: "var(--ink-muted)" }}
                              >
                                {sub.name}
                              </span>
                            </div>
                            <div
                              className="mt-0.5 text-[11px] leading-snug"
                              style={{ color: "var(--ink-secondary)" }}
                            >
                              {desc}
                            </div>
                            <div
                              className="selectable mt-0.5 truncate font-mono text-[10.5px]"
                              style={{ color: "var(--ink-muted)" }}
                              title={sub.path}
                            >
                              {sub.path}
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            ) : null}
          </section>

          <section className="space-y-3 border-t pt-5" style={{ borderColor: "var(--border)" }}>
            <div>
              <h2 className="text-[14px] font-semibold">
                {t("settingsCore.storage.corpusTitle")}
              </h2>
              <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                {t("settingsCore.storage.corpusDesc")}
              </p>
            </div>

            <div className="flex items-center gap-2">
              <button
                type="button"
                disabled={saving || pickingCorpusDir}
                onClick={onPickCorpusDir}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderOpen size={13} />
                <span>
                  {pickingCorpusDir
                    ? t("settingsCore.storage.picking")
                    : t("settingsCore.storage.pickLocalDir")}
                </span>
              </button>
              <input
                type="text"
                aria-label={t("settingsCore.storage.corpusAria")}
                disabled={saving}
                value={newCorpusDir}
                onChange={(e) => onChangeNewCorpusDir(e.target.value)}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                  if (e.key === "Enter" && newCorpusDir.trim()) {
                    e.preventDefault();
                    const val = newCorpusDir;
                    onChangeNewCorpusDir("");
                    onAddCorpusDir(val);
                  }
                }}
                placeholder={t("settingsCore.storage.corpusPlaceholder")}
                spellCheck={false}
                className="input-desktop flex-1 font-mono text-[12px]"
              />
              <button
                type="button"
                disabled={saving || !newCorpusDir.trim()}
                onClick={() => {
                  const val = newCorpusDir;
                  onChangeNewCorpusDir("");
                  onAddCorpusDir(val);
                }}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderPlus size={13} />
                <span>{t("settingsCore.storage.addPath")}</span>
              </button>
            </div>

            <div className="space-y-1.5">
              {settings.corpus_dirs.length === 0 && (
                <div
                  className="rounded-[5px] border px-3 py-2 text-[12px]"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-canvas)",
                    color: "var(--ink-muted)",
                  }}
                >
                  {t("settingsCore.storage.corpusEmpty")}
                </div>
              )}
              {settings.corpus_dirs.map((dir, i) => (
                <div
                  key={dir}
                  className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12px]"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <span className="selectable truncate font-mono">{dir}</span>
                  <button
                    type="button"
                    disabled={saving}
                    onClick={() => onRemoveCorpusDir(i)}
                    className="btn-base btn-ghost btn-sm px-1"
                    aria-label={t("settingsCore.storage.removeCorpusAria")}
                  >
                    <Trash2 size={12} />
                  </button>
                </div>
              ))}
            </div>
          </section>

          <section className="space-y-3 border-t pt-5" style={{ borderColor: "var(--border)" }}>
            <h2 className="text-[14px] font-semibold">
              {t("settingsCore.storage.skillsTitle")}
            </h2>
            <div className="flex items-center gap-2">
              <button
                type="button"
                disabled={saving || pickingSkillDir}
                onClick={onPickSkillDir}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderOpen size={13} />
                <span>
                  {pickingSkillDir
                    ? t("settingsCore.storage.picking")
                    : t("settingsCore.storage.pickLocalDir")}
                </span>
              </button>
              <input
                type="text"
                aria-label={t("settingsCore.storage.skillsAria")}
                disabled={saving}
                value={newSkillDir}
                onChange={(e) => onChangeNewSkillDir(e.target.value)}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                  if (e.key === "Enter" && newSkillDir.trim()) {
                    e.preventDefault();
                    const val = newSkillDir;
                    onChangeNewSkillDir("");
                    onAddSkillDir(val);
                  }
                }}
                placeholder={t("settingsCore.storage.skillsPlaceholder")}
                spellCheck={false}
                className="input-desktop flex-1 font-mono text-[12px]"
              />
              <button
                type="button"
                disabled={saving || !newSkillDir.trim()}
                onClick={() => {
                  const val = newSkillDir;
                  onChangeNewSkillDir("");
                  onAddSkillDir(val);
                }}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderPlus size={13} />
                <span>{t("settingsCore.storage.mountPath")}</span>
              </button>
            </div>
            <div className="space-y-1.5">
              {settings.skill_dirs.map((dir, i) => (
                <div
                  key={dir}
                  className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12px]"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <span className="selectable truncate font-mono">{dir}</span>
                  {i === 0 ? (
                    <span className="shrink-0 text-[11px]" style={{ color: "var(--ink-muted)" }}>
                      {t("settingsCore.storage.builtinDefault")}
                    </span>
                  ) : (
                    <button
                      type="button"
                      disabled={saving}
                      onClick={() => onRemoveSkillDir(i)}
                      className="btn-base btn-ghost btn-sm px-1"
                      aria-label={t("settingsCore.storage.removeSkillsAria")}
                    >
                      <Trash2 size={12} />
                    </button>
                  )}
                </div>
              ))}
            </div>
          </section>
        </div>
      )}

      {activeTab === "appearance" && (
        <div className="space-y-5">
          {!appearance ? (
            <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
              {t("settingsCore.appearance.loading")}
            </div>
          ) : (() => {
            const widgetMetrics = computeWidgetMinSize(appearance.widget_font_size ?? 14);
            return (
              <>
                <section
                  className="space-y-3 rounded-[6px] border p-4"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div>
                    <h2 className="text-[14px] font-semibold">
                      {t("settingsCore.appearance.title")}
                    </h2>
                    <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      {t("settingsCore.appearance.desc")}
                    </p>
                  </div>
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.language")}
                      <select
                        aria-label={t("settingsCore.appearance.languageAria")}
                        value={preference}
                        onChange={(e) => {
                          const next = e.target.value as LocalePreference;
                          void setPreference(next).catch((err) => {
                            onNotify?.(
                              t("settingsCore.appearance.languageUpdateFailed", {
                                error: String(err),
                              })
                            );
                          });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <option value="auto">
                          {t("settingsCore.appearance.languageAuto", {
                            systemLocale: systemAutonym,
                          })}
                        </option>
                        {LOCALE_REGISTRY.map((entry) => (
                          <option key={entry.code} value={entry.code}>
                            {entry.autonym}
                          </option>
                        ))}
                      </select>
                    </label>
                  </div>
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.themeMode")}
                      <select
                        value={appearance.theme}
                        onChange={(e) => {
                          void onApplyAppearancePatch({ theme: e.target.value as ThemePreference });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <optgroup label={t("settingsCore.appearance.themeGroupDefault")}>
                          {themeOptions.filter((opt) => opt.group === "default").map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </optgroup>
                        <optgroup label={t("settingsCore.appearance.themeGroupRopad")}>
                          {themeOptions.filter((opt) => opt.group === "ropad").map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </optgroup>
                      </select>
                    </label>
                    {(() => {
                      const activeMeta =
                        themeOptions.find((opt) => opt.value === appearance.theme) ??
                        themeOptions[0];
                      return (
                        <div className="flex flex-col justify-end text-[12px]">
                          <span style={{ color: "var(--ink-secondary)" }}>
                            {t("settingsCore.appearance.palettePreview")}
                          </span>
                          <div
                            className="mt-1 flex h-[28px] items-center justify-between rounded-[6px] border px-2.5"
                            style={{
                              borderColor: "var(--border-strong)",
                              backgroundColor: "var(--bg-surface)",
                            }}
                          >
                            <span className="truncate font-medium" style={{ color: "var(--ink)" }}>
                              {activeMeta.label}
                            </span>
                            <span className="flex shrink-0 items-center gap-1.5" aria-hidden="true">
                              {activeMeta.swatches.map((hex, idx) => (
                                <span
                                  key={`${activeMeta.value}-${idx}`}
                                  className="inline-block size-3 rounded-full border"
                                  style={{
                                    backgroundColor: hex,
                                    borderColor: "var(--border-strong)",
                                  }}
                                />
                              ))}
                            </span>
                          </div>
                        </div>
                      );
                    })()}
                  </div>
                  <label className="flex items-center gap-2 pt-1 text-[12.5px]">
                    <input
                      type="checkbox"
                      checked={appearance.tray_enabled}
                      onChange={(e) =>
                        void onApplyAppearancePatch({ tray_enabled: e.target.checked })
                      }
                    />
                    <span>{t("settingsCore.appearance.minimizeToTray")}</span>
                  </label>
                </section>

                <section
                  className="space-y-3 rounded-[6px] border p-4"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div className="flex items-center justify-between gap-3">
                    <div>
                      <h2 className="text-[14px] font-semibold">
                        {t("settingsCore.appearance.uiFontTitle")}
                      </h2>
                      <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                        {t("settingsCore.appearance.uiFontDesc")}
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() => {
                        onChangeUiFontCustom(false, "");
                        void onApplyAppearancePatch(
                          { ui_font_family: "", ui_font_size: 13 },
                          t("settingsCore.appearance.uiFontResetDone")
                        );
                      }}
                      className="btn-base btn-secondary btn-sm shrink-0"
                    >
                      <RotateCcw size={12} />
                      <span>{t("settingsCore.storage.restoreDefault")}</span>
                    </button>
                  </div>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.uiFontLabel")}
                      <select
                        value={
                          uiFontCustomOpen || !isPresetFontFamily(appearance.ui_font_family)
                            ? CUSTOM_FONT_OPTION
                            : appearance.ui_font_family
                        }
                        onChange={(e) => {
                          const val = e.target.value;
                          if (val === CUSTOM_FONT_OPTION) {
                            onChangeUiFontCustom(true, appearance.ui_font_family);
                          } else {
                            onChangeUiFontCustom(false, val);
                            void onApplyAppearancePatch({ ui_font_family: val });
                          }
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        {fontPresets.map((p) => (
                          <option key={p.value} value={p.value}>
                            {p.label}
                          </option>
                        ))}
                        <option value={CUSTOM_FONT_OPTION}>
                          {t("settingsCore.appearance.customFontOption")}
                        </option>
                      </select>
                    </label>

                    <div className="block text-[12px]">
                      <div className="flex items-center justify-between">
                        <span>{t("settingsCore.appearance.baseFontSize")}</span>
                        <span className="font-medium tabular-nums" style={{ color: "var(--ink)" }}>
                          {formatFontSizeLabel(appearance.ui_font_size ?? 13)}
                        </span>
                      </div>
                      <input
                        type="range"
                        aria-label={t("settingsCore.appearance.baseFontSizeAria")}
                        min={11}
                        max={18}
                        step={0.5}
                        value={appearance.ui_font_size ?? 13}
                        onChange={(e) => {
                          void onApplyAppearancePatch({ ui_font_size: Number(e.target.value) });
                        }}
                        className="mt-2.5 w-full accent-[var(--accent)]"
                      />
                    </div>
                  </div>

                  {uiFontCustomOpen && (
                    <div className="flex items-center gap-2 pt-0.5">
                      <input
                        type="text"
                        aria-label={t("settingsCore.appearance.customUiFontAria")}
                        value={uiFontCustomDraft}
                        onChange={(e) => onChangeUiFontCustom(true, e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            void onApplyAppearancePatch({
                              ui_font_family: uiFontCustomDraft.trim(),
                            });
                          }
                        }}
                        placeholder={t("settingsCore.appearance.customUiFontPlaceholder")}
                        spellCheck={false}
                        className="input-desktop min-w-0 flex-1 text-[12.5px]"
                      />
                      <button
                        type="button"
                        onClick={() =>
                          void onApplyAppearancePatch({
                            ui_font_family: uiFontCustomDraft.trim(),
                          })
                        }
                        className="btn-base btn-secondary btn-sm shrink-0"
                      >
                        {t("settingsCore.appearance.applyFont")}
                      </button>
                    </div>
                  )}
                </section>

                <section
                  className="space-y-3 rounded-[6px] border p-4"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div className="flex items-start justify-between gap-3">
                    <div>
                      <h2 className="text-[14px] font-semibold">
                        {t("settingsCore.appearance.widgetTitle")}
                      </h2>
                      <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                        {t("settingsCore.appearance.widgetDesc")}
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() =>
                        void onApplyAppearancePatch(
                          { reset_widget_bounds: true },
                          t("settingsCore.appearance.widgetResetDone")
                        )
                      }
                      className="btn-base btn-secondary btn-sm shrink-0"
                    >
                      <RotateCcw size={12} />
                      <span>{t("settingsCore.appearance.widgetResetBounds")}</span>
                    </button>
                  </div>

                  <label className="flex items-center gap-2 text-[12.5px] font-medium">
                    <input
                      type="checkbox"
                      checked={appearance.desktop_widget_enabled}
                      onChange={(e) =>
                        void onApplyAppearancePatch({
                          desktop_widget_enabled: e.target.checked,
                        })
                      }
                    />
                    <span>{t("settingsCore.appearance.widgetShow")}</span>
                  </label>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.widgetFeedMode")}
                      <select
                        aria-label={t("settingsCore.appearance.widgetFeedModeAria")}
                        value={appearance.widget_feed_mode}
                        onChange={(e) => {
                          const nextMode =
                            e.target.value === "recommended" ? "recommended" : "all";
                          void onApplyAppearancePatch({ widget_feed_mode: nextMode });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <option value="all">{t("settingsCore.appearance.widgetFeedAll")}</option>
                        <option value="recommended">
                          {t("settingsCore.appearance.widgetFeedRecommended")}
                        </option>
                      </select>
                    </label>

                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.widgetInterval")}
                      <div className="mt-1 flex items-center gap-1.5">
                        <input
                          type="number"
                          aria-label={t("settingsCore.appearance.widgetIntervalAria")}
                          min={2}
                          max={300}
                          step={1}
                          value={widgetIntervalDraft}
                          onChange={(e) => onChangeWidgetIntervalDraft(e.target.value)}
                          onBlur={onBlurWidgetIntervalDraft}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") e.currentTarget.blur();
                          }}
                          className="input-desktop w-full tabular-nums"
                        />
                        <span className="shrink-0 text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                          {t("settingsCore.appearance.secondsUnit")}
                        </span>
                      </div>
                    </label>
                  </div>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.widgetFontLabel")}
                      <select
                        value={
                          widgetFontCustomOpen ||
                          !isPresetFontFamily(appearance.widget_font_family)
                            ? CUSTOM_FONT_OPTION
                            : appearance.widget_font_family
                        }
                        onChange={(e) => {
                          const val = e.target.value;
                          if (val === CUSTOM_FONT_OPTION) {
                            onChangeWidgetFontCustom(true, appearance.widget_font_family);
                          } else {
                            onChangeWidgetFontCustom(false, val);
                            void onApplyAppearancePatch({ widget_font_family: val });
                          }
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        {fontPresets.map((p) => (
                          <option key={p.value} value={p.value}>
                            {p.label}
                          </option>
                        ))}
                        <option value={CUSTOM_FONT_OPTION}>
                          {t("settingsCore.appearance.customFontOption")}
                        </option>
                      </select>
                    </label>

                    <div className="block text-[12px]">
                      <div className="flex items-center justify-between">
                        <span>{t("settingsCore.appearance.widgetFontSize")}</span>
                        <span className="font-medium tabular-nums" style={{ color: "var(--ink)" }}>
                          {formatFontSizeLabel(appearance.widget_font_size ?? 14)}
                        </span>
                      </div>
                      <input
                        type="range"
                        aria-label={t("settingsCore.appearance.widgetFontSizeAria")}
                        min={11}
                        max={24}
                        step={0.5}
                        value={appearance.widget_font_size ?? 14}
                        onChange={(e) => {
                          void onApplyAppearancePatch({
                            widget_font_size: Number(e.target.value),
                          });
                        }}
                        className="mt-2.5 w-full accent-[var(--accent)]"
                      />
                      <div className="mt-1 text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                        {t("settingsCore.appearance.widgetMinSizeHint", {
                          width: widgetMetrics.minWidth,
                          height: widgetMetrics.minHeight,
                        })}
                      </div>
                    </div>
                  </div>

                  {widgetFontCustomOpen && (
                    <div className="flex items-center gap-2 pt-0.5">
                      <input
                        type="text"
                        aria-label={t("settingsCore.appearance.customWidgetFontAria")}
                        value={widgetFontCustomDraft}
                        onChange={(e) => onChangeWidgetFontCustom(true, e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            void onApplyAppearancePatch({
                              widget_font_family: widgetFontCustomDraft.trim(),
                            });
                          }
                        }}
                        placeholder={t("settingsCore.appearance.customWidgetFontPlaceholder")}
                        spellCheck={false}
                        className="input-desktop min-w-0 flex-1 text-[12.5px]"
                      />
                      <button
                        type="button"
                        onClick={() =>
                          void onApplyAppearancePatch({
                            widget_font_family: widgetFontCustomDraft.trim(),
                          })
                        }
                        className="btn-base btn-secondary btn-sm shrink-0"
                      >
                        {t("settingsCore.appearance.applyFont")}
                      </button>
                    </div>
                  )}
                </section>
              </>
            );
          })()}
        </div>
      )}
    </div>
  );
}
