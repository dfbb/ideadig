import { type MouseEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, ArrowRight, Check, CheckCircle2, Circle, FolderSync, Search, X } from "lucide-react";
import { Modal } from "../components/Modal";
import { useI18n, type TranslationKey } from "../i18n";
import { invalidateContentProfileNames } from "../lib/contentProfiles";
import {
  applyTheme,
  applyUiTypography,
  type ThemePreference,
} from "../lib/desktopShell";
import {
  cancelCollectionTask,
  checkChromeBridge,
  checkDitingUpdate,
  clearFetchedActiveSearch,
  clearFetchedFeed,
  clearGeneratedProfileAndWiki,
  cloneContentProfile,
  deleteContentProfile,
  getSettings,
  getStorageDirectories,
  getUiAppearance,
  importContentProfile,
  importOpml,
  listContentProfiles,
  listJobRuns,
  onLocalModelHealthChanged,
  onUiPrefsUpdated,
  pauseContentTranslation,
  pickDirectory,
  restartApp,
  runColdStart,
  saveContentProfile,
  saveContentProfilesConfig,
  saveSettings,
  syncSocialBookmarks,
  triggerContentTranslation,
  triggerPlatformLogin,
  updateStorageDirectory,
  updateUiAppearance,
} from "../lib/ipc";
import type {
  AppStatus,
  ChromeBridgeDiagnostics,
  CollectionTaskKind,
  ContentProfileDto,
  ContentProfilesStateDto,
  ContentTranslationStatus,
  InterestGenerationEvent,
  JobRunRecord,
  SettingsConfig,
  StorageDirectoriesStatus,
  SyncLogEntry,
  SyncProgressEvent,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
} from "../lib/types";
import { FONT_FAMILY_PRESETS } from "../lib/desktopShell";
import {
  CollectionScheduleSubview,
  type PendingResetAction,
} from "./settings/CollectionScheduleSubview";
import { ContentProfilesSubview } from "./settings/ContentProfilesSubview";
import { ModelsConnectionSubview } from "./settings/ModelsConnectionSubview";
import { RecommendationEffectivenessSubview } from "./settings/RecommendationEffectivenessSubview";
import {
  type CollectionTab,
  getLocalizedSettingsSubviews,
  mergeDirtyFlags,
  normalizeDir,
  resolveInitialSubview,
  selectLatestTranslationStatus,
  type SettingsDraftFlags,
  type SettingsSection,
  type SettingsSubviewId,
  type StorageAppearanceTab,
  validateContentProfilesRules,
  validateRecommendationConfig,
} from "./settings/settingsState";
import { StorageAppearanceSubview } from "./settings/StorageAppearanceSubview";

export type { SettingsSection };

interface PendingStorageSwitch {
  currentPath: string;
  defaultPath: string;
  targetPath: string | null;
  requiresRestart: boolean;
  restartIfNeeded: boolean;
}

interface SettingsViewProps {
  isActive?: boolean;
  onDirtyChange: (dirty: boolean) => void;
  theme: ThemePreference;
  hasOtherDrafts: boolean;
  onBridgeStatusChange?: (connected: boolean) => void;
  onSettingsSaved?: () => void;
  onFetchedFeedCleared?: () => void;
  onProfileWikiCleared?: () => void;
  onStorageDirectorySwitched?: (
    status: AppStatus,
    settings: SettingsConfig,
    message?: string
  ) => void;
  onNotify: (msg: string) => void;
  status?: AppStatus | null;
  syncing?: boolean;
  activeSearchRunning?: boolean;
  bookmarkSyncRunning?: boolean;
  liveProgress?: SyncProgressEvent | null;
  liveActiveSearchProgress?: SyncProgressEvent | null;
  liveBookmarkProgress?: SyncProgressEvent | null;
  liveInterestProgress?: InterestGenerationEvent | null;
  liveTranslation?: ContentTranslationStatus | null;
  syncLogs?: SyncLogEntry[];
  refreshToken?: number;
  onClearSyncLogs?: () => void;
  onTriggerRssSync?: () => void;
  onTriggerActiveSearch?: () => void;
  onTriggerBookmarkSync?: (resetExisting?: boolean) => Promise<void> | void;
  initialSection?: SettingsSection | null;
  onConsumeInitialSection?: () => void;
}

function isPresetFontFamily(value: string): boolean {
  return FONT_FAMILY_PRESETS.some((p) => p.value === value);
}

const AUTO_SAVE_DEBOUNCE_MS = 500;

const SETTINGS_SEARCH_SPECS: Array<{
  id: string;
  labelKey: TranslationKey;
  subview: SettingsSubviewId;
  collectionTab?: CollectionTab;
  storageTab?: StorageAppearanceTab;
  keywordsKey: TranslationKey;
}> = [
  { id: "q-rss", labelKey: "settingsCore.search.rss.label", subview: "collection", collectionTab: "sources", keywordsKey: "settingsCore.search.rss.keywords" },
  { id: "q-search", labelKey: "settingsCore.search.search.label", subview: "collection", collectionTab: "sources", keywordsKey: "settingsCore.search.search.keywords" },
  { id: "q-browser", labelKey: "settingsCore.search.browser.label", subview: "collection", collectionTab: "sources", keywordsKey: "settingsCore.search.browser.keywords" },
  { id: "q-progress", labelKey: "settingsCore.search.progress.label", subview: "collection", collectionTab: "progress", keywordsKey: "settingsCore.search.progress.keywords" },
  { id: "q-schedule", labelKey: "settingsCore.search.schedule.label", subview: "collection", collectionTab: "schedule", keywordsKey: "settingsCore.search.schedule.keywords" },
  { id: "q-models", labelKey: "settingsCore.search.models.label", subview: "models", keywordsKey: "settingsCore.search.models.keywords" },
  { id: "q-profiles", labelKey: "settingsCore.search.profiles.label", subview: "content_profiles", keywordsKey: "settingsCore.search.profiles.keywords" },
  { id: "q-persona", labelKey: "settingsCore.search.persona.label", subview: "content_profiles", keywordsKey: "settingsCore.search.persona.keywords" },
  { id: "q-eff", labelKey: "settingsCore.search.eff.label", subview: "recommendation", keywordsKey: "settingsCore.search.eff.keywords" },
  { id: "q-weights", labelKey: "settingsCore.search.weights.label", subview: "recommendation", keywordsKey: "settingsCore.search.weights.keywords" },
  { id: "q-storage", labelKey: "settingsCore.search.storage.label", subview: "storage_appearance", storageTab: "corpus", keywordsKey: "settingsCore.search.storage.keywords" },
  { id: "q-appearance", labelKey: "settingsCore.search.appearance.label", subview: "storage_appearance", storageTab: "appearance", keywordsKey: "settingsCore.search.appearance.keywords" },
];

