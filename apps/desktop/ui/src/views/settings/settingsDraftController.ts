import type {
  ContentProfileDto,
  ContentProfilesStateDto,
  RunColdStartRequest,
  SettingsConfig,
  ThemeMode,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
} from "../../lib/types";
import {
  createSerializedAutoSave,
  type AutoSaveMeta,
  type SerializedAutoSavePendingState,
  type SerializedAutoSaveQueue,
} from "./serializedAutoSave";

const DEFAULT_AUTO_SAVE_DEBOUNCE_MS = 500;
const DEFAULT_WIDGET_INTERVAL_DEBOUNCE_MS = 350;
const DEFAULT_WIDGET_INTERVAL_SECS = 8;

export function clampBookmarkLimit(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return Math.max(1, Math.min(500, Math.round(value)));
}

export function clampWidgetIntervalSecs(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_WIDGET_INTERVAL_SECS;
  return Math.max(2, Math.min(300, Math.round(value)));
}

export function withCurrentTheme(payload: SettingsConfig, theme: ThemeMode): SettingsConfig {
  return { ...payload, theme };
}

export function buildColdStartRequest(
  settings: SettingsConfig,
  resetExisting: boolean
): RunColdStartRequest {
  return {
    corpus_dirs: settings.corpus_dirs,
    include_bookmarks: true,
    bookmark_platforms: settings.bookmark_platforms
      .filter((p) => p.enabled)
      .map((p) => p.platform),
    max_bookmarks_per_platform: clampBookmarkLimit(settings.max_bookmarks_per_platform),
    reset_existing: resetExisting,
  };
}

function normalizeUiPrefsPatch(patch: UiAppearanceUpdateRequest): UiAppearanceUpdateRequest {
  if (patch.widget_page_interval_secs == null) return patch;
  return {
    ...patch,
    widget_page_interval_secs: clampWidgetIntervalSecs(patch.widget_page_interval_secs),
  };
}

function applyOptimisticPrefs(
  prev: UiPrefsConfig,
  patch: UiAppearanceUpdateRequest
): UiPrefsConfig {
  return {
    ...prev,
    ...(patch.theme != null ? { theme: patch.theme } : {}),
    ...(patch.tray_enabled != null ? { tray_enabled: patch.tray_enabled } : {}),
    ...(patch.desktop_widget_enabled != null
      ? { desktop_widget_enabled: patch.desktop_widget_enabled }
      : {}),
    ...(patch.ui_font_family != null ? { ui_font_family: patch.ui_font_family } : {}),
    ...(patch.ui_font_size != null ? { ui_font_size: patch.ui_font_size } : {}),
    ...(patch.widget_font_family != null ? { widget_font_family: patch.widget_font_family } : {}),
    ...(patch.widget_font_size != null ? { widget_font_size: patch.widget_font_size } : {}),
    ...(patch.widget_feed_mode != null ? { widget_feed_mode: patch.widget_feed_mode } : {}),
    ...(patch.widget_page_interval_secs != null
      ? { widget_page_interval_secs: clampWidgetIntervalSecs(patch.widget_page_interval_secs) }
      : {}),
    ...(patch.reset_widget_bounds
      ? { widget_x: null, widget_y: null, widget_width: 360, widget_height: 438 }
      : {}),
  };
}

function pruneStaleRoutesFromSettings(
  prev: SettingsConfig | null,
  profiles: ContentProfileDto[]
): SettingsConfig | null {
  if (!prev) return prev;
  const knownIds = new Set(profiles.map((p) => p.id));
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
}

export interface SettingsValidationResult {
  valid: boolean;
  error: string | null;
}

export interface SettingsDraftMessages {
  autoSaveSettingsFailed: string;
  autoSaveProfilesFailed: string;
  updateAppearanceFailed: string;
  loadSettingsFailed: string;
  loadProfilesFailed: string;
}

