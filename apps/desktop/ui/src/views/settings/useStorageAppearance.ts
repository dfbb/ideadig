import { type Dispatch, type RefObject, type SetStateAction, useEffect, useRef, useState } from "react";
import type { TranslateFn } from "../../i18n";
import { applyTheme, applyUiTypography, isPresetFontFamily } from "../../lib/desktopShell";
import {
  getStorageDirectories,
  getUiAppearance,
  listJobRuns,
  onUiPrefsUpdated,
  pickDirectory,
  restartApp,
  updateStorageDirectory,
  updateUiAppearance,
} from "../../lib/ipc";
import type {
  AppStatus,
  JobRunRecord,
  SettingsConfig,
  StorageDirectoriesStatus,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
} from "../../lib/types";
import { normalizeDir, type SettingsSubviewId, type StorageAppearanceTab } from "./settingsState";

export interface PendingStorageSwitch {
  currentPath: string;
  defaultPath: string;
  targetPath: string | null;
  requiresRestart: boolean;
  restartIfNeeded: boolean;
}

export interface UseStorageAppearanceOptions {
  subview: SettingsSubviewId;
  storageTab: StorageAppearanceTab;
  settings: SettingsConfig | null;
  setSettings: Dispatch<SetStateAction<SettingsConfig | null>>;
  hasUnsavedDraftsRef: RefObject<boolean>;
  saving: boolean;
  tRef: RefObject<TranslateFn>;
  onNotify: (msg: string) => void;
  onCommitSettings: (
    next: SettingsConfig,
    opts?: { successMessage?: string; errorMessage?: string }
  ) => Promise<boolean>;
  onJobsReloaded: (runs: JobRunRecord[]) => void;
  onStorageDirectorySwitched?: (
    status: AppStatus,
    settings: SettingsConfig,
    message?: string
  ) => void;
}