export function SettingsView({
  isActive = true,
  onDirtyChange,
  theme,
  hasOtherDrafts,
  onBridgeStatusChange,
  onSettingsSaved,
  onFetchedFeedCleared,
  onProfileWikiCleared,
  onStorageDirectorySwitched,
  onNotify,
  status = null,
  syncing = false,
  activeSearchRunning = false,
  bookmarkSyncRunning = false,
  liveProgress = null,
  liveActiveSearchProgress = null,
  liveBookmarkProgress = null,
  liveInterestProgress = null,
  liveTranslation = null,
  syncLogs = [],
  refreshToken = 0,
  onClearSyncLogs,
  onTriggerRssSync,
  onTriggerActiveSearch,
  onTriggerBookmarkSync,
  initialSection = null,
  onConsumeInitialSection,
}: SettingsViewProps) {
  const { t } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
  const localizedSubviews = useMemo(() => getLocalizedSettingsSubviews(t), [t]);
  const initialRoute = resolveInitialSubview(initialSection);
  const [subview, setSubview] = useState<SettingsSubviewId>(initialRoute.subview);
  const [collectionTab, setCollectionTab] = useState<CollectionTab>(
    initialRoute.collectionTab ?? "sources"
  );
  const [storageTab, setStorageTab] = useState<StorageAppearanceTab>(
    initialRoute.storageTab ?? "corpus"
  );
  const subviewRef = useRef(subview);
  subviewRef.current = subview;

  // Core settings state & serialized auto-save queue
  const [settings, setSettings] = useState<SettingsConfig | null>(null);
  const settingsRef = useRef<SettingsConfig | null>(null);
  settingsRef.current = settings;
  const [loadingSettings, setLoadingSettings] = useState(true);
  const editVersion = useRef(0);
  const settingsSaveQueue = useRef<Promise<boolean>>(Promise.resolve(true));
  const settingsDebounceTimerRef = useRef<number | null>(null);
  const pendingSettingsDebounceRef = useRef(false);
  const [pendingSettingsDebounce, setPendingSettingsDebounce] = useState(false);
  const pendingSettingsSavesRef = useRef(0);
  const [pendingSettingsSaves, setPendingSettingsSaves] = useState(0);
  const [autoSaveBanner, setAutoSaveBanner] = useState<"idle" | "saved" | "error">("idle");
  const autoSaveBannerTimerRef = useRef<number | null>(null);

  const recValid = useMemo(
    () => (settings ? validateRecommendationConfig(settings.recommendation, t).valid : true),
    [settings, t]
  );
  const settingsDirty = pendingSettingsDebounce || pendingSettingsSaves > 0 || !recValid;
  const settingsDirtyRef = useRef(false);
  settingsDirtyRef.current = settingsDirty;

  const markAutoSaved = useCallback(() => {
    setAutoSaveBanner("saved");
    if (autoSaveBannerTimerRef.current !== null) {
      window.clearTimeout(autoSaveBannerTimerRef.current);
    }
    autoSaveBannerTimerRef.current = window.setTimeout(() => {
      autoSaveBannerTimerRef.current = null;
      setAutoSaveBanner((cur) => (cur === "saved" ? "idle" : cur));
    }, 2400);
  }, []);

  // Appearance state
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

  // Content profiles state & serialized rules auto-save queue
  const [contentProfiles, setContentProfiles] = useState<ContentProfilesStateDto | null>(null);
  const contentProfilesRef = useRef<ContentProfilesStateDto | null>(null);
  contentProfilesRef.current = contentProfiles;
  const [savedContentProfiles, setSavedContentProfiles] = useState<ContentProfilesStateDto | null>(
    null
  );
  const savedContentProfilesRef = useRef<ContentProfilesStateDto | null>(null);
  savedContentProfilesRef.current = savedContentProfiles;
  const [selectedContentProfileId, setSelectedContentProfileId] = useState<string | null>(null);
  const [loadingContentProfiles, setLoadingContentProfiles] = useState(false);
  const contentProfilesLoadedRef = useRef(false);
  const contentProfilesList = savedContentProfiles?.profiles ?? contentProfiles?.profiles ?? [];
  const cpEditVersion = useRef(0);
  const cpSaveQueue = useRef<Promise<boolean>>(Promise.resolve(true));
  const cpDebounceTimerRef = useRef<number | null>(null);
  const pendingCpDebounceRef = useRef(false);
  const [pendingCpDebounce, setPendingCpDebounce] = useState(false);
  const [pendingCpSaves, setPendingCpSaves] = useState(0);
  const cpValidation = useMemo(
    () =>
      contentProfiles
        ? validateContentProfilesRules(contentProfiles, t)
        : { valid: true, error: null },
    [contentProfiles, t]
  );
  const contentProfilesModified = pendingCpDebounce || pendingCpSaves > 0 || !cpValidation.valid;
  const contentProfilesModifiedRef = useRef(false);
  contentProfilesModifiedRef.current = contentProfilesModified;

  // Collection / Chrome / Jobs state
  const [chromeDiag, setChromeDiag] = useState<ChromeBridgeDiagnostics | null>(null);
  const [jobRuns, setJobRuns] = useState<JobRunRecord[]>([]);
  const [loadingJobs, setLoadingJobs] = useState(false);
  const [jobsLoaded, setJobsLoaded] = useState(false);
  const [checkingChrome, setCheckingChrome] = useState(false);
  const [checkingDitingUpdate, setCheckingDitingUpdate] = useState(false);
  const [coldStarting, setColdStarting] = useState(false);
  const [startingBookmarkSync, setStartingBookmarkSync] = useState(false);
  const [clearingFetched, setClearingFetched] = useState(false);
  const [clearingActiveSearch, setClearingActiveSearch] = useState(false);
  const [clearingProfileWiki, setClearingProfileWiki] = useState(false);
  const [cancellingTask, setCancellingTask] = useState<CollectionTaskKind | null>(null);
  const [pendingResetAction, setPendingResetAction] = useState<PendingResetAction | null>(null);
  const [translationActionPending, setTranslationActionPending] = useState(false);
  const [translationIdleHint, setTranslationIdleHint] = useState(false);
  const translationIdleTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (translationIdleTimerRef.current !== null) {
        window.clearTimeout(translationIdleTimerRef.current);
      }
    };
  }, []);

  const translationStatus = selectLatestTranslationStatus(
    status?.content_translation ?? null,
    liveTranslation
  );

  // Storage / Corpus / Skills state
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

  const saving = pendingSettingsSaves > 0 || pendingCpSaves > 0;
  const dirtyFlags: SettingsDraftFlags = {
    collection: false,
    models: false,
    content_profiles: !cpValidation.valid || pendingCpDebounce,
    recommendation: !recValid,
    storage_appearance:
      Boolean(newCorpusDir) || Boolean(newSkillDir) || editingStoragePathOpen,
  };
  const hasDraft = mergeDirtyFlags(dirtyFlags) || pendingSettingsDebounce || saving;
  useEffect(() => {
    onDirtyChange(hasDraft);
  }, [hasDraft, onDirtyChange]);

  const isInterestRunning = coldStarting || Boolean(status?.interest_gen_running);
  const isRssSyncing = syncing || Boolean(status?.syncing);
  const isActiveSearching = activeSearchRunning || Boolean(status?.active_search_running);
  const syncingBookmarks =
    startingBookmarkSync || bookmarkSyncRunning || Boolean(status?.bookmark_sync_running);
  const anyCollectionRunning = Boolean(
    isInterestRunning || isRssSyncing || isActiveSearching || syncingBookmarks || switchingDir
  );

  const pruneStaleProfileRoutes = useCallback((profiles: ContentProfileDto[]) => {
    const knownIds = new Set(profiles.map((p) => p.id));
    setSettings((prev) => {
      if (!prev) return prev;
      const hasStaleRss = prev.rss_feeds.some(
        (f) => f.profile_route && !knownIds.has(f.profile_route)
      );
      const hasStaleSearch = prev.active_search_platforms.some(
        (p) => p.profile_route && !knownIds.has(p.profile_route)
      );
      if (!hasStaleRss && !hasStaleSearch) return prev;
      return {
        ...prev,
        rss_feeds: hasStaleRss
          ? prev.rss_feeds.map((f) =>
              f.profile_route && !knownIds.has(f.profile_route) ? { ...f, profile_route: null } : f
            )
          : prev.rss_feeds,
        active_search_platforms: hasStaleSearch
          ? prev.active_search_platforms.map((p) =>
              p.profile_route && !knownIds.has(p.profile_route) ? { ...p, profile_route: null } : p
            )
          : prev.active_search_platforms,
      };
    });
  }, []);

  const applyContentProfilesServerState = useCallback(
    (
      next: ContentProfilesStateDto,
      preferredSelectedId?: string | null,
      invalidateCache = true
    ) => {
      contentProfilesLoadedRef.current = true;
      setSavedContentProfiles(next);
      setContentProfiles(next);
      setSelectedContentProfileId((prev) => {
        if (preferredSelectedId && next.profiles.some((p) => p.id === preferredSelectedId)) {
          return preferredSelectedId;
        }
        if (prev && next.profiles.some((p) => p.id === prev)) return prev;
        return next.profiles[0]?.id ?? null;
      });
      pruneStaleProfileRoutes(next.profiles);
      if (invalidateCache) invalidateContentProfileNames();
    },
    [pruneStaleProfileRoutes]
  );

  // Load content profiles for profile settings & source routing dropdowns
  useEffect(() => {
    if (!isActive) return;
    let cancelled = false;
    if (!contentProfilesLoadedRef.current) setLoadingContentProfiles(true);
    listContentProfiles()
      .then((res) => {
        if (cancelled) return;
        pruneStaleProfileRoutes(res.profiles);
        if (!contentProfilesModifiedRef.current) {
          applyContentProfilesServerState(res, undefined, false);
        }
      })
      .catch((err) => {
        if (!cancelled && subviewRef.current === "content_profiles") {
          onNotify(tRef.current("settingsCore.notify.loadProfilesFailed", { error: String(err) }));
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingContentProfiles(false);
      });
    return () => {
      cancelled = true;
    };
  }, [isActive, refreshToken, onNotify, pruneStaleProfileRoutes, applyContentProfilesServerState]);

  // Refresh bookmark platform stats & RSS sync timestamps on track completion
  const mountedAtRefresh = useRef(refreshToken);
  useEffect(() => {
    if (refreshToken === mountedAtRefresh.current) return;
    let cancelled = false;
    getSettings()
      .then((fresh) => {
        if (cancelled) return;
        const feeds = new Map(fresh.rss_feeds.map((f) => [f.id, f]));
        setSettings((prev) =>
          prev
            ? {
                ...prev,
                bookmark_platform_stats: fresh.bookmark_platform_stats,
                rss_feeds: prev.rss_feeds.map((f) => {
                  const updated = feeds.get(f.id);
                  return updated
                    ? {
                        ...f,
                        last_sync_at: updated.last_sync_at,
                        last_error: updated.last_error,
                        profile_route: !settingsDirtyRef.current
                          ? updated.profile_route
                          : (f.profile_route ?? updated.profile_route),
                      }
                    : f;
                }),
              }
            : fresh
        );
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [refreshToken]);

  // Load settings, appearance & subscribe to updates
  useEffect(() => {
    let cancelled = false;
    setLoadingSettings(true);
    getSettings()
      .then((cfg) => {
        if (!cancelled) setSettings(cfg);
      })
      .catch((err) => {
        if (!cancelled) {
          onNotify(tRef.current("settingsCore.notify.loadSettingsFailed", { error: String(err) }));
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingSettings(false);
      });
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
    let unlistenLocalHealth: (() => void) | null = null;
    onLocalModelHealthChanged(() => {
      if (cancelled) return;
      const versionAtStart = editVersion.current;
      getSettings()
        .then((fresh) => {
          if (cancelled) return;
          if (!settingsDirtyRef.current && versionAtStart === editVersion.current) {
            setSettings(fresh);
          } else {
            setSettings((prev) =>
              prev
                ? {
                    ...prev,
                    local_llm_available: fresh.local_llm_available,
                    local_llm_last_error: fresh.local_llm_last_error,
                    local_asr_available: fresh.local_asr_available,
                    local_asr_last_error: fresh.local_asr_last_error,
                    free_service_health: fresh.free_service_health,
                  }
                : fresh
            );
          }
        })
        .catch(() => {});
    }).then((stop) => {
      if (cancelled) stop();
      else unlistenLocalHealth = stop;
    });
    return () => {
      cancelled = true;
      unlistenPrefs?.();
      unlistenLocalHealth?.();
      if (widgetIntervalTimerRef.current !== null) {
        window.clearTimeout(widgetIntervalTimerRef.current);
        widgetIntervalTimerRef.current = null;
      }
    };
  }, [onNotify]);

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

  const chromeCheckSeq = useRef(0);
  const runChromeCheck = useCallback(async () => {
    const seq = ++chromeCheckSeq.current;
    setCheckingChrome(true);
    try {
      const diag = await checkChromeBridge();
      if (seq !== chromeCheckSeq.current) return;
      setChromeDiag(diag);
      onBridgeStatusChange?.(diag.connected);
    } catch (err) {
      if (seq === chromeCheckSeq.current) {
        onNotify(tRef.current("settingsCore.notify.checkChromeFailed", { error: String(err) }));
      }
    } finally {
      if (seq === chromeCheckSeq.current) setCheckingChrome(false);
    }
  }, [onBridgeStatusChange, onNotify]);

  useEffect(() => {
    if (!isActive || subview !== "collection" || collectionTab !== "sources") return;
    void runChromeCheck();
    return () => {
      ++chromeCheckSeq.current;
    };
  }, [isActive, subview, collectionTab, runChromeCheck]);

  const pendingScrollChromeDiagRef = useRef(false);
  const initialSectionMountedRef = useRef(false);
  useEffect(() => {
    const alreadyMounted = initialSectionMountedRef.current;
    initialSectionMountedRef.current = true;
    if (!initialSection) return;
    const route = resolveInitialSubview(initialSection);
    const stayedOnSources =
      alreadyMounted &&
      isActive &&
      subview === "collection" &&
      collectionTab === "sources" &&
      initialSection === "sources";
    setSubview(route.subview);
    if (route.collectionTab) setCollectionTab(route.collectionTab);
    if (route.storageTab) setStorageTab(route.storageTab);
    if (initialSection === "sources") {
      pendingScrollChromeDiagRef.current = true;
      if (stayedOnSources) void runChromeCheck();
    }
    onConsumeInitialSection?.();
  }, [initialSection, isActive, subview, collectionTab, runChromeCheck, onConsumeInitialSection]);

  useEffect(() => {
    if (
      subview !== "collection" ||
      collectionTab !== "sources" ||
      !settings ||
      !pendingScrollChromeDiagRef.current
    ) {
      return;
    }
    pendingScrollChromeDiagRef.current = false;
    window.requestAnimationFrame(() => {
      document
        .getElementById("chrome-bridge-diagnostics")
        ?.scrollIntoView({ behavior: "smooth", block: "start" });
    });
  }, [subview, collectionTab, settings]);

  // Lazy load job run logs
  useEffect(() => {
    if (subview !== "collection" || collectionTab !== "schedule" || jobsLoaded) return;
    let cancelled = false;
    setLoadingJobs(true);
    listJobRuns(25)
      .then((runs) => {
        if (!cancelled) {
          setJobRuns(runs);
          setJobsLoaded(true);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          onNotify(tRef.current("settingsCore.notify.loadJobsFailed", { error: String(err) }));
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingJobs(false);
      });
    return () => {
      cancelled = true;
    };
  }, [subview, collectionTab, jobsLoaded, onNotify]);

  // Lazy load storage dirs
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
  }, [subview, storageTab, storageDirsLoaded, onNotify]);

  // Content Profile auto-save & direct modal handlers
  const commitContentProfilesRules = useCallback(
    async (
      next: ContentProfilesStateDto,
      opts?: { successMessage?: string }
    ): Promise<boolean> => {
      if (cpDebounceTimerRef.current !== null) {
        window.clearTimeout(cpDebounceTimerRef.current);
        cpDebounceTimerRef.current = null;
      }
      pendingCpDebounceRef.current = false;
      setPendingCpDebounce(false);

      const version = ++cpEditVersion.current;
      contentProfilesRef.current = next;
      setContentProfiles(next);

      const validation = validateContentProfilesRules(next, tRef.current);
      if (!validation.valid) {
        return false;
      }

      setPendingCpSaves((n) => n + 1);
      const run = cpSaveQueue.current.then(async () => {
        try {
          const saved = await saveContentProfilesConfig(next);
          if (version === cpEditVersion.current) {
            applyContentProfilesServerState(saved, undefined, true);
            markAutoSaved();
          } else {
            savedContentProfilesRef.current = saved;
            setSavedContentProfiles(saved);
            invalidateContentProfileNames();
          }
          if (opts?.successMessage) onNotify(opts.successMessage);
          return true;
        } catch (err) {
          setAutoSaveBanner("error");
          onNotify(
            tRef.current("settingsCore.notify.autoSaveProfilesFailed", { error: String(err) })
          );
          if (version === cpEditVersion.current && savedContentProfilesRef.current) {
            setContentProfiles(savedContentProfilesRef.current);
          }
          return false;
        } finally {
          setPendingCpSaves((n) => Math.max(0, n - 1));
        }
      });
      cpSaveQueue.current = run.then(
        (ok) => ok,
        () => false
      );
      return run;
    },
    [applyContentProfilesServerState, markAutoSaved, onNotify]
  );

  const scheduleContentProfilesRulesSave = useCallback(
    (next: ContentProfilesStateDto) => {
      cpEditVersion.current += 1;
      contentProfilesRef.current = next;
      setContentProfiles(next);

      if (cpDebounceTimerRef.current !== null) {
        window.clearTimeout(cpDebounceTimerRef.current);
        cpDebounceTimerRef.current = null;
      }
      if (!validateContentProfilesRules(next, tRef.current).valid) {
        pendingCpDebounceRef.current = false;
        setPendingCpDebounce(false);
        return;
      }
      pendingCpDebounceRef.current = true;
      setPendingCpDebounce(true);
      cpDebounceTimerRef.current = window.setTimeout(() => {
        cpDebounceTimerRef.current = null;
        if (!pendingCpDebounceRef.current || !contentProfilesRef.current) return;
        void commitContentProfilesRules(contentProfilesRef.current);
      }, AUTO_SAVE_DEBOUNCE_MS);
    },
    [commitContentProfilesRules]
  );

  const flushContentProfilesRulesSave = useCallback(async (): Promise<boolean> => {
    if (cpDebounceTimerRef.current !== null) {
      window.clearTimeout(cpDebounceTimerRef.current);
      cpDebounceTimerRef.current = null;
    }
    if (pendingCpDebounceRef.current && contentProfilesRef.current) {
      return commitContentProfilesRules(contentProfilesRef.current);
    }
    return cpSaveQueue.current;
  }, [commitContentProfilesRules]);

  const handleSaveContentProfilePrompts = useCallback(
    async (
      id: string,
      patch: Partial<Pick<ContentProfileDto, "match_md" | "analysis_md" | "enrichment_md">>
    ): Promise<void> => {
      const current = contentProfilesRef.current;
      const target = current?.profiles.find((p) => p.id === id);
      if (!target) {
        throw new Error(tRef.current("settingsCore.notify.profileNotFound"));
      }
      await flushContentProfilesRulesSave();
      setPendingCpSaves((n) => n + 1);
      try {
        const updated = await saveContentProfile({
          id: target.id,
          match_md: patch.match_md ?? target.match_md,
          analysis_md: patch.analysis_md ?? target.analysis_md,
          enrichment_md: patch.enrichment_md ?? target.enrichment_md,
        });
        applyContentProfilesServerState(updated, id, true);
        markAutoSaved();
        onNotify(
          tRef.current("settingsCore.notify.promptSaved", {
            name: target.display_name || target.name,
          })
        );
      } catch (err) {
        setAutoSaveBanner("error");
        onNotify(tRef.current("settingsCore.notify.promptSaveFailed", { error: String(err) }));
        throw err;
      } finally {
        setPendingCpSaves((n) => Math.max(0, n - 1));
      }
    },
    [applyContentProfilesServerState, flushContentProfilesRulesSave, markAutoSaved, onNotify]
  );

  const handleCloneContentProfile = async (sourceId: string, newId: string, newName: string) => {
    const flushed = await flushContentProfilesRulesSave();
    const current = contentProfilesRef.current;
    if (!flushed || !current || !validateContentProfilesRules(current, tRef.current).valid) {
      throw new Error(tRef.current("settingsCore.notify.fixProfileBeforeClone"));
    }
    const updated = await cloneContentProfile(sourceId, newId, newName);
    applyContentProfilesServerState(updated, newId);
    onNotify(t("settingsCore.notify.profileCloned", { name: newName }));
  };

  const handleDeleteContentProfile = async (id: string) => {
    await flushContentProfilesRulesSave();
    const target = contentProfilesRef.current?.profiles.find((p) => p.id === id);
    try {
      const updated = await deleteContentProfile(id);
      applyContentProfilesServerState(updated);
      onNotify(
        target?.origin === "override"
          ? t("settingsCore.notify.profileRestored", {
              name: target.display_name || target.name,
            })
          : t("settingsCore.notify.profileDeleted", { name: target?.display_name || id })
      );
    } catch (err) {
      onNotify(t("settingsCore.notify.profileDeleteFailed", { error: String(err) }));
      throw err;
    }
  };

  const handleImportContentProfile = async () => {
    await flushContentProfilesRulesSave();
    let dir: string | null = null;
    try {
      dir = await pickDirectory({ title: t("settingsCore.notify.pickProfileDirTitle") });
    } catch (err) {
      onNotify(t("settingsCore.notify.pickDirFailed", { error: String(err) }));
      return;
    }
    if (!dir) return;
    const prevIds = new Set((contentProfilesRef.current?.profiles ?? []).map((p) => p.id));
    try {
      const updated = await importContentProfile(dir);
      const added = updated.profiles.find((p) => !prevIds.has(p.id));
      applyContentProfilesServerState(updated, added?.id);
      onNotify(
        added
          ? t("settingsCore.notify.profileImported", {
              name: added.display_name || added.name,
            })
          : t("settingsCore.notify.profileImportedOverride")
      );
    } catch (err) {
      onNotify(t("settingsCore.notify.profileImportFailed", { error: String(err) }));
    }
  };

  // Unified serialized settings auto-save handler
  const commitSettings = useCallback(
    async (
      next: SettingsConfig,
      opts?: { successMessage?: string; errorMessage?: string }
    ): Promise<boolean> => {
      if (settingsDebounceTimerRef.current !== null) {
        window.clearTimeout(settingsDebounceTimerRef.current);
        settingsDebounceTimerRef.current = null;
      }
      pendingSettingsDebounceRef.current = false;
      setPendingSettingsDebounce(false);

      const version = ++editVersion.current;
      settingsRef.current = next;
      setSettings(next);

      const recValidation = validateRecommendationConfig(next.recommendation, tRef.current);
      if (!recValidation.valid) {
        return false;
      }

      const clamped: SettingsConfig = {
        ...next,
        theme,
        max_bookmarks_per_platform: Math.max(1, Math.min(500, next.max_bookmarks_per_platform)),
      };

      pendingSettingsSavesRef.current += 1;
      setPendingSettingsSaves(pendingSettingsSavesRef.current);
      const run = settingsSaveQueue.current.then(async () => {
        try {
          const saved = await saveSettings(clamped);
          if (version === editVersion.current) {
            settingsRef.current = saved;
            setSettings(saved);
            markAutoSaved();
          }
          if (opts?.successMessage) onNotify(opts.successMessage);
          onSettingsSaved?.();
          return true;
        } catch (err) {
          setAutoSaveBanner("error");
          onNotify(
            tRef.current("settingsCore.notify.errorWithDetail", {
              message: opts?.errorMessage ?? tRef.current("settingsCore.notify.autoSaveSettingsFailed"),
              error: String(err),
            })
          );
          if (version === editVersion.current) {
            getSettings()
              .then((fresh) => {
                if (version === editVersion.current) {
                  settingsRef.current = fresh;
                  setSettings(fresh);
                }
              })
              .catch(() => {});
          }
          return false;
        } finally {
          pendingSettingsSavesRef.current = Math.max(0, pendingSettingsSavesRef.current - 1);
          setPendingSettingsSaves(pendingSettingsSavesRef.current);
        }
      });
      settingsSaveQueue.current = run.then(
        (ok) => ok,
        () => false
      );
      return run;
    },
    [markAutoSaved, onNotify, onSettingsSaved, theme]
  );

  const scheduleSettingsSave = useCallback(
    (next: SettingsConfig) => {
      editVersion.current += 1;
      settingsRef.current = next;
      setSettings(next);

      if (settingsDebounceTimerRef.current !== null) {
        window.clearTimeout(settingsDebounceTimerRef.current);
        settingsDebounceTimerRef.current = null;
      }
      if (!validateRecommendationConfig(next.recommendation, tRef.current).valid) {
        pendingSettingsDebounceRef.current = false;
        setPendingSettingsDebounce(false);
        return;
      }
      pendingSettingsDebounceRef.current = true;
      setPendingSettingsDebounce(true);
      settingsDebounceTimerRef.current = window.setTimeout(() => {
        settingsDebounceTimerRef.current = null;
        if (!pendingSettingsDebounceRef.current || !settingsRef.current) return;
        void commitSettings(settingsRef.current);
      }, AUTO_SAVE_DEBOUNCE_MS);
    },
    [commitSettings]
  );

  const flushSettingsSave = useCallback(() => {
    if (settingsDebounceTimerRef.current !== null) {
      window.clearTimeout(settingsDebounceTimerRef.current);
      settingsDebounceTimerRef.current = null;
    }
    if (pendingSettingsDebounceRef.current && settingsRef.current) {
      void commitSettings(settingsRef.current);
    }
  }, [commitSettings]);

  // Flush pending debounced edits immediately when leaving Settings view
  useEffect(() => {
    if (!isActive) {
      flushSettingsSave();
      void flushContentProfilesRulesSave();
    }
  }, [isActive, flushSettingsSave, flushContentProfilesRulesSave]);

  // Flush any pending debounced edits on unmount
  useEffect(() => {
    return () => {
      if (autoSaveBannerTimerRef.current !== null) {
        window.clearTimeout(autoSaveBannerTimerRef.current);
      }
      if (settingsDebounceTimerRef.current !== null) {
        window.clearTimeout(settingsDebounceTimerRef.current);
        settingsDebounceTimerRef.current = null;
      }
      if (pendingSettingsDebounceRef.current && settingsRef.current) {
        const snap = settingsRef.current;
        if (validateRecommendationConfig(snap.recommendation, tRef.current).valid) {
          void saveSettings({
            ...snap,
            max_bookmarks_per_platform: Math.max(1, Math.min(500, snap.max_bookmarks_per_platform)),
          }).catch(() => {});
        }
      }
      if (cpDebounceTimerRef.current !== null) {
        window.clearTimeout(cpDebounceTimerRef.current);
        cpDebounceTimerRef.current = null;
      }
      if (pendingCpDebounceRef.current && contentProfilesRef.current) {
        const snap = contentProfilesRef.current;
        if (validateContentProfilesRules(snap, tRef.current).valid) {
          void saveContentProfilesConfig(snap).catch(() => {});
        }
      }
    };
  }, []);

  // Collection handlers
  const handleOpmlFile = async (file: File) => {
    try {
      const xml = await file.text();
      const res = await importOpml({ opml_xml: xml });
      const fresh = await getSettings();
      setSettings((prev) => (prev ? { ...prev, rss_feeds: fresh.rss_feeds } : fresh));
      onNotify(
        t("settingsCore.notify.opmlImported", {
          imported: res.imported_count,
          total: res.total_feeds,
        })
      );
    } catch (err) {
      onNotify(t("settingsCore.notify.opmlImportFailed", { error: String(err) }));
    }
  };

  const handleCheckDitingUpdate = async () => {
    if (checkingDitingUpdate) return;
    setCheckingDitingUpdate(true);
    try {
      const res = await checkDitingUpdate({ apply: true });
      onNotify(res.message);
      await runChromeCheck();
    } catch (err) {
      onNotify(t("settingsCore.notify.ditingUpdateFailed", { error: String(err) }));
    } finally {
      setCheckingDitingUpdate(false);
    }
  };

  const handleRefreshJobs = async () => {
    setLoadingJobs(true);
    try {
      setJobRuns(await listJobRuns(25));
      setJobsLoaded(true);
    } catch (err) {
      onNotify(t("settingsCore.notify.refreshJobsFailed", { error: String(err) }));
    } finally {
      setLoadingJobs(false);
    }
  };

  const handlePlatformLogin = async (platform: string) => {
    try {
      const res = await triggerPlatformLogin({ platform });
      onNotify(res.message);
      const diag = await checkChromeBridge();
      setChromeDiag(diag);
      onBridgeStatusChange?.(diag.connected);
    } catch (err) {
      onNotify(t("settingsCore.notify.platformLoginFailed", { error: String(err) }));
    }
  };

  const handleCancelTask = async (task: CollectionTaskKind) => {
    if (cancellingTask === task) return;
    setCancellingTask(task);
    try {
      const res = await cancelCollectionTask({ task });
      onNotify(res.message);
      onSettingsSaved?.();
    } catch (err) {
      onNotify(t("settingsCore.notify.cancelTaskFailed", { error: String(err) }));
    } finally {
      setCancellingTask((prev) => (prev === task ? null : prev));
    }
  };

  const handleColdStart = async (resetExisting = false) => {
    if (!settings || coldStarting) return;
    setColdStarting(true);
    try {
      const res = await runColdStart({
        corpus_dirs: settings.corpus_dirs,
        include_bookmarks: true,
        bookmark_platforms: settings.bookmark_platforms
          .filter((p) => p.enabled)
          .map((p) => p.platform),
        max_bookmarks_per_platform: Math.min(500, settings.max_bookmarks_per_platform),
        reset_existing: resetExisting,
      });
      onNotify(
        t(
          resetExisting
            ? "settingsCore.notify.coldStartResetDone"
            : "settingsCore.notify.coldStartDone",
          {
            docs: res.ingested_docs,
            bookmarks: res.bookmark_items,
            wikiPages: res.wiki_pages_created,
          }
        )
      );
      const [runs, freshSettings] = await Promise.all([
        listJobRuns(25),
        getSettings().catch(() => null),
      ]);
      setJobRuns(runs);
      if (freshSettings) {
        setSettings((prev) =>
          prev
            ? {
                ...prev,
                bookmark_platform_stats: freshSettings.bookmark_platform_stats,
                corpus_dirs: freshSettings.corpus_dirs,
              }
            : freshSettings
        );
      }
    } catch (err) {
      onNotify(t("settingsCore.notify.coldStartFailed", { error: String(err) }));
    } finally {
      setColdStarting(false);
    }
  };

  const handleSyncBookmarks = async (resetExisting = false) => {
    if (syncingBookmarks) return;
    setStartingBookmarkSync(true);
    try {
      if (onTriggerBookmarkSync) {
        await onTriggerBookmarkSync(resetExisting);
      } else {
        const res = await syncSocialBookmarks(resetExisting ? { reset_existing: true } : undefined);
        onNotify(res.message);
      }
    } catch (err) {
      onNotify(t("app.bookmarkSyncStartFailed", { error: String(err) }));
    } finally {
      setStartingBookmarkSync(false);
    }
  };

  const handleTriggerTranslation = useCallback(async () => {
    if (translationActionPending || translationStatus?.phase === "running" || switchingDir) {
      return;
    }
    setTranslationActionPending(true);
    try {
      const res = await triggerContentTranslation();
      onNotify(res.message);
      if (translationIdleTimerRef.current !== null) {
        window.clearTimeout(translationIdleTimerRef.current);
        translationIdleTimerRef.current = null;
      }
      if (res.pending === 0) {
        setTranslationIdleHint(true);
        translationIdleTimerRef.current = window.setTimeout(() => {
          setTranslationIdleHint(false);
          translationIdleTimerRef.current = null;
        }, 3000);
      } else {
        setTranslationIdleHint(false);
      }
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.translationStartFailed", { error: String(err) }));
    } finally {
      setTranslationActionPending(false);
    }
  }, [translationActionPending, translationStatus?.phase, switchingDir, onNotify]);

  const handlePauseTranslation = useCallback(async () => {
    if (translationActionPending) return;
    setTranslationActionPending(true);
    try {
      const res = await pauseContentTranslation();
      onNotify(res.message);
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.translationPauseFailed", { error: String(err) }));
    } finally {
      setTranslationActionPending(false);
    }
  }, [translationActionPending, onNotify]);

  const openResetIfIdle = (e: MouseEvent<HTMLButtonElement>, action: PendingResetAction) => {
    e.preventDefault();
    e.stopPropagation();
    if (syncingBookmarks || coldStarting || isRssSyncing || isActiveSearching || status?.interest_gen_running) {
      return;
    }
    setPendingResetAction(action);
  };

  const handleConfirmResetAction = async () => {
    const action = pendingResetAction;
    if (!action) return;
    setPendingResetAction(null);
    if (action === "bookmarks") {
      await handleSyncBookmarks(true);
    } else if (action === "fetched_feed") {
      if (clearingFetched || isRssSyncing || switchingDir) return;
      setClearingFetched(true);
      try {
        const res = await clearFetchedFeed();
        setSettings((prev) =>
          prev
            ? {
                ...prev,
                rss_feeds: prev.rss_feeds.map((f) => ({ ...f, last_sync_at: null, last_error: null })),
              }
            : prev
        );
        onFetchedFeedCleared?.();
        onNotify(
          t("settingsCore.notify.rssCleared", {
            items: res.deleted_items,
            sources: res.reset_rss_sources,
          })
        );
      } catch (err) {
        onNotify(t("settingsCore.notify.rssClearFailed", { error: String(err) }));
      } finally {
        setClearingFetched(false);
      }
    } else if (action === "fetched_active_search") {
      if (clearingActiveSearch || isActiveSearching || switchingDir) return;
      setClearingActiveSearch(true);
      try {
        const res = await clearFetchedActiveSearch();
        onFetchedFeedCleared?.();
        onNotify(t("settingsCore.notify.activeSearchCleared", { items: res.deleted_items }));
      } catch (err) {
        onNotify(t("settingsCore.notify.activeSearchClearFailed", { error: String(err) }));
      } finally {
        setClearingActiveSearch(false);
      }
    } else if (action === "clear_profile_wiki") {
      if (clearingProfileWiki || anyCollectionRunning) return;
      setClearingProfileWiki(true);
      try {
        const res = await clearGeneratedProfileAndWiki();
        if (onProfileWikiCleared) onProfileWikiCleared();
        else onFetchedFeedCleared?.();
        onNotify(
          t("settingsCore.notify.profileWikiCleared", {
            docs: res.cleared_watched_docs,
            keywords: res.preserved_custom_keywords,
          })
        );
      } catch (err) {
        onNotify(t("settingsCore.notify.clearFailed", { error: String(err) }));
      } finally {
        setClearingProfileWiki(false);
      }
    } else {
      await handleColdStart(true);
    }
  };

  // Storage / Corpus / Skills handlers
  const handleRefreshStorageDirs = async () => {
    setLoadingStorageDirs(true);
    try {
      setStorageDirs(await getStorageDirectories());
      setStorageDirsLoaded(true);
    } catch (err) {
      onNotify(t("settingsCore.notify.refreshStorageDirsFailed", { error: String(err) }));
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
        onNotify(t("settingsCore.notify.storagePathSame"));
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
      onNotify(t("settingsCore.notify.storagePathAlreadyDefault"));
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
        title: t("settingsCore.notify.pickStorageDirTitle"),
        default_path: storageDirs.current_path,
      });
      if (picked) openStorageSwitchModal(picked);
    } catch (err) {
      onNotify(t("settingsCore.notify.openDirPickerFailed", { error: String(err) }));
    } finally {
      setPickingStorageDir(false);
    }
  };

  const handleConfirmStorageSwitch = async (moveExistingContents: boolean) => {
    if (!pendingDirSwitch || switchingDir) return;
    if (hasDraft || hasOtherDrafts || saving) {
      setPendingDirSwitch(null);
      onNotify(t("settingsCore.notify.unsavedBeforeSwitch"));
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
        .then((runs) => {
          setJobRuns(runs);
          setJobsLoaded(true);
        })
        .catch(() => {});
      setPendingRestartNotice(res.requires_restart && !res.restarting ? res.message : null);
      if (onStorageDirectorySwitched) {
        onStorageDirectorySwitched(res.app_status, res.settings, res.message);
      } else {
        onNotify(res.message);
      }
    } catch (err) {
      onNotify(t("settingsCore.notify.switchStorageDirFailed", { error: String(err) }));
    } finally {
      setSwitchingDir(false);
    }
  };

  const handleRestartApp = async () => {
    if (restartingApp) return;
    if (hasDraft || hasOtherDrafts || saving) {
      onNotify(t("settingsCore.notify.unsavedBeforeRestart"));
      return;
    }
    setRestartingApp(true);
    try {
      await restartApp();
    } catch (err) {
      setRestartingApp(false);
      onNotify(t("settingsCore.notify.restartAppFailed", { error: String(err) }));
    }
  };

  const persistDirectoryUpdate = async (
    next: SettingsConfig,
    successMessage: string,
    errorMessage: string
  ) => {
    await commitSettings(next, { successMessage, errorMessage });
  };

  const addCorpusDirPath = async (rawPath: string) => {
    if (!settings) return;
    const candidate = normalizeDir(rawPath);
    if (!candidate) return;
    if (settings.corpus_dirs.some((d) => normalizeDir(d) === candidate)) {
      onNotify(t("settingsCore.notify.corpusDirExists", { path: candidate }));
      return;
    }
    await persistDirectoryUpdate(
      { ...settings, corpus_dirs: [...settings.corpus_dirs, candidate] },
      t("settingsCore.notify.corpusDirAdded", { path: candidate }),
      t("settingsCore.notify.corpusDirAddFailed")
    );
  };

  const addSkillDirPath = async (rawPath: string) => {
    if (!settings) return;
    const candidate = normalizeDir(rawPath);
    if (!candidate) return;
    if (settings.skill_dirs.some((d) => normalizeDir(d) === candidate)) {
      onNotify(t("settingsCore.notify.skillDirExists", { path: candidate }));
      return;
    }
    await persistDirectoryUpdate(
      { ...settings, skill_dirs: [...settings.skill_dirs, candidate] },
      t("settingsCore.notify.skillDirAdded", { path: candidate }),
      t("settingsCore.notify.skillDirAddFailed")
    );
  };

  const [settingsSearch, setSettingsSearch] = useState("");
  const settingsSearchRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!isActive) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "f") {
        if (document.querySelector('[aria-modal="true"]')) return;
        e.preventDefault();
        settingsSearchRef.current?.focus();
        settingsSearchRef.current?.select();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isActive]);

  const settingsSearchIndex = useMemo(
    () =>
      SETTINGS_SEARCH_SPECS.map((spec) => ({
        ...spec,
        label: t(spec.labelKey),
        keywords: t(spec.keywordsKey),
      })),
    [t]
  );

  const settingsSearchHits = useMemo(() => {
    const q = settingsSearch.trim().toLowerCase();
    if (!q) return [];
    const rank = (item: (typeof settingsSearchIndex)[number]) => {
      const lbl = item.label.toLowerCase();
      if (lbl.startsWith(q)) return 0;
      if (lbl.includes(q)) return 1;
      return 2;
    };
    return settingsSearchIndex.filter((item) =>
      `${item.label} ${item.keywords}`.toLowerCase().includes(q)
    ).sort((a, b) => rank(a) - rank(b));
  }, [settingsSearch, settingsSearchIndex]);

  const jumpToSearchHit = (hit: (typeof settingsSearchIndex)[number]) => {
    flushSettingsSave();
    void flushContentProfilesRulesSave();
    setSubview(hit.subview);
    if (hit.collectionTab) setCollectionTab(hit.collectionTab);
    if (hit.storageTab) setStorageTab(hit.storageTab);
    setSettingsSearch("");
  };

  const readinessItems = useMemo(() => {
    if (!status) return [];
    const modelConfigured = Boolean(
      settings &&
        (settings.llm_api_key_configured ||
          settings.local_llm_available ||
          settings.local_llm_model.trim().length > 0)
    );
    return [
      {
        id: "model",
        done: modelConfigured,
        label: modelConfigured
          ? t("settingsCore.readiness.modelReady")
          : t("settingsCore.readiness.modelPending"),
        jump: () => {
          setSubview("models");
        },
      },
      {
        id: "interests",
        done: Boolean(status.interests_ready || status.corpus_count > 0),
        label: status.interests_ready
          ? t("settingsCore.readiness.interestsReady")
          : t("settingsCore.readiness.interestsPending"),
        jump: () => {
          setSubview("storage_appearance");
          setStorageTab("corpus");
        },
      },
      {
        id: "rss",
        done: Boolean(settings && settings.rss_feeds.some((f) => f.enabled)),
        label:
          settings && settings.rss_feeds.length > 0
            ? t("settingsCore.readiness.rssConfigured", {
                count: settings.rss_feeds.filter((f) => f.enabled).length,
              })
            : t("settingsCore.readiness.rssPending"),
        jump: () => {
          setSubview("collection");
          setCollectionTab("sources");
        },
      },
      {
        id: "engine",
        done: Boolean(status.diting_running || status.chrome_bridge_connected),
        label:
          status.diting_running || status.chrome_bridge_connected
            ? t("settingsCore.readiness.engineOnline")
            : t("settingsCore.readiness.engineOffline"),
        jump: () => {
          setSubview("collection");
          setCollectionTab("sources");
        },
      },
    ];
  }, [status, settings, t]);
  const showReadinessBar = readinessItems.some((item) => !item.done);

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left 5-subview nav + instant settings search */}
      <div
        className="chrome flex w-[220px] shrink-0 flex-col justify-between border-r p-2.5"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="min-h-0 flex-1 space-y-2 overflow-auto">
          <div className="search-field relative flex items-center">
            <Search
              size={12}
              className="pointer-events-none absolute left-2.5"
              style={{ color: "var(--ink-muted)" }}
            />
            <input
              ref={settingsSearchRef}
              type="text"
              value={settingsSearch}
              onChange={(e) => setSettingsSearch(e.target.value)}
              onKeyDown={(e) => {
                if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                if (e.key === "Escape" && settingsSearch) {
                  e.preventDefault();
                  setSettingsSearch("");
                } else if (e.key === "Enter" && settingsSearchHits.length > 0) {
                  e.preventDefault();
                  jumpToSearchHit(settingsSearchHits[0]);
                  e.currentTarget.blur();
                }
              }}
              placeholder={t("settingsCore.search.placeholder")}
              aria-label={t("settingsCore.search.aria")}
              className="input-desktop w-full text-[12px]"
              style={{ height: "26px" }}
            />
            {settingsSearch && (
              <button
                type="button"
                onClick={() => setSettingsSearch("")}
                aria-label={t("settingsCore.search.clearAria")}
                className="btn-ghost absolute right-1 rounded p-0.5"
              >
                <X size={11} />
              </button>
            )}
          </div>

          {settingsSearch.trim() ? (
            <div className="space-y-0.5">
              {settingsSearchHits.length === 0 ? (
                <div className="px-2 py-2 text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsCore.search.noMatches")}
                </div>
              ) : (
                settingsSearchHits.map((hit) => (
                  <button
                    key={hit.id}
                    type="button"
                    onClick={() => jumpToSearchHit(hit)}
                    className="list-row flex w-full items-center justify-between gap-1.5 rounded-[5px] px-2 py-1.5 text-left text-[12px]"
                    style={{ color: "var(--ink)" }}
                  >
                    <span className="truncate" title={hit.label}>
                      {hit.label}
                    </span>
                    <ArrowRight size={11} style={{ color: "var(--ink-muted)", flexShrink: 0 }} />
                  </button>
                ))
              )}
            </div>
          ) : (
            <div
              className="space-y-0.5"
              role="tablist"
              aria-label={t("settingsCore.nav.tabsAria")}
              aria-orientation="vertical"
            >
              {localizedSubviews.map((s) => (
                <button
                  key={s.id}
                  type="button"
                  role="tab"
                  aria-selected={subview === s.id}
                  onClick={() => {
                    flushSettingsSave();
                    void flushContentProfilesRulesSave();
                    setSubview(s.id);
                  }}
                  className="list-row flex w-full items-center justify-between gap-1.5 rounded-[5px] px-2.5 py-1.5 text-left text-[12.5px]"
                  style={{
                    fontWeight: subview === s.id ? 600 : 400,
                    color: subview === s.id ? "var(--ink)" : "var(--ink-secondary)",
                  }}
                >
                  <span className="truncate" title={s.label}>
                    {s.label}
                  </span>
                  {dirtyFlags[s.id] && (
                    <span
                      className="h-[6px] w-[6px] shrink-0 rounded-full"
                      style={{
                        backgroundColor:
                          (s.id === "recommendation" && !recValid) ||
                          (s.id === "content_profiles" && !cpValidation.valid)
                            ? "var(--danger)"
                            : "var(--accent)",
                      }}
                      title={
                        (s.id === "recommendation" && !recValid) ||
                        (s.id === "content_profiles" && !cpValidation.valid)
                          ? t("settingsCore.nav.invalidParams")
                          : t("settingsCore.nav.pendingCommit")
                      }
                    />
                  )}
                </button>
              ))}
            </div>
          )}

          {showReadinessBar && (
            <div
              className="mt-3 space-y-1.5 rounded-[5px] border p-2 text-[11px]"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
            >
              <div className="font-semibold" style={{ color: "var(--ink-secondary)" }}>
                {t("settingsCore.readiness.title")}
              </div>
              {readinessItems.map((item) => (
                <button
                  key={item.id}
                  type="button"
                  onClick={item.jump}
                  className="flex w-full items-center gap-1.5 rounded px-1 py-0.5 text-left transition-colors hover:bg-[var(--bg-hover)]"
                  style={{ color: item.done ? "var(--ink-muted)" : "var(--ink)" }}
                >
                  {item.done ? (
                    <CheckCircle2 size={11} style={{ color: "var(--success)", flexShrink: 0 }} />
                  ) : (
                    <Circle size={11} style={{ color: "var(--warning)", flexShrink: 0 }} />
                  )}
                  <span className="truncate" title={item.label}>
                    {item.label}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>

        <div
          className="rounded-[5px] px-2 py-1.5 text-[11px] leading-snug"
          style={{
            border:
              !recValid || !cpValidation.valid || autoSaveBanner === "error" || autoSaveBanner === "saved"
                ? `1px solid ${
                    !recValid || !cpValidation.valid || autoSaveBanner === "error"
                      ? "var(--danger)"
                      : "var(--border)"
                  }`
                : "1px solid transparent",
            backgroundColor:
              !recValid || !cpValidation.valid || autoSaveBanner === "error"
                ? "var(--danger-soft)"
                : autoSaveBanner === "saved"
                  ? "var(--bg-surface)"
                  : "transparent",
            color:
              !recValid || !cpValidation.valid || autoSaveBanner === "error"
                ? "var(--danger)"
                : autoSaveBanner === "saved"
                  ? "var(--success)"
                  : "var(--ink-muted)",
          }}
        >
          {saving || pendingSettingsDebounce || pendingCpDebounce ? (
            <span>{t("settingsCore.autoSave.saving")}</span>
          ) : !recValid || !cpValidation.valid ? (
            <span>{t("settingsCore.autoSave.invalid")}</span>
          ) : autoSaveBanner === "error" ? (
            <span>{t("settingsCore.autoSave.failed")}</span>
          ) : autoSaveBanner === "saved" ? (
            <span className="inline-flex items-center gap-1">
              <Check size={11} />
              <span>{t("settingsCore.autoSave.saved")}</span>
            </span>
          ) : (
            <span>{t("settingsCore.autoSave.idle")}</span>
          )}
        </div>
      </div>

      {/* Right subview body */}
      {subview === "content_profiles" ? (
        <div
          key="content_profiles"
          className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden"
          style={{ backgroundColor: "var(--bg-surface)" }}
        >
          <ContentProfilesSubview
            status={status}
            contentProfiles={contentProfiles}
            loadingContentProfiles={loadingContentProfiles}
            selectedProfileId={selectedContentProfileId}
            onSelectProfileId={setSelectedContentProfileId}
            onCommitRules={(next) => void commitContentProfilesRules(next)}
            onScheduleRulesSave={scheduleContentProfilesRulesSave}
            onFlushRulesSave={() => void flushContentProfilesRulesSave()}
            onSavePrompt={handleSaveContentProfilePrompts}
            onClone={handleCloneContentProfile}
            onDelete={handleDeleteContentProfile}
            onImport={handleImportContentProfile}
            rulesValidationError={cpValidation.error}
            onPersonaUpdated={onSettingsSaved}
            onNotify={onNotify}
          />
        </div>
      ) : (
        <div
          key={subview}
          className="scroll-region min-w-0 flex-1 px-6 py-5"
          style={{ backgroundColor: "var(--bg-surface)" }}
        >
          <div className="mx-auto max-w-[920px] space-y-6">
            {subview === "collection" && (
              <CollectionScheduleSubview
                activeTab={collectionTab}
                onTabChange={setCollectionTab}
                settings={settings}
                loadingSettings={loadingSettings}
                contentProfilesList={contentProfilesList}
                status={status}
                chromeDiag={chromeDiag}
                checkingChrome={checkingChrome}
                checkingDitingUpdate={checkingDitingUpdate}
                isInterestRunning={isInterestRunning}
                isRssSyncing={isRssSyncing}
                isActiveSearching={isActiveSearching}
                syncingBookmarks={syncingBookmarks}
                anyCollectionRunning={anyCollectionRunning}
                switchingDir={switchingDir}
                clearingFetched={clearingFetched}
                clearingActiveSearch={clearingActiveSearch}
                clearingProfileWiki={clearingProfileWiki}
                cancellingTask={cancellingTask}
                liveProgress={liveProgress}
                liveActiveSearchProgress={liveActiveSearchProgress}
                liveBookmarkProgress={liveBookmarkProgress}
                liveInterestProgress={liveInterestProgress}
                translationStatus={translationStatus}
                translationActionPending={translationActionPending}
                translationIdleHint={translationIdleHint}
                syncLogs={syncLogs}
                jobRuns={jobRuns}
                loadingJobs={loadingJobs}
                onCommitSettings={commitSettings}
                onScheduleSettingsSave={scheduleSettingsSave}
                onFlushSettingsSave={flushSettingsSave}
                onOpmlFile={(file) => void handleOpmlFile(file)}
                onRefreshChrome={() => void runChromeCheck()}
                onCheckDitingUpdate={() => void handleCheckDitingUpdate()}
                onPlatformLogin={(platform) => void handlePlatformLogin(platform)}
                onSyncBookmarksClick={(e) => {
                  if (syncingBookmarks) return;
                  if (e.ctrlKey) openResetIfIdle(e, "bookmarks");
                  else void handleSyncBookmarks(false);
                }}
                onSyncBookmarksContextMenu={(e) => {
                  if (e.ctrlKey) openResetIfIdle(e, "bookmarks");
                }}
                onColdStartClick={(e) => {
                  if (coldStarting || status?.interest_gen_running || !settings) return;
                  if (e.ctrlKey) openResetIfIdle(e, "cold_start");
                  else void handleColdStart(false);
                }}
                onColdStartContextMenu={(e) => {
                  if (e.ctrlKey && settings) openResetIfIdle(e, "cold_start");
                }}
                onCancelTask={(task) => void handleCancelTask(task)}
                onRequestReset={(action) => setPendingResetAction(action)}
                onClearSyncLogs={onClearSyncLogs}
                onTriggerRssSync={onTriggerRssSync}
                onTriggerActiveSearch={onTriggerActiveSearch}
                onTriggerTranslation={() => void handleTriggerTranslation()}
                onPauseTranslation={() => void handlePauseTranslation()}
                onRefreshJobs={() => void handleRefreshJobs()}
                onNotify={onNotify}
              />
            )}

            {subview === "models" && (
              <ModelsConnectionSubview
                settings={settings}
                loadingSettings={loadingSettings}
                onCommitSettings={commitSettings}
                onPatchSettings={(updater) =>
                  setSettings((prev) => (prev ? updater(prev) : prev))
                }
                onNotify={onNotify}
              />
            )}

            {subview === "recommendation" && (
              <RecommendationEffectivenessSubview
                settings={settings}
                loadingSettings={loadingSettings}
                dailyMaxItems={contentProfiles?.daily_max_items}
                onScheduleSettingsSave={scheduleSettingsSave}
                onFlushSettingsSave={flushSettingsSave}
                onNotify={onNotify}
              />
            )}

            {subview === "storage_appearance" && (
              <StorageAppearanceSubview
                activeTab={storageTab}
                onTabChange={setStorageTab}
                settings={settings}
                loadingSettings={loadingSettings}
                status={status}
                storageDirs={storageDirs}
                loadingStorageDirs={loadingStorageDirs}
                pickingStorageDir={pickingStorageDir}
                editingStoragePathOpen={editingStoragePathOpen}
                editingStoragePath={editingStoragePath}
                switchingDir={switchingDir}
                pendingRestartNotice={pendingRestartNotice}
                restartingApp={restartingApp}
                newCorpusDir={newCorpusDir}
                newSkillDir={newSkillDir}
                pickingCorpusDir={pickingCorpusDir}
                pickingSkillDir={pickingSkillDir}
                saving={saving}
                appearance={appearance}
                uiFontCustomOpen={uiFontCustomOpen}
                uiFontCustomDraft={uiFontCustomDraft}
                widgetFontCustomOpen={widgetFontCustomOpen}
                widgetFontCustomDraft={widgetFontCustomDraft}
                widgetIntervalDraft={widgetIntervalDraft}
                onRefreshStorageDirs={() => void handleRefreshStorageDirs()}
                onPickStorageDir={() => void handlePickStorageDir()}
                onToggleEditStoragePath={(open, initialValue) => {
                  setEditingStoragePathOpen(open);
                  if (initialValue !== undefined) setEditingStoragePath(initialValue);
                }}
                onChangeEditingStoragePath={setEditingStoragePath}
                onOpenStorageSwitchModal={openStorageSwitchModal}
                onRestartApp={() => void handleRestartApp()}
                onChangeNewCorpusDir={setNewCorpusDir}
                onPickCorpusDir={() => {
                  if (!settings || pickingCorpusDir) return;
                  setPickingCorpusDir(true);
                  void pickDirectory({
                    title: t("settingsCore.notify.pickCorpusDirTitle"),
                    default_path: settings.corpus_dirs[settings.corpus_dirs.length - 1],
                  })
                    .then((picked) => (picked ? addCorpusDirPath(picked) : undefined))
                    .catch((err) =>
                      onNotify(
                        t("settingsCore.notify.openDirPickerFailed", { error: String(err) })
                      )
                    )
                    .finally(() => setPickingCorpusDir(false));
                }}
                onAddCorpusDir={(raw) => void addCorpusDirPath(raw)}
                onRemoveCorpusDir={(idx) => {
                  if (!settings) return;
                  const removed = settings.corpus_dirs[idx];
                  void persistDirectoryUpdate(
                    { ...settings, corpus_dirs: settings.corpus_dirs.filter((_, i) => i !== idx) },
                    t("settingsCore.notify.corpusDirRemoved", { path: removed }),
                    t("settingsCore.notify.corpusDirRemoveFailed")
                  );
                }}
                onChangeNewSkillDir={setNewSkillDir}
                onPickSkillDir={() => {
                  if (!settings || pickingSkillDir) return;
                  setPickingSkillDir(true);
                  void pickDirectory({
                    title: t("settingsCore.notify.pickSkillDirTitle"),
                    default_path: settings.skill_dirs[settings.skill_dirs.length - 1],
                  })
                    .then((picked) => (picked ? addSkillDirPath(picked) : undefined))
                    .catch((err) =>
                      onNotify(
                        t("settingsCore.notify.openDirPickerFailed", { error: String(err) })
                      )
                    )
                    .finally(() => setPickingSkillDir(false));
                }}
                onAddSkillDir={(raw) => void addSkillDirPath(raw)}
                onRemoveSkillDir={(idx) => {
                  if (!settings || idx === 0) return;
                  const removed = settings.skill_dirs[idx];
                  void persistDirectoryUpdate(
                    { ...settings, skill_dirs: settings.skill_dirs.filter((_, i) => i !== idx) },
                    t("settingsCore.notify.skillDirRemoved", { path: removed }),
                    t("settingsCore.notify.skillDirRemoveFailed")
                  );
                }}
                onApplyAppearancePatch={applyAppearancePatch}
                onNotify={onNotify}
                onChangeUiFontCustom={(open, draft) => {
                  setUiFontCustomOpen(open);
                  setUiFontCustomDraft(draft);
                }}
                onChangeWidgetFontCustom={(open, draft) => {
                  setWidgetFontCustomOpen(open);
                  setWidgetFontCustomDraft(draft);
                }}
                onChangeWidgetIntervalDraft={(raw) => {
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
                }}
                onBlurWidgetIntervalDraft={() => {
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
                }}
              />
            )}
          </div>
        </div>
      )}

      {/* Storage Directory Move Confirmation Modal */}
      {pendingDirSwitch && (
        <Modal
          labelledBy="storage-switch-modal-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (!switchingDir) setPendingDirSwitch(null);
          }}
        >
          <div
            className="w-full max-w-[520px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <div className="mb-2 flex items-center gap-2">
              <FolderSync size={16} style={{ color: "var(--accent)" }} />
              <h2 id="storage-switch-modal-title" className="text-[14px] font-semibold">
                {t("settingsCore.modal.storageSwitch.title")}
              </h2>
            </div>
            <p className="mb-3 text-[12.5px]" style={{ color: "var(--ink-secondary)" }}>
              {pendingDirSwitch.targetPath === null
                ? t("settingsCore.modal.storageSwitch.bodyDefault")
                : t("settingsCore.modal.storageSwitch.bodyCustom")}
            </p>
            <div
              className="mb-3 space-y-2 rounded-[6px] border p-3 text-[12px]"
              style={{ backgroundColor: "var(--bg-canvas)", borderColor: "var(--border)" }}
            >
              <div>
                <div className="mb-0.5 text-[11px] font-medium" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsCore.modal.storageSwitch.fromPath")}
                </div>
                <div className="selectable break-all font-mono" style={{ color: "var(--ink-secondary)" }}>
                  {pendingDirSwitch.currentPath}
                </div>
              </div>
              <div className="flex items-center gap-1 text-[11px]" style={{ color: "var(--ink-muted)" }}>
                <ArrowRight size={12} />
                <span>
                  {pendingDirSwitch.targetPath === null
                    ? t("settingsCore.modal.storageSwitch.toPathDefault")
                    : t("settingsCore.modal.storageSwitch.toPath")}
                </span>
              </div>
              <div className="selectable break-all font-mono font-medium" style={{ color: "var(--ink)" }}>
                {pendingDirSwitch.targetPath ?? pendingDirSwitch.defaultPath}
              </div>
            </div>
            {pendingDirSwitch.requiresRestart && (
              <div
                className="mb-3 space-y-2 rounded-[6px] border px-3 py-2.5 text-[12px]"
                style={{
                  borderColor: "var(--warning)",
                  backgroundColor: "var(--warning-soft)",
                  color: "var(--warning)",
                }}
              >
                <div className="flex items-start gap-2">
                  <AlertTriangle size={14} className="mt-0.5 shrink-0" />
                  <span>{t("settingsCore.modal.storageSwitch.restartWarning")}</span>
                </div>
                <label className="flex items-center gap-2 font-medium" style={{ color: "var(--ink)" }}>
                  <input
                    type="checkbox"
                    checked={pendingDirSwitch.restartIfNeeded}
                    disabled={switchingDir}
                    onChange={(e) =>
                      setPendingDirSwitch((prev) =>
                        prev ? { ...prev, restartIfNeeded: e.target.checked } : prev
                      )
                    }
                  />
                  <span>{t("settingsCore.modal.storageSwitch.restartCheckbox")}</span>
                </label>
              </div>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2 pt-1">
              <button
                type="button"
                disabled={switchingDir}
                onClick={() => setPendingDirSwitch(null)}
                className="btn-base btn-ghost"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={switchingDir}
                onClick={() => void handleConfirmStorageSwitch(false)}
                className="btn-base btn-secondary"
              >
                {switchingDir
                  ? t("settingsCore.modal.storageSwitch.switching")
                  : t("settingsCore.modal.storageSwitch.switchOnly")}
              </button>
              <button
                type="button"
                disabled={switchingDir}
                onClick={() => void handleConfirmStorageSwitch(true)}
                className="btn-base btn-primary"
              >
                {switchingDir
                  ? t("settingsCore.modal.storageSwitch.movingAndSwitching")
                  : t("settingsCore.modal.storageSwitch.moveAndSwitch")}
              </button>
            </div>
          </div>
        </Modal>
      )}

      {/* Reset / Clear Confirmation Modal */}
      {pendingResetAction && (
        <Modal
          labelledBy="reset-confirm-modal-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (
              !syncingBookmarks &&
              !coldStarting &&
              !clearingFetched &&
              !clearingActiveSearch &&
              !clearingProfileWiki
            ) {
              setPendingResetAction(null);
            }
          }}
        >
          <div
            className="w-full max-w-[460px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <div className="mb-2 flex items-center gap-2">
              <AlertTriangle size={16} style={{ color: "var(--warning)" }} />
              <h2 id="reset-confirm-modal-title" className="text-[14px] font-semibold">
                {pendingResetAction === "bookmarks"
                  ? t("settingsCore.modal.reset.bookmarksTitle")
                  : pendingResetAction === "fetched_feed"
                    ? t("settingsCore.modal.reset.feedTitle")
                    : pendingResetAction === "fetched_active_search"
                      ? t("settingsCore.modal.reset.activeSearchTitle")
                      : pendingResetAction === "clear_profile_wiki"
                        ? t("settingsCore.modal.reset.profileWikiTitle")
                        : t("settingsCore.modal.reset.coldStartTitle")}
              </h2>
            </div>
            <p className="mb-4 text-[12.5px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
              {pendingResetAction === "bookmarks"
                ? t("settingsCore.modal.reset.bookmarksBody")
                : pendingResetAction === "fetched_feed"
                  ? t("settingsCore.modal.reset.feedBody")
                  : pendingResetAction === "fetched_active_search"
                    ? t("settingsCore.modal.reset.activeSearchBody")
                    : pendingResetAction === "clear_profile_wiki"
                      ? t("settingsCore.modal.reset.profileWikiBody")
                      : t("settingsCore.modal.reset.coldStartBody")}
            </p>
            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={
                  syncingBookmarks ||
                  coldStarting ||
                  clearingFetched ||
                  clearingActiveSearch ||
                  clearingProfileWiki
                }
                onClick={() => setPendingResetAction(null)}
                className="btn-base btn-ghost"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={
                  pendingResetAction === "fetched_feed"
                    ? Boolean(isRssSyncing || switchingDir || clearingFetched)
                    : pendingResetAction === "fetched_active_search"
                      ? Boolean(isActiveSearching || switchingDir || clearingActiveSearch)
                      : pendingResetAction === "clear_profile_wiki"
                        ? Boolean(anyCollectionRunning || clearingProfileWiki)
                        : syncingBookmarks ||
                          coldStarting ||
                          isRssSyncing ||
                          isActiveSearching ||
                          Boolean(status?.interest_gen_running)
                }
                onClick={() => void handleConfirmResetAction()}
                className="btn-base btn-danger"
              >
                {pendingResetAction === "bookmarks"
                  ? t("settingsCore.modal.reset.bookmarksConfirm")
                  : pendingResetAction === "fetched_feed"
                    ? clearingFetched
                      ? t("settingsCore.modal.reset.clearing")
                      : t("settingsCore.modal.reset.confirmClear")
                    : pendingResetAction === "fetched_active_search"
                      ? clearingActiveSearch
                        ? t("settingsCore.modal.reset.clearing")
                        : t("settingsCore.modal.reset.confirmClear")
                      : pendingResetAction === "clear_profile_wiki"
                        ? clearingProfileWiki
                          ? t("settingsCore.modal.reset.clearing")
                          : t("settingsCore.modal.reset.confirmClear")
                        : t("settingsCore.modal.reset.coldStartConfirm")}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
