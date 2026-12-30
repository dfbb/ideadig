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
import { useI18n, type TranslationKey } from "../../../i18n";
import type { AppStatus, SettingsConfig, StorageDirectoriesStatus } from "../../../lib/types";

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

export interface StorageDirectoriesTabProps {
  settings: SettingsConfig;
  status: AppStatus | null;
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
}

export function StorageDirectoriesTab({
  settings,
  status,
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
}: StorageDirectoriesTabProps) {
  const { t } = useI18n();
  return (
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
  );
}