export function useStorageAppearance({
  subview,
  storageTab,
  settings,
  setSettings,
  hasUnsavedDraftsRef,
  saving,
  tRef,
  onNotify,
  onCommitSettings,
  onJobsReloaded,
  onStorageDirectorySwitched,
}: UseStorageAppearanceOptions) {
  const [appearance, setAppearance] = useState<UiPrefsConfig | null>(null);
  const appearanceRef = useRef<UiPrefsConfig | null>(null);
  appearanceRef.current = appearance;
  const appearanceSeq = useRef(0);
  const appearanceQueue = useRef<Promise<void>>(Promise.resolve());
  const pendingAppearanceOps = useRef(0);
  const [uiFontCustomOpen, setUiFontCustomOpen] = useState(false);
  const [uiFontCustomDraft, setUiFontCustomDraft] = useState("");
  const [widgetFontCustomOpen, setWidgetFontCustomOpen] = useState(false);
  const [widgetFontCustomDraft, setWidgetFontCustomDraft] = useState("");
  const [widgetIntervalDraft, setWidgetIntervalDraft] = useState("8");
  const widgetIntervalTimerRef = useRef<number | null>(null);

  const [storageDirs, setStorageDirs] = useState<StorageDirectoriesStatus | null>(null);
  const [loadingStorageDirs, setLoadingStorageDirs] = useState(false);
  const [storageDirsLoaded, setStorageDirsLoaded] = useState(false);
  const [pickingStorageDir, setPickingStorageDir] = useState(false);
  const [editingStoragePathOpen, setEditingStoragePathOpen] = useState(false);
  const [editingStoragePath, setEditingStoragePath] = useState("");
  const [pendingDirSwitch, setPendingDirSwitch] = useState<PendingStorageSwitch | null>(null);
  const [switchingDir, setSwitchingDir] = useState(false);
  const [pendingRestartNotice, setPendingRestartNotice] = useState<string | null>(null);
  const [restartingApp, setRestartingApp] = useState(false);
  const [newCorpusDir, setNewCorpusDir] = useState("");
  const [newSkillDir, setNewSkillDir] = useState("");
  const [pickingCorpusDir, setPickingCorpusDir] = useState(false);
  const [pickingSkillDir, setPickingSkillDir] = useState(false);

  useEffect(() => {
    let cancelled = false;
    getUiAppearance()
      .then((prefs) => {
        if (cancelled) return;
        setAppearance(prefs);
        setUiFontCustomOpen(Boolean(prefs.ui_font_family && !isPresetFontFamily(prefs.ui_font_family)));
        setUiFontCustomDraft(prefs.ui_font_family);
        setWidgetFontCustomOpen(
          Boolean(prefs.widget_font_family && !isPresetFontFamily(prefs.widget_font_family))
        );
        setWidgetFontCustomDraft(prefs.widget_font_family);
        setWidgetIntervalDraft(String(prefs.widget_page_interval_secs));
      })
      .catch(() => {});

    let unlistenPrefs: (() => void) | null = null;
    onUiPrefsUpdated((prefs) => {
      if (cancelled || pendingAppearanceOps.current > 0) return;
      setAppearance(prefs);
      setWidgetIntervalDraft(String(prefs.widget_page_interval_secs));
      if (prefs.ui_font_family && !isPresetFontFamily(prefs.ui_font_family)) {
        setUiFontCustomOpen(true);
        setUiFontCustomDraft(prefs.ui_font_family);
      }
      if (prefs.widget_font_family && !isPresetFontFamily(prefs.widget_font_family)) {
        setWidgetFontCustomOpen(true);
        setWidgetFontCustomDraft(prefs.widget_font_family);
      }
    }).then((stop) => {
      if (cancelled) stop();
      else unlistenPrefs = stop;
    });

    return () => {
      cancelled = true;
      unlistenPrefs?.();
      if (widgetIntervalTimerRef.current !== null) {
        window.clearTimeout(widgetIntervalTimerRef.current);
        widgetIntervalTimerRef.current = null;
      }
    };
  }, []);

  useEffect(() => {
    if (subview !== "storage_appearance" || storageTab !== "corpus" || storageDirsLoaded) return;
    let cancelled = false;
    setLoadingStorageDirs(true);
    getStorageDirectories()
      .then((dirs) => {
        if (!cancelled) {
          setStorageDirs(dirs);
          setStorageDirsLoaded(true);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          onNotify(
            tRef.current("settingsCore.notify.loadStorageDirsFailed", { error: String(err) })
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingStorageDirs(false);
      });
    return () => {
      cancelled = true;
    };
  }, [subview, storageTab, storageDirsLoaded, onNotify, tRef]);

  const applyAppearancePatch = async (
    patch: UiAppearanceUpdateRequest,
    successMessage?: string
  ) => {
    const seq = ++appearanceSeq.current;
    const prevSnapshot = appearanceRef.current;
    if (prevSnapshot) {
      const optimistic: UiPrefsConfig = {
        ...prevSnapshot,
        ...(patch.theme != null ? { theme: patch.theme } : {}),
        ...(patch.tray_enabled != null ? { tray_enabled: patch.tray_enabled } : {}),
        ...(patch.desktop_widget_enabled != null
          ? { desktop_widget_enabled: patch.desktop_widget_enabled }
          : {}),
        ...(patch.ui_font_family != null ? { ui_font_family: patch.ui_font_family } : {}),
        ...(patch.ui_font_size != null ? { ui_font_size: patch.ui_font_size } : {}),
        ...(patch.widget_font_family != null
          ? { widget_font_family: patch.widget_font_family }
          : {}),
        ...(patch.widget_font_size != null ? { widget_font_size: patch.widget_font_size } : {}),
        ...(patch.widget_feed_mode != null ? { widget_feed_mode: patch.widget_feed_mode } : {}),
        ...(patch.widget_page_interval_secs != null
          ? { widget_page_interval_secs: patch.widget_page_interval_secs }
          : {}),
        ...(patch.reset_widget_bounds
          ? { widget_x: null, widget_y: null, widget_width: 360, widget_height: 438 }
          : {}),
      };
      setAppearance(optimistic);
      if (patch.theme != null) applyTheme(optimistic.theme);
      if (patch.ui_font_family != null || patch.ui_font_size != null) {
        applyUiTypography(optimistic.ui_font_family, optimistic.ui_font_size ?? 13);
      }
    }
    pendingAppearanceOps.current += 1;
    try {
      const reqPromise = appearanceQueue.current.then(() => updateUiAppearance(patch));
      appearanceQueue.current = reqPromise.then(
        () => undefined,
        () => undefined
      );
      const saved = await reqPromise;
      if (seq === appearanceSeq.current) {
        setAppearance(saved);
        applyTheme(saved.theme);
        applyUiTypography(saved.ui_font_family, saved.ui_font_size ?? 13);
        if (successMessage) onNotify(successMessage);
      }
    } catch (err) {
      if (seq === appearanceSeq.current) {
        onNotify(tRef.current("settingsCore.notify.updateAppearanceFailed", { error: String(err) }));
        getUiAppearance()
          .then((fresh) => {
            if (seq === appearanceSeq.current) {
              setAppearance(fresh);
              applyTheme(fresh.theme);
              applyUiTypography(fresh.ui_font_family, fresh.ui_font_size ?? 13);
            }
          })
          .catch(() => {});
      }
    } finally {
      pendingAppearanceOps.current = Math.max(0, pendingAppearanceOps.current - 1);
    }
  };

  const handleRefreshStorageDirs = async () => {
    setLoadingStorageDirs(true);
    try {
      setStorageDirs(await getStorageDirectories());
      setStorageDirsLoaded(true);
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.refreshStorageDirsFailed", { error: String(err) }));
    } finally {
      setLoadingStorageDirs(false);
    }
  };

  const openStorageSwitchModal = (rawTargetPath: string | null) => {
    if (!storageDirs) return;
    if (rawTargetPath !== null) {
      const normalizedTarget = normalizeDir(rawTargetPath);
      if (!normalizedTarget) return;
      if (normalizedTarget === normalizeDir(storageDirs.current_path)) {
        onNotify(tRef.current("settingsCore.notify.storagePathSame"));
        return;
      }
      setEditingStoragePathOpen(false);
      setPendingDirSwitch({
        currentPath: storageDirs.current_path,
        defaultPath: storageDirs.default_path,
        targetPath: normalizedTarget,
        requiresRestart: storageDirs.requires_restart,
        restartIfNeeded: storageDirs.requires_restart,
      });
      return;
    }
    if (normalizeDir(storageDirs.current_path) === normalizeDir(storageDirs.default_path)) {
      onNotify(tRef.current("settingsCore.notify.storagePathAlreadyDefault"));
      return;
    }
    setEditingStoragePathOpen(false);
    setPendingDirSwitch({
      currentPath: storageDirs.current_path,
      defaultPath: storageDirs.default_path,
      targetPath: null,
      requiresRestart: storageDirs.requires_restart,
      restartIfNeeded: storageDirs.requires_restart,
    });
  };

  const handlePickStorageDir = async () => {
    if (pickingStorageDir || !storageDirs) return;
    setPickingStorageDir(true);
    try {
      const picked = await pickDirectory({
        title: tRef.current("settingsCore.notify.pickStorageDirTitle"),
        default_path: storageDirs.current_path,
      });
      if (picked) openStorageSwitchModal(picked);
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.openDirPickerFailed", { error: String(err) }));
    } finally {
      setPickingStorageDir(false);
    }
  };

  const handleConfirmStorageSwitch = async (moveExistingContents: boolean) => {
    if (!pendingDirSwitch || switchingDir) return;
    if (hasUnsavedDraftsRef.current || saving) {
      setPendingDirSwitch(null);
      onNotify(tRef.current("settingsCore.notify.unsavedBeforeSwitch"));
      return;
    }
    const { targetPath, requiresRestart, restartIfNeeded } = pendingDirSwitch;
    setSwitchingDir(true);
    try {
      const res = await updateStorageDirectory({
        new_path: targetPath,
        move_existing_contents: moveExistingContents,
        restart_if_needed: requiresRestart ? restartIfNeeded : false,
      });
      setPendingDirSwitch(null);
      setStorageDirs(res.directories);
      setStorageDirsLoaded(true);
      setSettings(res.settings);
      listJobRuns(25)
        .then((runs) => onJobsReloaded(runs))
        .catch(() => {});
      setPendingRestartNotice(res.requires_restart && !res.restarting ? res.message : null);
      if (onStorageDirectorySwitched) {
        onStorageDirectorySwitched(res.app_status, res.settings, res.message);
      } else {
        onNotify(res.message);
      }
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.switchStorageDirFailed", { error: String(err) }));
    } finally {
      setSwitchingDir(false);
    }
  };

  const handleRestartApp = async () => {
    if (restartingApp) return;
    if (hasUnsavedDraftsRef.current || saving) {
      onNotify(tRef.current("settingsCore.notify.unsavedBeforeRestart"));
      return;
    }
    setRestartingApp(true);
    try {
      await restartApp();
    } catch (err) {
      setRestartingApp(false);
      onNotify(tRef.current("settingsCore.notify.restartAppFailed", { error: String(err) }));
    }
  };

  const addCorpusDirPath = async (rawPath: string) => {
    if (!settings) return;
    const candidate = normalizeDir(rawPath);
    if (!candidate) return;
    if (settings.corpus_dirs.some((d) => normalizeDir(d) === candidate)) {
      onNotify(tRef.current("settingsCore.notify.corpusDirExists", { path: candidate }));
      return;
    }
    await onCommitSettings(
      { ...settings, corpus_dirs: [...settings.corpus_dirs, candidate] },
      {
        successMessage: tRef.current("settingsCore.notify.corpusDirAdded", { path: candidate }),
        errorMessage: tRef.current("settingsCore.notify.corpusDirAddFailed"),
      }
    );
  };

  const addSkillDirPath = async (rawPath: string) => {
    if (!settings) return;
    const candidate = normalizeDir(rawPath);
    if (!candidate) return;
    if (settings.skill_dirs.some((d) => normalizeDir(d) === candidate)) {
      onNotify(tRef.current("settingsCore.notify.skillDirExists", { path: candidate }));
      return;
    }
    await onCommitSettings(
      { ...settings, skill_dirs: [...settings.skill_dirs, candidate] },
      {
        successMessage: tRef.current("settingsCore.notify.skillDirAdded", { path: candidate }),
        errorMessage: tRef.current("settingsCore.notify.skillDirAddFailed"),
      }
    );
  };

  const handlePickCorpusDir = () => {
    if (!settings || pickingCorpusDir) return;
    setPickingCorpusDir(true);
    void pickDirectory({
      title: tRef.current("settingsCore.notify.pickCorpusDirTitle"),
      default_path: settings.corpus_dirs[settings.corpus_dirs.length - 1],
    })
      .then((picked) => (picked ? addCorpusDirPath(picked) : undefined))
      .catch((err) =>
        onNotify(tRef.current("settingsCore.notify.openDirPickerFailed", { error: String(err) }))
      )
      .finally(() => setPickingCorpusDir(false));
  };

  const handleRemoveCorpusDir = (idx: number) => {
    if (!settings) return;
    const removed = settings.corpus_dirs[idx];
    void onCommitSettings(
      { ...settings, corpus_dirs: settings.corpus_dirs.filter((_, i) => i !== idx) },
      {
        successMessage: tRef.current("settingsCore.notify.corpusDirRemoved", { path: removed }),
        errorMessage: tRef.current("settingsCore.notify.corpusDirRemoveFailed"),
      }
    );
  };

  const handlePickSkillDir = () => {
    if (!settings || pickingSkillDir) return;
    setPickingSkillDir(true);
    void pickDirectory({
      title: tRef.current("settingsCore.notify.pickSkillDirTitle"),
      default_path: settings.skill_dirs[settings.skill_dirs.length - 1],
    })
      .then((picked) => (picked ? addSkillDirPath(picked) : undefined))
      .catch((err) =>
        onNotify(tRef.current("settingsCore.notify.openDirPickerFailed", { error: String(err) }))
      )
      .finally(() => setPickingSkillDir(false));
  };

  const handleRemoveSkillDir = (idx: number) => {
    if (!settings || idx === 0) return;
    const removed = settings.skill_dirs[idx];
    void onCommitSettings(
      { ...settings, skill_dirs: settings.skill_dirs.filter((_, i) => i !== idx) },
      {
        successMessage: tRef.current("settingsCore.notify.skillDirRemoved", { path: removed }),
        errorMessage: tRef.current("settingsCore.notify.skillDirRemoveFailed"),
      }
    );
  };

  const handleChangeWidgetIntervalDraft = (raw: string) => {
    setWidgetIntervalDraft(raw);
    if (widgetIntervalTimerRef.current !== null) {
      window.clearTimeout(widgetIntervalTimerRef.current);
      widgetIntervalTimerRef.current = null;
    }
    const parsed = Number(raw);
    if (raw.trim() !== "" && Number.isFinite(parsed) && parsed >= 2 && parsed <= 300) {
      const nextSecs = Math.round(parsed);
      widgetIntervalTimerRef.current = window.setTimeout(() => {
        widgetIntervalTimerRef.current = null;
        void applyAppearancePatch({ widget_page_interval_secs: nextSecs });
      }, 350);
    }
  };

  const handleBlurWidgetIntervalDraft = () => {
    if (!appearance) return;
    if (widgetIntervalTimerRef.current !== null) {
      window.clearTimeout(widgetIntervalTimerRef.current);
      widgetIntervalTimerRef.current = null;
    }
    const parsed = Number(widgetIntervalDraft);
    const clamped =
      widgetIntervalDraft.trim() !== "" && Number.isFinite(parsed)
        ? Math.min(300, Math.max(2, Math.round(parsed)))
        : appearance.widget_page_interval_secs || 8;
    setWidgetIntervalDraft(String(clamped));
    if (clamped !== appearance.widget_page_interval_secs) {
      void applyAppearancePatch({ widget_page_interval_secs: clamped });
    }
  };

  return {
    appearance,
    uiFontCustomOpen,
    setUiFontCustomOpen,
    uiFontCustomDraft,
    setUiFontCustomDraft,
    widgetFontCustomOpen,
    setWidgetFontCustomOpen,
    widgetFontCustomDraft,
    setWidgetFontCustomDraft,
    widgetIntervalDraft,
    storageDirs,
    loadingStorageDirs,
    pickingStorageDir,
    editingStoragePathOpen,
    setEditingStoragePathOpen,
    editingStoragePath,
    setEditingStoragePath,
    pendingDirSwitch,
    setPendingDirSwitch,
    switchingDir,
    pendingRestartNotice,
    restartingApp,
    newCorpusDir,
    setNewCorpusDir,
    newSkillDir,
    setNewSkillDir,
    pickingCorpusDir,
    pickingSkillDir,
    applyAppearancePatch,
    handleRefreshStorageDirs,
    openStorageSwitchModal,
    handlePickStorageDir,
    handleConfirmStorageSwitch,
    handleRestartApp,
    addCorpusDirPath,
    addSkillDirPath,
    handlePickCorpusDir,
    handleRemoveCorpusDir,
    handlePickSkillDir,
    handleRemoveSkillDir,
    handleChangeWidgetIntervalDraft,
    handleBlurWidgetIntervalDraft,
  };
}