export interface SettingsDraftPorts {
  getSettings(): Promise<SettingsConfig>;
  saveSettings(payload: SettingsConfig): Promise<SettingsConfig>;
  listContentProfiles(): Promise<ContentProfilesStateDto>;
  saveContentProfilesConfig(payload: ContentProfilesStateDto): Promise<ContentProfilesStateDto>;
  getUiAppearance(): Promise<UiPrefsConfig>;
  updateUiAppearance(patch: UiAppearanceUpdateRequest): Promise<UiPrefsConfig>;
  getTheme(): ThemeMode;
  validateRecommendation(config: SettingsConfig["recommendation"]): SettingsValidationResult;
  validateContentProfiles(state: ContentProfilesStateDto): SettingsValidationResult;
  onNotify(message: string): void;
  onSettingsSaved?(): void;
  onInvalidateProfileNames?(): void;
  onAppearanceApplied?(prefs: UiPrefsConfig, patch?: UiAppearanceUpdateRequest): void;
  onRemotePrefsLoaded?(prefs: UiPrefsConfig): void;
  shouldNotifyProfileLoadError?(): boolean;
  formatError(fallbackMessage: string, error: unknown): string;
  messages: SettingsDraftMessages;
  debounceMs?: number;
  widgetIntervalDebounceMs?: number;
}

export interface SettingsDraftSnapshot {
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  settingsPending: SerializedAutoSavePendingState;
  settingsValid: boolean;
  settingsDirty: boolean;
  contentProfiles: ContentProfilesStateDto | null;
  savedContentProfiles: ContentProfilesStateDto | null;
  loadingContentProfiles: boolean;
  contentProfilesLoaded: boolean;
  cpPending: SerializedAutoSavePendingState;
  cpValid: boolean;
  cpValidationError: string | null;
  cpDirty: boolean;
  appearance: UiPrefsConfig | null;
  appearancePending: SerializedAutoSavePendingState;
  widgetIntervalDraft: string;
  autoSaveBanner: "idle" | "saved" | "error";
  saving: boolean;
}

export interface SettingsDraftController {
  load(): Promise<void>;
  loadContentProfiles(): Promise<void>;
  patchSettings(
    updater: (prev: SettingsConfig) => SettingsConfig,
    mode?: "local" | "schedule"
  ): void;
  commitSettings(next: SettingsConfig, meta?: AutoSaveMeta): Promise<boolean>;
  flushSettings(): Promise<boolean>;
  patchContentProfiles(
    updater: (prev: ContentProfilesStateDto) => ContentProfilesStateDto,
    mode?: "schedule" | "commit",
    meta?: AutoSaveMeta
  ): Promise<boolean>;
  commitContentProfiles(next: ContentProfilesStateDto, meta?: AutoSaveMeta): Promise<boolean>;
  scheduleContentProfiles(next: ContentProfilesStateDto): void;
  flushContentProfiles(): Promise<boolean>;
  applyContentProfilesServerState(
    next: ContentProfilesStateDto,
    invalidateCache?: boolean
  ): void;
  setExternalContentProfileSaving(delta: 1 | -1): void;
  markAutoSaved(): void;
  markAutoSaveError(): void;
  patchAppearance(
    patch: UiAppearanceUpdateRequest,
    opts?: { successMessage?: string; debounce?: boolean }
  ): Promise<boolean>;
  setWidgetIntervalDraft(raw: string): void;
  blurWidgetIntervalDraft(): Promise<boolean>;
  syncRemotePrefs(prefs: UiPrefsConfig): void;
  syncRemoteSettings(fresh: SettingsConfig, expectedVersion?: number): void;
  replaceSettings(next: SettingsConfig): void;
  getSettingsVersion(): number;
  flushAll(): Promise<void>;
  getSnapshot(): SettingsDraftSnapshot;
  subscribe(listener: () => void): () => void;
  dispose(): void;
}

