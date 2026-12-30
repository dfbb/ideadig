import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, ArrowRight, Check, CheckCircle2, Circle, FolderSync, Search, X } from "lucide-react";
import { Modal } from "../components/Modal";
import { useI18n, type TranslationKey } from "../i18n";
import { invalidateContentProfileNames } from "../lib/contentProfiles";
import type { ThemePreference } from "../lib/desktopShell";
import {
  cloneContentProfile,
  deleteContentProfile,
  getSettings,
  importContentProfile,
  listContentProfiles,
  onLocalModelHealthChanged,
  pickDirectory,
  saveContentProfile,
  saveContentProfilesConfig,
  saveSettings,
} from "../lib/ipc";
import type {
  AppStatus,
  ContentProfileDto,
  ContentProfilesStateDto,
  ContentTranslationStatus,
  InterestGenerationEvent,
  JobRunRecord,
  SettingsConfig,
  SyncLogEntry,
  SyncProgressEvent,
} from "../lib/types";
import { CollectionScheduleSubview } from "./settings/CollectionScheduleSubview";
import { ContentProfilesSubview } from "./settings/ContentProfilesSubview";
import { ModelsConnectionSubview } from "./settings/ModelsConnectionSubview";
import { RecommendationEffectivenessSubview } from "./settings/RecommendationEffectivenessSubview";
import {
  createSerializedAutoSave,
  type AutoSaveMeta,
  type SerializedAutoSaveQueue,
} from "./settings/serializedAutoSave";
import {
  type CollectionTab,
  getLocalizedSettingsSubviews,
  mergeDirtyFlags,
  resolveInitialSubview,
  type SettingsDraftFlags,
  type SettingsSection,
  type SettingsSubviewId,
  type StorageAppearanceTab,
  validateContentProfilesRules,
  validateRecommendationConfig,
} from "./settings/settingsState";
import { StorageAppearanceSubview } from "./settings/StorageAppearanceSubview";
import { useCollectionOrchestrator } from "./settings/useCollectionOrchestrator";
import { useStorageAppearance } from "./settings/useStorageAppearance";

export type { SettingsSection };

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
  const themeRef = useRef(theme);
  themeRef.current = theme;
  const onNotifyRef = useRef(onNotify);
  onNotifyRef.current = onNotify;
  const onSettingsSavedRef = useRef(onSettingsSaved);
  onSettingsSavedRef.current = onSettingsSaved;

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

  // Core settings state
  const [settings, setSettings] = useState<SettingsConfig | null>(null);
  const settingsRef = useRef<SettingsConfig | null>(null);
  settingsRef.current = settings;
  const [loadingSettings, setLoadingSettings] = useState(true);
  const [pendingSettingsDebounce, setPendingSettingsDebounce] = useState(false);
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

  // Content profiles state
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

  // React-free serialized auto-save queues held in refs (zero shallow hook wrapper)
  const settingsQueueRef = useRef<SerializedAutoSaveQueue<SettingsConfig> | null>(null);
  if (!settingsQueueRef.current) {
    settingsQueueRef.current = createSerializedAutoSave<SettingsConfig>({
      debounceMs: AUTO_SAVE_DEBOUNCE_MS,
      getDraft: () => settingsRef.current,
      validate: (next) => validateRecommendationConfig(next.recommendation, tRef.current).valid,
      normalize: (next) => ({
        ...next,
        max_bookmarks_per_platform: Math.max(1, Math.min(500, next.max_bookmarks_per_platform)),
      }),
      persist: (payload) => saveSettings({ ...payload, theme: themeRef.current }),
      onDraftChange: (next) => {
        settingsRef.current = next;
        setSettings(next);
      },
      onPendingChange: ({ debouncing, savingCount }) => {
        setPendingSettingsDebounce(debouncing);
        setPendingSettingsSaves(savingCount);
      },
      onSuccess: ({ saved, isLatest, meta }) => {
        if (isLatest) {
          settingsRef.current = saved;
          setSettings(saved);
          markAutoSaved();
        }
        if (meta?.successMessage) onNotifyRef.current(meta.successMessage);
        onSettingsSavedRef.current?.();
      },
      onError: ({ error, isLatest, meta }) => {
        setAutoSaveBanner("error");
        onNotifyRef.current(
          tRef.current("settingsCore.notify.errorWithDetail", {
            message: meta?.errorMessage ?? tRef.current("settingsCore.notify.autoSaveSettingsFailed"),
            error: String(error),
          })
        );
        if (isLatest) {
          const versionAtFail = settingsQueueRef.current?.getVersion();
          getSettings()
            .then((fresh) => {
              if (settingsQueueRef.current?.getVersion() === versionAtFail) {
                settingsRef.current = fresh;
                setSettings(fresh);
              }
            })
            .catch(() => {});
        }
      },
      onDisposeFlush: (payload) => {
        void saveSettings(payload).catch(() => {});
      },
    });
  }

  const cpQueueRef = useRef<SerializedAutoSaveQueue<ContentProfilesStateDto> | null>(null);
  if (!cpQueueRef.current) {
    cpQueueRef.current = createSerializedAutoSave<ContentProfilesStateDto>({
      debounceMs: AUTO_SAVE_DEBOUNCE_MS,
      getDraft: () => contentProfilesRef.current,
      validate: (next) => validateContentProfilesRules(next, tRef.current).valid,
      persist: (payload) => saveContentProfilesConfig(payload),
      onDraftChange: (next) => {
        contentProfilesRef.current = next;
        setContentProfiles(next);
      },
      onPendingChange: ({ debouncing, savingCount }) => {
        setPendingCpDebounce(debouncing);
        setPendingCpSaves(savingCount);
      },
      onSuccess: ({ saved, isLatest, meta }) => {
        if (isLatest) {
          applyContentProfilesServerState(saved, undefined, true);
          markAutoSaved();
        } else {
          savedContentProfilesRef.current = saved;
          setSavedContentProfiles(saved);
          invalidateContentProfileNames();
        }
        if (meta?.successMessage) onNotifyRef.current(meta.successMessage);
      },
      onError: ({ error, isLatest }) => {
        setAutoSaveBanner("error");
        onNotifyRef.current(
          tRef.current("settingsCore.notify.autoSaveProfilesFailed", { error: String(error) })
        );
        if (isLatest && savedContentProfilesRef.current) {
          setContentProfiles(savedContentProfilesRef.current);
        }
      },
      onDisposeFlush: (payload) => {
        void saveContentProfilesConfig(payload).catch(() => {});
      },
    });
  }

  const commitSettings = useCallback(
    (next: SettingsConfig, opts?: AutoSaveMeta): Promise<boolean> =>
      settingsQueueRef.current!.commit(next, opts),
    []
  );
  const scheduleSettingsSave = useCallback((next: SettingsConfig) => {
    settingsQueueRef.current!.schedule(next);
  }, []);
  const flushSettingsSave = useCallback(() => {
    void settingsQueueRef.current!.flush();
  }, []);
  const commitContentProfilesRules = useCallback(
    (next: ContentProfilesStateDto, opts?: AutoSaveMeta): Promise<boolean> =>
      cpQueueRef.current!.commit(next, opts),
    []
  );
  const scheduleContentProfilesRulesSave = useCallback((next: ContentProfilesStateDto) => {
    cpQueueRef.current!.schedule(next);
  }, []);
  const flushContentProfilesRulesSave = useCallback(
    (): Promise<boolean> => cpQueueRef.current!.flush(),
    []
  );

  // Flush pending debounced edits when leaving Settings view or unmounting
  useEffect(() => {
    if (!isActive) {
      flushSettingsSave();
      void flushContentProfilesRulesSave();
    }
  }, [isActive, flushSettingsSave, flushContentProfilesRulesSave]);

  useEffect(() => {
    return () => {
      if (autoSaveBannerTimerRef.current !== null) {
        window.clearTimeout(autoSaveBannerTimerRef.current);
      }
      settingsQueueRef.current?.dispose();
      cpQueueRef.current?.dispose();
    };
  }, []);

  const saving = pendingSettingsSaves > 0 || pendingCpSaves > 0;
  const jobsReloadRef = useRef<(runs: JobRunRecord[]) => void>(() => {});
  const draftStateRef = useRef(false);

  const storage = useStorageAppearance({
    subview,
    storageTab,
    settings,
    setSettings,
    hasUnsavedDraftsRef: draftStateRef,
    saving,
    tRef,
    onNotify,
    onCommitSettings: commitSettings,
    onJobsReloaded: (runs) => jobsReloadRef.current(runs),
    onStorageDirectorySwitched,
  });

  const dirtyFlags: SettingsDraftFlags = {
    collection: false,
    models: false,
    content_profiles: !cpValidation.valid || pendingCpDebounce,
    recommendation: !recValid,
    storage_appearance:
      Boolean(storage.newCorpusDir) ||
      Boolean(storage.newSkillDir) ||
      storage.editingStoragePathOpen,
  };
  const hasDraft = mergeDirtyFlags(dirtyFlags) || pendingSettingsDebounce || saving;
  draftStateRef.current = hasDraft || hasOtherDrafts;
  useEffect(() => {
    onDirtyChange(hasDraft);
  }, [hasDraft, onDirtyChange]);

  const collection = useCollectionOrchestrator({
    isActive,
    subview,
    collectionTab,
    settings,
    setSettings,
    status,
    syncing,
    activeSearchRunning,
    bookmarkSyncRunning,
    liveTranslation,
    switchingDir: storage.switchingDir,
    tRef,
    onNotify,
    onBridgeStatusChange,
    onSettingsSaved,
    onFetchedFeedCleared,
    onProfileWikiCleared,
    onTriggerBookmarkSync,
  });
  jobsReloadRef.current = (runs) => {
    collection.setJobRuns(runs);
    collection.setJobsLoaded(true);
  };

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

  // Load settings & subscribe to local model health changes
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
    let unlistenLocalHealth: (() => void) | null = null;
    onLocalModelHealthChanged(() => {
      if (cancelled) return;
      const versionAtStart = settingsQueueRef.current?.getVersion();
      getSettings()
        .then((fresh) => {
          if (cancelled) return;
          if (
            !settingsDirtyRef.current &&
            versionAtStart === settingsQueueRef.current?.getVersion()
          ) {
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
      unlistenLocalHealth?.();
    };
  }, [onNotify]);

  // Initial section routing & smooth scroll to Chrome bridge diagnostics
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
      if (stayedOnSources) void collection.runChromeCheck();
    }
    onConsumeInitialSection?.();
  }, [initialSection, isActive, subview, collectionTab, collection.runChromeCheck, onConsumeInitialSection]);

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

  // Content profile prompt & modal actions
  const handleSaveContentProfilePrompts = useCallback(
    async (
      id: string,
      patch: Partial<Pick<ContentProfileDto, "match_md" | "analysis_md" | "enrichment_md">>
    ): Promise<void> => {
      const current = contentProfilesRef.current;
      const target = current?.profiles.find((p) => p.id === id);
      if (!target) throw new Error(tRef.current("settingsCore.notify.profileNotFound"));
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
                chromeDiag={collection.chromeDiag}
                checkingChrome={collection.checkingChrome}
                checkingDitingUpdate={collection.checkingDitingUpdate}
                isInterestRunning={collection.isInterestRunning}
                isRssSyncing={collection.isRssSyncing}
                isActiveSearching={collection.isActiveSearching}
                syncingBookmarks={collection.syncingBookmarks}
                anyCollectionRunning={collection.anyCollectionRunning}
                switchingDir={storage.switchingDir}
                clearingFetched={collection.clearingFetched}
                clearingActiveSearch={collection.clearingActiveSearch}
                clearingProfileWiki={collection.clearingProfileWiki}
                cancellingTask={collection.cancellingTask}
                liveProgress={liveProgress}
                liveActiveSearchProgress={liveActiveSearchProgress}
                liveBookmarkProgress={liveBookmarkProgress}
                liveInterestProgress={liveInterestProgress}
                translationStatus={collection.translationStatus}
                translationActionPending={collection.translationActionPending}
                translationIdleHint={collection.translationIdleHint}
                syncLogs={syncLogs}
                jobRuns={collection.jobRuns}
                loadingJobs={collection.loadingJobs}
                onCommitSettings={commitSettings}
                onScheduleSettingsSave={scheduleSettingsSave}
                onFlushSettingsSave={flushSettingsSave}
                onOpmlFile={(file) => void collection.handleOpmlFile(file)}
                onRefreshChrome={() => void collection.runChromeCheck()}
                onCheckDitingUpdate={() => void collection.handleCheckDitingUpdate()}
                onPlatformLogin={(platform) => void collection.handlePlatformLogin(platform)}
                onSyncBookmarksClick={(e) => {
                  if (collection.syncingBookmarks) return;
                  if (e.ctrlKey) collection.openResetIfIdle(e, "bookmarks");
                  else void collection.handleSyncBookmarks(false);
                }}
                onSyncBookmarksContextMenu={(e) => {
                  if (e.ctrlKey) collection.openResetIfIdle(e, "bookmarks");
                }}
                onColdStartClick={(e) => {
                  if (collection.isInterestRunning || !settings) return;
                  if (e.ctrlKey) collection.openResetIfIdle(e, "cold_start");
                  else void collection.handleColdStart(false);
                }}
                onColdStartContextMenu={(e) => {
                  if (e.ctrlKey && settings) collection.openResetIfIdle(e, "cold_start");
                }}
                onCancelTask={(task) => void collection.handleCancelTask(task)}
                onRequestReset={(action) => collection.setPendingResetAction(action)}
                onClearSyncLogs={onClearSyncLogs}
                onTriggerRssSync={onTriggerRssSync}
                onTriggerActiveSearch={onTriggerActiveSearch}
                onTriggerTranslation={() => void collection.handleTriggerTranslation()}
                onPauseTranslation={() => void collection.handlePauseTranslation()}
                onRefreshJobs={() => void collection.handleRefreshJobs()}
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
                storageDirs={storage.storageDirs}
                loadingStorageDirs={storage.loadingStorageDirs}
                pickingStorageDir={storage.pickingStorageDir}
                editingStoragePathOpen={storage.editingStoragePathOpen}
                editingStoragePath={storage.editingStoragePath}
                switchingDir={storage.switchingDir}
                pendingRestartNotice={storage.pendingRestartNotice}
                restartingApp={storage.restartingApp}
                newCorpusDir={storage.newCorpusDir}
                newSkillDir={storage.newSkillDir}
                pickingCorpusDir={storage.pickingCorpusDir}
                pickingSkillDir={storage.pickingSkillDir}
                saving={saving}
                appearance={storage.appearance}
                uiFontCustomOpen={storage.uiFontCustomOpen}
                uiFontCustomDraft={storage.uiFontCustomDraft}
                widgetFontCustomOpen={storage.widgetFontCustomOpen}
                widgetFontCustomDraft={storage.widgetFontCustomDraft}
                widgetIntervalDraft={storage.widgetIntervalDraft}
                onRefreshStorageDirs={() => void storage.handleRefreshStorageDirs()}
                onPickStorageDir={() => void storage.handlePickStorageDir()}
                onToggleEditStoragePath={(open, initialValue) => {
                  storage.setEditingStoragePathOpen(open);
                  if (initialValue !== undefined) storage.setEditingStoragePath(initialValue);
                }}
                onChangeEditingStoragePath={storage.setEditingStoragePath}
                onOpenStorageSwitchModal={storage.openStorageSwitchModal}
                onRestartApp={() => void storage.handleRestartApp()}
                onChangeNewCorpusDir={storage.setNewCorpusDir}
                onPickCorpusDir={storage.handlePickCorpusDir}
                onAddCorpusDir={(raw) => void storage.addCorpusDirPath(raw)}
                onRemoveCorpusDir={storage.handleRemoveCorpusDir}
                onChangeNewSkillDir={storage.setNewSkillDir}
                onPickSkillDir={storage.handlePickSkillDir}
                onAddSkillDir={(raw) => void storage.addSkillDirPath(raw)}
                onRemoveSkillDir={storage.handleRemoveSkillDir}
                onApplyAppearancePatch={storage.applyAppearancePatch}
                onNotify={onNotify}
                onChangeUiFontCustom={(open, draft) => {
                  storage.setUiFontCustomOpen(open);
                  storage.setUiFontCustomDraft(draft);
                }}
                onChangeWidgetFontCustom={(open, draft) => {
                  storage.setWidgetFontCustomOpen(open);
                  storage.setWidgetFontCustomDraft(draft);
                }}
                onChangeWidgetIntervalDraft={storage.handleChangeWidgetIntervalDraft}
                onBlurWidgetIntervalDraft={storage.handleBlurWidgetIntervalDraft}
              />
            )}
          </div>
        </div>
      )}

      {/* Storage Directory Move Confirmation Modal */}
      {storage.pendingDirSwitch && (
        <Modal
          labelledBy="storage-switch-modal-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (!storage.switchingDir) storage.setPendingDirSwitch(null);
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
              {storage.pendingDirSwitch.targetPath === null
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
                  {storage.pendingDirSwitch.currentPath}
                </div>
              </div>
              <div className="flex items-center gap-1 text-[11px]" style={{ color: "var(--ink-muted)" }}>
                <ArrowRight size={12} />
                <span>
                  {storage.pendingDirSwitch.targetPath === null
                    ? t("settingsCore.modal.storageSwitch.toPathDefault")
                    : t("settingsCore.modal.storageSwitch.toPath")}
                </span>
              </div>
              <div className="selectable break-all font-mono font-medium" style={{ color: "var(--ink)" }}>
                {storage.pendingDirSwitch.targetPath ?? storage.pendingDirSwitch.defaultPath}
              </div>
            </div>
            {storage.pendingDirSwitch.requiresRestart && (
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
                    checked={storage.pendingDirSwitch.restartIfNeeded}
                    disabled={storage.switchingDir}
                    onChange={(e) =>
                      storage.setPendingDirSwitch((prev) =>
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
                disabled={storage.switchingDir}
                onClick={() => storage.setPendingDirSwitch(null)}
                className="btn-base btn-ghost"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={storage.switchingDir}
                onClick={() => void storage.handleConfirmStorageSwitch(false)}
                className="btn-base btn-secondary"
              >
                {storage.switchingDir
                  ? t("settingsCore.modal.storageSwitch.switching")
                  : t("settingsCore.modal.storageSwitch.switchOnly")}
              </button>
              <button
                type="button"
                disabled={storage.switchingDir}
                onClick={() => void storage.handleConfirmStorageSwitch(true)}
                className="btn-base btn-primary"
              >
                {storage.switchingDir
                  ? t("settingsCore.modal.storageSwitch.movingAndSwitching")
                  : t("settingsCore.modal.storageSwitch.moveAndSwitch")}
              </button>
            </div>
          </div>
        </Modal>
      )}

      {/* Reset / Clear Confirmation Modal */}
      {collection.pendingResetAction && (
        <Modal
          labelledBy="reset-confirm-modal-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (
              !collection.syncingBookmarks &&
              !collection.coldStarting &&
              !collection.clearingFetched &&
              !collection.clearingActiveSearch &&
              !collection.clearingProfileWiki
            ) {
              collection.setPendingResetAction(null);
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
                {collection.pendingResetAction === "bookmarks"
                  ? t("settingsCore.modal.reset.bookmarksTitle")
                  : collection.pendingResetAction === "fetched_feed"
                    ? t("settingsCore.modal.reset.feedTitle")
                    : collection.pendingResetAction === "fetched_active_search"
                      ? t("settingsCore.modal.reset.activeSearchTitle")
                      : collection.pendingResetAction === "clear_profile_wiki"
                        ? t("settingsCore.modal.reset.profileWikiTitle")
                        : t("settingsCore.modal.reset.coldStartTitle")}
              </h2>
            </div>
            <p className="mb-4 text-[12.5px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
              {collection.pendingResetAction === "bookmarks"
                ? t("settingsCore.modal.reset.bookmarksBody")
                : collection.pendingResetAction === "fetched_feed"
                  ? t("settingsCore.modal.reset.feedBody")
                  : collection.pendingResetAction === "fetched_active_search"
                    ? t("settingsCore.modal.reset.activeSearchBody")
                    : collection.pendingResetAction === "clear_profile_wiki"
                      ? t("settingsCore.modal.reset.profileWikiBody")
                      : t("settingsCore.modal.reset.coldStartBody")}
            </p>
            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={
                  collection.syncingBookmarks ||
                  collection.coldStarting ||
                  collection.clearingFetched ||
                  collection.clearingActiveSearch ||
                  collection.clearingProfileWiki
                }
                onClick={() => collection.setPendingResetAction(null)}
                className="btn-base btn-ghost"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={
                  collection.pendingResetAction === "fetched_feed"
                    ? Boolean(collection.isRssSyncing || storage.switchingDir || collection.clearingFetched)
                    : collection.pendingResetAction === "fetched_active_search"
                      ? Boolean(collection.isActiveSearching || storage.switchingDir || collection.clearingActiveSearch)
                      : collection.pendingResetAction === "clear_profile_wiki"
                        ? Boolean(collection.anyCollectionRunning || collection.clearingProfileWiki)
                        : collection.syncingBookmarks ||
                          collection.coldStarting ||
                          collection.isRssSyncing ||
                          collection.isActiveSearching ||
                          Boolean(status?.interest_gen_running)
                }
                onClick={() => void collection.handleConfirmResetAction()}
                className="btn-base btn-danger"
              >
                {collection.pendingResetAction === "bookmarks"
                  ? t("settingsCore.modal.reset.bookmarksConfirm")
                  : collection.pendingResetAction === "fetched_feed"
                    ? collection.clearingFetched
                      ? t("settingsCore.modal.reset.clearing")
                      : t("settingsCore.modal.reset.confirmClear")
                    : collection.pendingResetAction === "fetched_active_search"
                      ? collection.clearingActiveSearch
                        ? t("settingsCore.modal.reset.clearing")
                        : t("settingsCore.modal.reset.confirmClear")
                      : collection.pendingResetAction === "clear_profile_wiki"
                        ? collection.clearingProfileWiki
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