export function createSettingsDraftController(
  ports: SettingsDraftPorts
): SettingsDraftController {
  const debounceMs = ports.debounceMs ?? DEFAULT_AUTO_SAVE_DEBOUNCE_MS;
  const widgetIntervalDebounceMs =
    ports.widgetIntervalDebounceMs ?? DEFAULT_WIDGET_INTERVAL_DEBOUNCE_MS;

  let disposed = false;
  let loadSeq = 0;
  let settings: SettingsConfig | null = null;
  let loadingSettings = true;
  let settingsPending: SerializedAutoSavePendingState = { debouncing: false, savingCount: 0 };

  let contentProfiles: ContentProfilesStateDto | null = null;
  let savedContentProfiles: ContentProfilesStateDto | null = null;
  let loadingContentProfiles = false;
  let contentProfilesLoaded = false;
  let cpPending: SerializedAutoSavePendingState = { debouncing: false, savingCount: 0 };
  let externalCpSaves = 0;

  let appearance: UiPrefsConfig | null = null;
  let savedAppearance: UiPrefsConfig | null = null;
  let appearancePending: SerializedAutoSavePendingState = { debouncing: false, savingCount: 0 };
  let pendingDebouncedPrefPatch: UiAppearanceUpdateRequest | null = null;
  let lastSavedPrefs: UiPrefsConfig | null = null;
  let widgetIntervalDraft = String(DEFAULT_WIDGET_INTERVAL_SECS);

  let autoSaveBanner: "idle" | "saved" | "error" = "idle";
  let autoSaveBannerTimer: ReturnType<typeof setTimeout> | null = null;

  const listeners = new Set<() => void>();

  const computeSnapshot = (): SettingsDraftSnapshot => {
    const settingsValid = settings
      ? ports.validateRecommendation(settings.recommendation).valid
      : true;
    const cpValidation = contentProfiles
      ? ports.validateContentProfiles(contentProfiles)
      : { valid: true, error: null };
    const totalCpSaves = cpPending.savingCount + externalCpSaves;
    return {
      settings,
      loadingSettings,
      settingsPending,
      settingsValid,
      settingsDirty: settingsPending.debouncing || settingsPending.savingCount > 0 || !settingsValid,
      contentProfiles,
      savedContentProfiles,
      loadingContentProfiles,
      contentProfilesLoaded,
      cpPending: { debouncing: cpPending.debouncing, savingCount: totalCpSaves },
      cpValid: cpValidation.valid,
      cpValidationError: cpValidation.error,
      cpDirty: cpPending.debouncing || totalCpSaves > 0 || !cpValidation.valid,
      appearance,
      appearancePending,
      widgetIntervalDraft,
      autoSaveBanner,
      saving: settingsPending.savingCount > 0 || totalCpSaves > 0,
    };
  };

  let snapshot = computeSnapshot();

  const emit = () => {
    snapshot = computeSnapshot();
    if (disposed) return;
    for (const listener of [...listeners]) {
      listener();
    }
  };

  const isSettingsDirty = () => {
    const settingsValid = settings
      ? ports.validateRecommendation(settings.recommendation).valid
      : true;
    return settingsPending.debouncing || settingsPending.savingCount > 0 || !settingsValid;
  };

  const isCpDirty = () => {
    const cpValid = contentProfiles
      ? ports.validateContentProfiles(contentProfiles).valid
      : true;
    return cpPending.debouncing || cpPending.savingCount + externalCpSaves > 0 || !cpValid;
  };

  const markAutoSaved = () => {
    autoSaveBanner = "saved";
    if (autoSaveBannerTimer !== null) clearTimeout(autoSaveBannerTimer);
    autoSaveBannerTimer = setTimeout(() => {
      autoSaveBannerTimer = null;
      if (autoSaveBanner === "saved") {
        autoSaveBanner = "idle";
        emit();
      }
    }, 2400);
    emit();
  };

  const markAutoSaveError = () => {
    autoSaveBanner = "error";
    emit();
  };

  const normalizeSettingsPayload = (next: SettingsConfig): SettingsConfig =>
    withCurrentTheme(
      {
        ...next,
        max_bookmarks_per_platform: clampBookmarkLimit(next.max_bookmarks_per_platform),
      },
      ports.getTheme()
    );

  const settingsQueue: SerializedAutoSaveQueue<SettingsConfig> = createSerializedAutoSave({
    debounceMs,
    getDraft: () => settings,
    validate: (next) => ports.validateRecommendation(next.recommendation).valid,
    normalize: normalizeSettingsPayload,
    persist: (payload) => ports.saveSettings(payload),
    onDraftChange: (next) => {
      settings = next;
      emit();
    },
    onPendingChange: (state) => {
      settingsPending = state;
      emit();
    },
    onSuccess: ({ saved, isLatest, meta }) => {
      if (isLatest) {
        settings = saved;
        markAutoSaved();
      }
      if (!disposed) {
        if (meta?.successMessage) ports.onNotify(meta.successMessage);
        ports.onSettingsSaved?.();
      }
    },
    onError: ({ error, isLatest, meta }) => {
      autoSaveBanner = "error";
      emit();
      if (!disposed) {
        ports.onNotify(
          ports.formatError(meta?.errorMessage ?? ports.messages.autoSaveSettingsFailed, error)
        );
      }
      if (isLatest) {
        const versionAtFail = settingsQueue.getVersion();
        void ports
          .getSettings()
          .then((fresh) => {
            if (!disposed && settingsQueue.getVersion() === versionAtFail) {
              settings = fresh;
              emit();
            }
          })
          .catch(() => {});
      }
    },
    onDisposeFlush: (payload) => {
      void ports.saveSettings(payload).catch(() => {});
    },
  });

  const applyContentProfilesServerState = (
    next: ContentProfilesStateDto,
    invalidateCache = true
  ) => {
    contentProfilesLoaded = true;
    savedContentProfiles = next;
    contentProfiles = next;
    settings = pruneStaleRoutesFromSettings(settings, next.profiles);
    if (invalidateCache) ports.onInvalidateProfileNames?.();
    emit();
  };

  const cpQueue: SerializedAutoSaveQueue<ContentProfilesStateDto> = createSerializedAutoSave({
    debounceMs,
    getDraft: () => contentProfiles,
    validate: (next) => ports.validateContentProfiles(next).valid,
    persist: (payload) => ports.saveContentProfilesConfig(payload),
    onDraftChange: (next) => {
      contentProfiles = next;
      emit();
    },
    onPendingChange: (state) => {
      cpPending = state;
      emit();
    },
    onSuccess: ({ saved, isLatest, meta }) => {
      if (isLatest) {
        applyContentProfilesServerState(saved, true);
        markAutoSaved();
      } else {
        savedContentProfiles = saved;
        ports.onInvalidateProfileNames?.();
        emit();
      }
      if (!disposed && meta?.successMessage) ports.onNotify(meta.successMessage);
    },
    onError: ({ error, isLatest }) => {
      autoSaveBanner = "error";
      if (isLatest && savedContentProfiles) {
        contentProfiles = savedContentProfiles;
      }
      emit();
      if (!disposed) {
        ports.onNotify(ports.formatError(ports.messages.autoSaveProfilesFailed, error));
      }
    },
    onDisposeFlush: (payload) => {
      void ports.saveContentProfilesConfig(payload).catch(() => {});
    },
  });

  const uiPrefsQueue: SerializedAutoSaveQueue<UiAppearanceUpdateRequest> = createSerializedAutoSave({
    debounceMs: widgetIntervalDebounceMs,
    getDraft: () => pendingDebouncedPrefPatch,
    validate: () => true,
    normalize: normalizeUiPrefsPatch,
    persist: async (patch) => {
      const saved = await ports.updateUiAppearance(patch);
      lastSavedPrefs = saved;
      return patch;
    },
    onDraftChange: (patch) => {
      if (appearance) {
        appearance = applyOptimisticPrefs(appearance, patch);
        ports.onAppearanceApplied?.(appearance, patch);
      }
      emit();
    },
    onPendingChange: (state) => {
      appearancePending = state;
      emit();
    },
    onSuccess: ({ saved: patch, isLatest, meta }) => {
      const serverPrefs = lastSavedPrefs;
      if (isLatest && serverPrefs) {
        savedAppearance = serverPrefs;
        appearance = serverPrefs;
        ports.onAppearanceApplied?.(serverPrefs, patch);
        if (!disposed && meta?.successMessage) {
          ports.onNotify(meta.successMessage);
        }
        emit();
      } else if (serverPrefs) {
        savedAppearance = serverPrefs;
      }
    },
    onError: ({ error, isLatest }) => {
      if (!disposed) {
        ports.onNotify(ports.formatError(ports.messages.updateAppearanceFailed, error));
      }
      if (isLatest) {
        const versionAtFail = uiPrefsQueue.getVersion();
        void ports
          .getUiAppearance()
          .then((fresh) => {
            if (!disposed && uiPrefsQueue.getVersion() === versionAtFail) {
              savedAppearance = fresh;
              appearance = fresh;
              widgetIntervalDraft = String(fresh.widget_page_interval_secs);
              ports.onAppearanceApplied?.(fresh);
              emit();
            }
          })
          .catch(() => {});
      }
    },
    onDisposeFlush: (payload) => {
      pendingDebouncedPrefPatch = null;
      void ports.updateUiAppearance(payload).catch(() => {});
    },
  });

  const load = async (): Promise<void> => {
    const seq = ++loadSeq;
    if (settings === null) {
      loadingSettings = true;
      emit();
    }
    const settingsTask = ports
      .getSettings()
      .then((cfg) => {
        if (disposed || seq !== loadSeq) return;
        if (settings !== null) {
          syncRemoteSettings(cfg);
          return;
        }
        settings = cfg;
        if (savedContentProfiles) {
          settings = pruneStaleRoutesFromSettings(settings, savedContentProfiles.profiles);
        }
      })
      .catch((err) => {
        if (!disposed && seq === loadSeq) {
          ports.onNotify(ports.formatError(ports.messages.loadSettingsFailed, err));
        }
      })
      .finally(() => {
        if (disposed || seq !== loadSeq) return;
        loadingSettings = false;
        emit();
      });

    const prefsTask = ports
      .getUiAppearance()
      .then((prefs) => {
        if (disposed || seq !== loadSeq) return;
        savedAppearance = prefs;
        appearance = prefs;
        widgetIntervalDraft = String(prefs.widget_page_interval_secs);
        ports.onRemotePrefsLoaded?.(prefs);
        emit();
      })
      .catch(() => {});

    await Promise.all([settingsTask, prefsTask]);
  };

  const loadContentProfiles = async (): Promise<void> => {
    if (!contentProfilesLoaded) {
      loadingContentProfiles = true;
      emit();
    }
    try {
      const res = await ports.listContentProfiles();
      if (disposed) return;
      settings = pruneStaleRoutesFromSettings(settings, res.profiles);
      if (!isCpDirty()) {
        applyContentProfilesServerState(res, false);
      } else {
        contentProfilesLoaded = true;
        emit();
      }
    } catch (err) {
      if (!disposed && (ports.shouldNotifyProfileLoadError?.() ?? true)) {
        ports.onNotify(ports.formatError(ports.messages.loadProfilesFailed, err));
      }
    } finally {
      loadingContentProfiles = false;
      emit();
    }
  };

  const patchSettings = (
    updater: (prev: SettingsConfig) => SettingsConfig,
    mode: "local" | "schedule" = "local"
  ): void => {
    if (!settings) return;
    const next = updater(settings);
    if (mode === "schedule") {
      settingsQueue.schedule(next);
    } else {
      settings = next;
      emit();
    }
  };

  const patchContentProfiles = (
    updater: (prev: ContentProfilesStateDto) => ContentProfilesStateDto,
    mode: "schedule" | "commit" = "schedule",
    meta?: AutoSaveMeta
  ): Promise<boolean> => {
    if (!contentProfiles) return Promise.resolve(false);
    const next = updater(contentProfiles);
    if (mode === "commit") {
      return cpQueue.commit(next, meta);
    }
    cpQueue.schedule(next);
    return Promise.resolve(true);
  };

  const patchAppearance = (
    patch: UiAppearanceUpdateRequest,
    opts?: { successMessage?: string; debounce?: boolean }
  ): Promise<boolean> => {
    const normalized = normalizeUiPrefsPatch(patch);
    if (opts?.debounce) {
      pendingDebouncedPrefPatch = pendingDebouncedPrefPatch
        ? { ...pendingDebouncedPrefPatch, ...normalized }
        : normalized;
      uiPrefsQueue.schedule(pendingDebouncedPrefPatch);
      return Promise.resolve(true);
    }
    const merged = pendingDebouncedPrefPatch
      ? { ...pendingDebouncedPrefPatch, ...normalized }
      : normalized;
    pendingDebouncedPrefPatch = null;
    return uiPrefsQueue.commit(merged, opts?.successMessage ? { successMessage: opts.successMessage } : undefined);
  };

  const setWidgetIntervalDraft = (raw: string): void => {
    widgetIntervalDraft = raw;
    const parsed = Number(raw);
    if (raw.trim() !== "" && Number.isFinite(parsed) && parsed >= 2 && parsed <= 300) {
      void patchAppearance(
        { widget_page_interval_secs: Math.round(parsed) },
        { debounce: true }
      );
    } else {
      emit();
    }
  };

  const blurWidgetIntervalDraft = (): Promise<boolean> => {
    const baseSecs =
      savedAppearance?.widget_page_interval_secs ??
      appearance?.widget_page_interval_secs ??
      DEFAULT_WIDGET_INTERVAL_SECS;
    const parsed = Number(widgetIntervalDraft);
    const clamped =
      widgetIntervalDraft.trim() !== "" && Number.isFinite(parsed)
        ? clampWidgetIntervalSecs(parsed)
        : clampWidgetIntervalSecs(baseSecs);
    widgetIntervalDraft = String(clamped);
    if (clamped !== baseSecs || pendingDebouncedPrefPatch?.widget_page_interval_secs != null) {
      return patchAppearance({ widget_page_interval_secs: clamped });
    }
    emit();
    return Promise.resolve(true);
  };

  const syncRemotePrefs = (prefs: UiPrefsConfig): void => {
    if (disposed || appearancePending.debouncing || appearancePending.savingCount > 0) return;
    savedAppearance = prefs;
    appearance = prefs;
    widgetIntervalDraft = String(prefs.widget_page_interval_secs);
    ports.onRemotePrefsLoaded?.(prefs);
    emit();
  };

  const syncRemoteSettings = (fresh: SettingsConfig, expectedVersion?: number): void => {
    if (disposed) return;
    if (
      !settings ||
      (!isSettingsDirty() &&
        (expectedVersion === undefined || expectedVersion === settingsQueue.getVersion()))
    ) {
      settings = fresh;
      emit();
      return;
    }
    const freshFeeds = new Map(fresh.rss_feeds.map((f) => [f.id, f]));
    const dirty = isSettingsDirty();
    settings = {
      ...settings,
      bookmark_platform_stats: fresh.bookmark_platform_stats,
      local_llm_available: fresh.local_llm_available,
      local_llm_last_error: fresh.local_llm_last_error,
      local_asr_available: fresh.local_asr_available,
      local_asr_last_error: fresh.local_asr_last_error,
      free_service_health: fresh.free_service_health,
      rss_feeds: settings.rss_feeds.map((f) => {
        const updated = freshFeeds.get(f.id);
        return updated
          ? {
              ...f,
              last_sync_at: updated.last_sync_at,
              last_error: updated.last_error,
              profile_route: dirty ? (f.profile_route ?? updated.profile_route) : updated.profile_route,
            }
          : f;
      }),
    };
    emit();
  };

  return {
    load,
    loadContentProfiles,
    patchSettings,
    commitSettings: (next, meta) => settingsQueue.commit(next, meta),
    flushSettings: () => settingsQueue.flush(),
    patchContentProfiles,
    commitContentProfiles: (next, meta) => cpQueue.commit(next, meta),
    scheduleContentProfiles: (next) => cpQueue.schedule(next),
    flushContentProfiles: () => cpQueue.flush(),
    applyContentProfilesServerState,
    setExternalContentProfileSaving: (delta) => {
      externalCpSaves = Math.max(0, externalCpSaves + delta);
      emit();
    },
    markAutoSaved,
    markAutoSaveError,
    patchAppearance,
    setWidgetIntervalDraft,
    blurWidgetIntervalDraft,
    syncRemotePrefs,
    syncRemoteSettings,
    replaceSettings: (next) => {
      settings = next;
      emit();
    },
    getSettingsVersion: () => settingsQueue.getVersion(),
    flushAll: async () => {
      await Promise.all([settingsQueue.flush(), cpQueue.flush(), uiPrefsQueue.flush()]);
    },
    getSnapshot: () => snapshot,
    subscribe: (listener) => {
      // Allow React StrictMode / Activity hide-show re-entry to re-attach cleanly.
      disposed = false;
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    dispose: () => {
      if (disposed) return;
      disposed = true;
      if (autoSaveBannerTimer !== null) {
        clearTimeout(autoSaveBannerTimer);
        autoSaveBannerTimer = null;
      }
      settingsQueue.dispose();
      cpQueue.dispose();
      uiPrefsQueue.dispose();
      listeners.clear();
    },
  };
}
