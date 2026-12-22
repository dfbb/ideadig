import { Modal } from "../components/Modal";
import { type MouseEvent, useEffect, useRef, useState } from "react";
import {
  Activity,
  AlertTriangle,
  ArrowRight,
  Bookmark,
  CheckCircle2,
  Chrome,
  FolderOpen,
  FolderPlus,
  FolderSync,
  HardDrive,
  KeyRound,
  Pencil,
  Play,
  RefreshCw,
  RotateCcw,
  Rss,
  Save,
  Search,
  Sparkles,
  Square,
  Trash2,
  Upload,
  XCircle,
} from "lucide-react";
import {
  applyTheme,
  applyUiTypography,
  computeWidgetMinSize,
  FONT_FAMILY_PRESETS,
  formatShortcut,
  THEME_OPTIONS,
  type ThemePreference,
} from "../lib/desktopShell";
import {
  cancelCollectionTask,
  checkChromeBridge,
  clearFetchedActiveSearch,
  clearFetchedFeed,
  clearGeneratedProfileAndWiki,
  getSettings,
  getStorageDirectories,
  getUiAppearance,
  importOpml,
  listJobRuns,
  onLocalModelHealthChanged,
  onUiPrefsUpdated,
  pickDirectory,
  restartApp,
  runColdStart,
  saveSettings,
  syncSocialBookmarks,
  testApiConnectivity,
  triggerPlatformLogin,
  updateStorageDirectory,
  updateUiAppearance,
} from "../lib/ipc";
import type {
  ApiConnectivityResult,
  AppStatus,
  ChromeBridgeDiagnostics,
  CollectionTaskKind,
  InterestGenerationEvent,
  JobRunRecord,
  SettingsConfig,
  StorageDirectoriesStatus,
  SyncLogEntry,
  SyncProgressEvent,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
} from "../lib/types";

export type SettingsSection =
  | "sources"
  | "progress"
  | "corpus"
  | "models"
  | "appearance"
  | "schedule";

interface PendingStorageSwitch {
  currentPath: string;
  defaultPath: string;
  targetPath: string | null;
  requiresRestart: boolean;
  restartIfNeeded: boolean;
}

type PendingResetAction =
  | "bookmarks"
  | "cold_start"
  | "fetched_feed"
  | "fetched_active_search"
  | "clear_profile_wiki";

interface SettingsViewProps {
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
  syncLogs?: SyncLogEntry[];
  refreshToken?: number;
  onClearSyncLogs?: () => void;
  onTriggerRssSync?: () => void;
  onTriggerActiveSearch?: () => void;
  onTriggerBookmarkSync?: (resetExisting?: boolean) => Promise<void> | void;
  initialSection?: SettingsSection | null;
  onConsumeInitialSection?: () => void;
}

const DEFAULT_OPENROUTER_JEV_BASE_URL = "https://openrouter.ai/api/v1";
const DEFAULT_TYPESAFE_JEV_BASE_URL = "https://api.typesafe.ai";
const DEFAULT_OPENROUTER_LLM_MODEL = "qwen/qwen4-35b-a3b:floor";
const DEFAULT_OPENROUTER_ASR_MODEL = "cohere/transcribe-2-nano:floor";

const CUSTOM_FONT_OPTION = "__custom__";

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

const SECTIONS: Array<{ id: SettingsSection; label: string }> = [
  { id: "sources", label: "采集配置" },
  { id: "progress", label: "采集进度" },
  { id: "corpus", label: "目录设置" },
  { id: "models", label: "模型设置" },
  { id: "appearance", label: "界面设置" },
  { id: "schedule", label: "调度与日志" },
];

function isPresetFontFamily(value: string): boolean {
  return FONT_FAMILY_PRESETS.some((p) => p.value === value);
}

function formatFontSizeLabel(size: number): string {
  return `${Number.isInteger(size) ? size : size.toFixed(1)}px`;
}

const RSS_PIPELINE_STAGES: Array<{ id: string; label: string }> = [
  { id: "rss", label: "RSS 拉取" },
  { id: "dedupe", label: "去重聚类" },
  { id: "jev", label: "智能筛选" },
  { id: "hydrate", label: "全文抓取" },
  { id: "translate", label: "英文翻译" },
  { id: "summarize", label: "LLM 摘要" },
  { id: "rank", label: "排序入库" },
];

const ACTIVE_SEARCH_PIPELINE_STAGES: Array<{ id: string; label: string }> = [
  { id: "active_search", label: "主动搜索" },
  { id: "dedupe", label: "去重聚类" },
  { id: "jev", label: "智能筛选" },
  { id: "hydrate", label: "全文抓取" },
  { id: "translate", label: "英文翻译" },
  { id: "summarize", label: "LLM 摘要" },
  { id: "rank", label: "排序入库" },
];

const INTEREST_PIPELINE_STAGES: Array<{ id: string; label: string }> = [
  { id: "corpus_scan", label: "扫描文档" },
  { id: "bookmark_cluster", label: "收藏聚类" },
  { id: "doc_map", label: "P01 分批提取" },
  { id: "profile_reduce", label: "P02 归约关注点" },
  { id: "wiki_seed", label: "Wiki 演化" },
  { id: "finalize", label: "生成完成" },
];

const LOG_STAGE_LABELS: Record<string, string> = {
  rss: "RSS 拉取",
  active_search: "主动搜索",
  bookmarks: "平台收藏",
  bookmark_sync: "平台收藏",
  dedupe: "去重聚类",
  jev: "智能筛选",
  hydrate: "全文抓取",
  translate: "英文翻译",
  summarize: "LLM 摘要",
  rank: "排序入库",
  同步完成: "同步完成",
  cancelled: "已中断",
  failed: "执行失败",
  corpus_scan: "扫描文档",
  bookmark_cluster: "收藏聚类",
  doc_map: "P01 提取",
  profile_reduce: "P02 归约",
  wiki_seed: "Wiki 演化",
  finalize: "关注点完成",
  interest_queue: "更新队列",
  interest_gen: "关注点生成",
  cold_start: "冷启动",
  daily_sync: "RSS 采集",
};

function normalizeSettingsForUi(cfg: SettingsConfig): SettingsConfig {
  if (cfg.jev_mode === "typesafe_direct") {
    return {
      ...cfg,
      jev_mode: "local_cpu",
      jev_model: "blink-multilingual-64M-int8",
    };
  }
  return cfg;
}

function renderLocalModelStatusBadge(
  configured: boolean,
  available: boolean,
  lastError?: string | null
) {
  if (!configured) {
    return (
      <span
        className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-surface)",
          color: "var(--ink-muted)",
        }}
      >
        未配置（使用外部模型）
      </span>
    );
  }
  if (available) {
    return (
      <span
        className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium"
        style={{
          borderColor: "var(--success)",
          backgroundColor: "var(--success-soft)",
          color: "var(--success)",
        }}
      >
        <CheckCircle2 size={11} />
        <span>优先服务中</span>
      </span>
    );
  }
  return (
    <span
      className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium"
      title={lastError ?? undefined}
      style={{
        borderColor: "var(--warning)",
        backgroundColor: "var(--warning-soft)",
        color: "var(--warning)",
      }}
    >
      <AlertTriangle size={11} />
      <span>不可用（已回退外部模型 · 每 5 分钟自动重连）</span>
    </span>
  );
}

function renderLocalModelError(
  configured: boolean,
  available: boolean,
  lastError?: string | null
) {
  if (!configured || available || !lastError?.trim()) return null;
  return (
    <div
      className="selectable rounded-[4px] border px-2.5 py-1.5 font-mono text-[11px]"
      style={{
        borderColor: "var(--warning)",
        backgroundColor: "var(--warning-soft)",
        color: "var(--warning)",
      }}
    >
      最近失败原因：{lastError}
    </div>
  );
}

export function SettingsView({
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
  syncLogs = [],
  refreshToken = 0,
  onClearSyncLogs,
  onTriggerRssSync,
  onTriggerActiveSearch,
  onTriggerBookmarkSync,
  initialSection = null,
  onConsumeInitialSection,
}: SettingsViewProps) {
  const [section, setSection] = useState<SettingsSection>(initialSection ?? "sources");
  const [logFilter, setLogFilter] = useState<
    "all" | "interest_gen" | "daily_sync" | "active_search" | "bookmark_sync"
  >("all");
  const [settings, setSettings] = useState<SettingsConfig | null>(null);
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
  const [dirty, setDirty] = useState(false);
  const dirtyRef = useRef(false);
  dirtyRef.current = dirty;
  const editVersion = useRef(0);
  const editSettings = (next: SettingsConfig) => {
    editVersion.current++;
    setDirty(true);
    setSettings(next);
  };
  const [modelTierTab, setModelTierTab] = useState<"external" | "local">("external");
  const [loadingSettings, setLoadingSettings] = useState(true);
  const [chromeDiag, setChromeDiag] = useState<ChromeBridgeDiagnostics | null>(null);
  const [connectivityByTier, setConnectivityByTier] = useState<{
    external: ApiConnectivityResult | null;
    local: ApiConnectivityResult | null;
  }>({ external: null, local: null });
  const connectivity = connectivityByTier[modelTierTab];
  const [jobRuns, setJobRuns] = useState<JobRunRecord[]>([]);
  const [loadingJobs, setLoadingJobs] = useState(false);
  const [jobsLoaded, setJobsLoaded] = useState(false);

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
  const hasDraft = dirty || !!newCorpusDir || !!newSkillDir || editingStoragePathOpen;
  useEffect(() => { onDirtyChange(hasDraft); }, [hasDraft, onDirtyChange]);
  const [pickingCorpusDir, setPickingCorpusDir] = useState(false);
  const [pickingSkillDir, setPickingSkillDir] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testingApi, setTestingApi] = useState(false);
  const [checkingChrome, setCheckingChrome] = useState(false);
  const [chromeLoaded, setChromeLoaded] = useState(false);
  const [coldStarting, setColdStarting] = useState(false);
  const [startingBookmarkSync, setStartingBookmarkSync] = useState(false);
  const [clearingFetched, setClearingFetched] = useState(false);
  const [clearingActiveSearch, setClearingActiveSearch] = useState(false);
  const [clearingProfileWiki, setClearingProfileWiki] = useState(false);
  const [cancellingTask, setCancellingTask] = useState<CollectionTaskKind | null>(null);
  const [pendingResetAction, setPendingResetAction] = useState<PendingResetAction | null>(null);

  const isInterestRunning = coldStarting || Boolean(status?.interest_gen_running);
  const isRssSyncing = syncing || Boolean(status?.syncing);
  const isActiveSearching = activeSearchRunning || Boolean(status?.active_search_running);
  const syncingBookmarks =
    startingBookmarkSync || bookmarkSyncRunning || Boolean(status?.bookmark_sync_running);
  const anyCollectionRunning = Boolean(
    isInterestRunning || isRssSyncing || isActiveSearching || syncingBookmarks || switchingDir
  );

  // Refresh bookmark platform stats & RSS sync timestamps when any background track completes.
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
                      }
                    : f;
                }),
              }
            : normalizeSettingsForUi(fresh)
        );
      })
      .catch(() => {
        // non-fatal
      });
    return () => {
      cancelled = true;
    };
  }, [refreshToken]);

  // Load core settings asynchronously without blocking the page shell or waiting on Chrome bridge.
  useEffect(() => {
    let cancelled = false;
    setLoadingSettings(true);
    getSettings()
      .then((cfg) => {
        if (!cancelled) setSettings(normalizeSettingsForUi(cfg));
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载设置失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingSettings(false);
      });
    getUiAppearance()
      .then((prefs) => {
        if (cancelled) return;
        setAppearance(prefs);
        const uiCustom = Boolean(prefs.ui_font_family && !isPresetFontFamily(prefs.ui_font_family));
        setUiFontCustomOpen(uiCustom);
        setUiFontCustomDraft(prefs.ui_font_family);
        const widgetCustom = Boolean(
          prefs.widget_font_family && !isPresetFontFamily(prefs.widget_font_family)
        );
        setWidgetFontCustomOpen(widgetCustom);
        setWidgetFontCustomDraft(prefs.widget_font_family);
        setWidgetIntervalDraft(String(prefs.widget_page_interval_secs));
      })
      .catch(() => {
        // App.tsx surfaces appearance read errors at boot
      });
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
          if (!dirtyRef.current && versionAtStart === editVersion.current) {
            setSettings(normalizeSettingsForUi(fresh));
          } else {
            setSettings((prev) =>
              prev
                ? {
                    ...prev,
                    local_llm_available: fresh.local_llm_available,
                    local_llm_last_error: fresh.local_llm_last_error,
                    local_translate_available: fresh.local_translate_available,
                    local_translate_last_error: fresh.local_translate_last_error,
                    local_asr_available: fresh.local_asr_available,
                    local_asr_last_error: fresh.local_asr_last_error,
                    local_jev_available: fresh.local_jev_available,
                    local_jev_last_error: fresh.local_jev_last_error,
                  }
                : normalizeSettingsForUi(fresh)
            );
          }
        })
        .catch(() => {
          // non-fatal
        });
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
        ...(patch.theme !== undefined ? { theme: patch.theme } : {}),
        ...(patch.tray_enabled !== undefined ? { tray_enabled: patch.tray_enabled } : {}),
        ...(patch.desktop_widget_enabled !== undefined
          ? { desktop_widget_enabled: patch.desktop_widget_enabled }
          : {}),
        ...(patch.ui_font_family !== undefined ? { ui_font_family: patch.ui_font_family } : {}),
        ...(patch.ui_font_size !== undefined ? { ui_font_size: patch.ui_font_size } : {}),
        ...(patch.widget_font_family !== undefined
          ? { widget_font_family: patch.widget_font_family }
          : {}),
        ...(patch.widget_font_size !== undefined ? { widget_font_size: patch.widget_font_size } : {}),
        ...(patch.widget_feed_mode !== undefined ? { widget_feed_mode: patch.widget_feed_mode } : {}),
        ...(patch.widget_page_interval_secs !== undefined
          ? { widget_page_interval_secs: patch.widget_page_interval_secs }
          : {}),
        ...(patch.reset_widget_bounds
          ? { widget_x: null, widget_y: null, widget_width: 360, widget_height: 438 }
          : {}),
      };
      setAppearance(optimistic);
      if (patch.theme !== undefined) applyTheme(optimistic.theme);
      if (patch.ui_font_family !== undefined || patch.ui_font_size !== undefined) {
        applyUiTypography(optimistic.ui_font_family, optimistic.ui_font_size);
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
        applyUiTypography(saved.ui_font_family, saved.ui_font_size);
        if (successMessage) onNotify(successMessage);
      }
    } catch (err) {
      if (seq === appearanceSeq.current) {
        onNotify(`更新界面设置失败：${String(err)}`);
        getUiAppearance()
          .then((fresh) => {
            if (seq === appearanceSeq.current) {
              setAppearance(fresh);
              applyTheme(fresh.theme);
              applyUiTypography(fresh.ui_font_family, fresh.ui_font_size);
            }
          })
          .catch(() => {});
      }
    } finally {
      pendingAppearanceOps.current = Math.max(0, pendingAppearanceOps.current - 1);
    }
  };

  // Lazily check Chrome 19825 bridge asynchronously when opening the collection config section.
  useEffect(() => {
    if (section !== "sources" || chromeLoaded) return;
    let cancelled = false;
    setCheckingChrome(true);
    checkChromeBridge()
      .then((diag) => {
        if (!cancelled) {
          setChromeDiag(diag);
          setChromeLoaded(true);
          onBridgeStatusChange?.(diag.connected);
        }
      })
      .catch((err) => {
        if (!cancelled) onNotify(`检测 Chrome 扩展桥失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setCheckingChrome(false);
      });
    return () => {
      cancelled = true;
    };
  }, [section, chromeLoaded, onBridgeStatusChange, onNotify]);

  const pendingScrollChromeDiagRef = useRef(false);

  useEffect(() => {
    if (!initialSection) return;
    setSection(initialSection);
    if (initialSection === "sources") {
      setChromeLoaded(false);
      pendingScrollChromeDiagRef.current = true;
    }
    onConsumeInitialSection?.();
  }, [initialSection, onConsumeInitialSection]);

  useEffect(() => {
    if (section !== "sources" || !settings || !pendingScrollChromeDiagRef.current) return;
    pendingScrollChromeDiagRef.current = false;
    window.requestAnimationFrame(() => {
      document
        .getElementById("chrome-bridge-diagnostics")
        ?.scrollIntoView({ behavior: "smooth", block: "start" });
    });
  }, [section, settings]);

  // Lazily load job run logs when opening the schedule & logs section.
  useEffect(() => {
    if (section !== "schedule" || jobsLoaded) return;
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
        if (!cancelled) onNotify(`加载任务日志失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingJobs(false);
      });
    return () => {
      cancelled = true;
    };
  }, [section, jobsLoaded, onNotify]);

  // Lazily load top-level storage directories when opening "目录设置".
  useEffect(() => {
    if (section !== "corpus" || storageDirsLoaded) return;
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
        if (!cancelled) onNotify(`读取顶级存储目录失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingStorageDirs(false);
      });
    return () => {
      cancelled = true;
    };
  }, [section, storageDirsLoaded, onNotify]);

  const handleSave = async (config = settings, successMessage?: string, fallbackMessage?: string) => {
    if (!config || saving) return;
    const version = editVersion.current;
    setSaving(true);
    try {
      const clamped: SettingsConfig = {
        ...config,
        theme,
        max_bookmarks_per_platform: Math.max(1, Math.min(500, config.max_bookmarks_per_platform)),
      };
      const saved = await saveSettings(clamped);
      if (version === editVersion.current) {
        setSettings(normalizeSettingsForUi(saved));
        setDirty(false);
        onNotify(successMessage ?? "设置已保存");
      } else {
        onNotify("保存完成，之后编辑的内容仍待保存");
      }
      onSettingsSaved?.();
    } catch (err) {
      onNotify(`${fallbackMessage ?? "保存设置失败"}：${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleOpmlFile = async (file: File) => {
    try {
      const xml = await file.text();
      const res = await importOpml({ opml_xml: xml });
      const fresh = await getSettings();
      setSettings((prev) =>
        prev
          ? {
              ...prev,
              rss_feeds: fresh.rss_feeds,
            }
          : normalizeSettingsForUi(fresh)
      );
      onNotify(`OPML 导入完成：新增 ${res.imported_count} 个源，共 ${res.total_feeds} 个订阅源`);
    } catch (err) {
      onNotify(`导入 OPML 失败：${String(err)}`);
    }
  };

  const handleRefreshChrome = async () => {
    setCheckingChrome(true);
    try {
      const diag = await checkChromeBridge();
      setChromeDiag(diag);
      setChromeLoaded(true);
      onBridgeStatusChange?.(diag.connected);
    } catch (err) {
      onNotify(`检测 Chrome 扩展桥失败：${String(err)}`);
    } finally {
      setCheckingChrome(false);
    }
  };

  const handleRefreshJobs = async () => {
    setLoadingJobs(true);
    try {
      const runs = await listJobRuns(25);
      setJobRuns(runs);
      setJobsLoaded(true);
    } catch (err) {
      onNotify(`刷新任务日志失败：${String(err)}`);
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
      onNotify(`唤起登录失败：${String(err)}`);
    }
  };

  const handleTestConnectivity = async () => {
    if (!settings) return;
    const tier = modelTierTab;
    setTestingApi(true);
    try {
      if (tier === "local") {
        const isLocalLlmConfigured = Boolean(
          settings.local_llm_base_url.trim() && settings.local_llm_model.trim()
        );
        const isLocalTranslateConfigured = Boolean(
          settings.local_translate_base_url.trim() && settings.local_translate_model.trim()
        );
        const isLocalAsrConfigured = Boolean(
          settings.local_asr_base_url.trim() && settings.local_asr_model.trim()
        );
        const isLocalJevConfigured = settings.local_jev_enabled;
        const res = await testApiConnectivity({
          target_tier: "local",
          llm_base_url: settings.local_llm_base_url,
          llm_model: settings.local_llm_model,
          llm_api_key_input: settings.local_llm_api_key_input,
          translate_base_url: settings.local_translate_base_url,
          translate_model: settings.local_translate_model,
          translate_api_key_input: settings.local_translate_api_key_input,
          asr_base_url: settings.local_asr_base_url,
          asr_model: settings.local_asr_model,
          asr_api_key_input: settings.local_asr_api_key_input,
          jev_mode: settings.local_jev_enabled ? settings.local_jev_mode : undefined,
          jev_base_url: settings.local_jev_base_url,
          jev_model: settings.local_jev_model,
          jev_api_key_input: settings.local_jev_api_key_input,
        });
        setConnectivityByTier((prev) => ({ ...prev, local: res }));
        if (
          (isLocalLlmConfigured && res.llm_ok) ||
          (isLocalTranslateConfigured && res.translate_ok) ||
          (isLocalAsrConfigured && res.asr_ok) ||
          (isLocalJevConfigured && res.jev_ok)
        ) {
          setSettings((prev) =>
            prev
              ? {
                  ...prev,
                  ...(isLocalLlmConfigured && res.llm_ok
                    ? { local_llm_available: true, local_llm_last_error: null }
                    : {}),
                  ...(isLocalTranslateConfigured && res.translate_ok
                    ? { local_translate_available: true, local_translate_last_error: null }
                    : {}),
                  ...(isLocalAsrConfigured && res.asr_ok
                    ? { local_asr_available: true, local_asr_last_error: null }
                    : {}),
                  ...(isLocalJevConfigured && res.jev_ok
                    ? { local_jev_available: true, local_jev_last_error: null }
                    : {}),
                }
              : prev
          );
        }
      } else {
        const res = await testApiConnectivity({
          target_tier: "external",
          llm_base_url: settings.llm_base_url,
          llm_model: settings.llm_model,
          llm_api_key_input: settings.llm_api_key_input,
          translate_base_url: settings.translate_base_url,
          translate_model: settings.translate_model,
          translate_api_key_input: settings.translate_api_key_input,
          asr_base_url: settings.asr_base_url,
          asr_model: settings.asr_model,
          asr_api_key_input: settings.asr_api_key_input,
          jev_mode: settings.jev_mode,
          jev_base_url: settings.jev_base_url,
          jev_model: settings.jev_model,
          jev_api_key_input: settings.jev_api_key_input,
        });
        setConnectivityByTier((prev) => ({ ...prev, external: res }));
      }
    } catch (err) {
      onNotify(`连通性测试失败：${String(err)}`);
    } finally {
      setTestingApi(false);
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
      onNotify(`中断执行失败：${String(err)}`);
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
        bookmark_platforms: settings.bookmark_platforms.filter((p) => p.enabled).map((p) => p.platform),
        max_bookmarks_per_platform: Math.min(500, settings.max_bookmarks_per_platform),
        reset_existing: resetExisting,
      });
      onNotify(
        `${resetExisting ? "已清空并完成重新冷启动" : "冷启动完成"}：摄取 ${res.ingested_docs} 篇本地文档、${res.bookmark_items} 条收藏，生成 ${res.wiki_pages_created} 篇初始 Wiki`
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
            : normalizeSettingsForUi(freshSettings)
        );
      }
    } catch (err) {
      onNotify(`冷启动失败：${String(err)}`);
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
      onNotify(`抓取社媒收藏失败：${String(err)}`);
    } finally {
      setStartingBookmarkSync(false);
    }
  };

  const handleSyncBookmarksClick = (e: MouseEvent<HTMLButtonElement>) => {
    if (syncingBookmarks) return;
    if (e.ctrlKey) {
      e.preventDefault();
      e.stopPropagation();
      if (status?.interest_gen_running || isRssSyncing || isActiveSearching) return;
      setPendingResetAction("bookmarks");
      return;
    }
    void handleSyncBookmarks(false);
  };

  const handleSyncBookmarksContextMenu = (e: MouseEvent<HTMLButtonElement>) => {
    if (e.ctrlKey) {
      e.preventDefault();
      e.stopPropagation();
      if (syncingBookmarks || status?.interest_gen_running || isRssSyncing || isActiveSearching) {
        return;
      }
      setPendingResetAction("bookmarks");
    }
  };

  const handleColdStartClick = (e: MouseEvent<HTMLButtonElement>) => {
    if (coldStarting || status?.interest_gen_running || !settings) return;
    if (e.ctrlKey) {
      e.preventDefault();
      e.stopPropagation();
      if (syncingBookmarks || isRssSyncing || isActiveSearching) return;
      setPendingResetAction("cold_start");
      return;
    }
    void handleColdStart(false);
  };

  const handleColdStartContextMenu = (e: MouseEvent<HTMLButtonElement>) => {
    if (e.ctrlKey) {
      e.preventDefault();
      e.stopPropagation();
      if (
        coldStarting ||
        status?.interest_gen_running ||
        syncingBookmarks ||
        isRssSyncing ||
        isActiveSearching ||
        !settings
      ) {
        return;
      }
      setPendingResetAction("cold_start");
    }
  };

  const handleClearFetchedFeed = async () => {
    if (clearingFetched || isRssSyncing || switchingDir) return;
    setClearingFetched(true);
    try {
      const res = await clearFetchedFeed();
      setSettings((prev) =>
        prev
          ? {
              ...prev,
              rss_feeds: prev.rss_feeds.map((f) => ({
                ...f,
                last_sync_at: null,
                last_error: null,
              })),
            }
          : prev
      );
      onFetchedFeedCleared?.();
      onNotify(
        `已清除 ${res.deleted_items} 条已抓取 RSS 内容，并重置 ${res.reset_rss_sources} 个 RSS 源缓存`
      );
    } catch (err) {
      onNotify(`清除 RSS 抓取失败：${String(err)}`);
    } finally {
      setClearingFetched(false);
    }
  };

  const handleClearFetchedActiveSearch = async () => {
    if (clearingActiveSearch || isActiveSearching || switchingDir) return;
    setClearingActiveSearch(true);
    try {
      const res = await clearFetchedActiveSearch();
      onFetchedFeedCleared?.();
      onNotify(`已清除 ${res.deleted_items} 条已抓取的主动搜索内容`);
    } catch (err) {
      onNotify(`清除主动搜索失败：${String(err)}`);
    } finally {
      setClearingActiveSearch(false);
    }
  };

  const handleClearProfileAndWiki = async () => {
    if (clearingProfileWiki || anyCollectionRunning) return;
    setClearingProfileWiki(true);
    try {
      const res = await clearGeneratedProfileAndWiki();
      onProfileWikiCleared?.();
      if (!onProfileWikiCleared) {
        onFetchedFeedCleared?.();
      }
      onNotify(
        `已清除生成的关注方向、认知画像与个人知识库（清理 ${res.cleared_watched_docs} 篇监控目录缓存，保留 ${res.preserved_custom_keywords} 个自定义关键词）`
      );
    } catch (err) {
      onNotify(`清除失败：${String(err)}`);
    } finally {
      setClearingProfileWiki(false);
    }
  };

  const handleConfirmResetAction = async () => {
    const action = pendingResetAction;
    if (!action) return;
    setPendingResetAction(null);
    if (action === "bookmarks") {
      await handleSyncBookmarks(true);
    } else if (action === "fetched_feed") {
      await handleClearFetchedFeed();
    } else if (action === "fetched_active_search") {
      await handleClearFetchedActiveSearch();
    } else if (action === "clear_profile_wiki") {
      await handleClearProfileAndWiki();
    } else {
      await handleColdStart(true);
    }
  };

  const normalizeDir = (value: string): string => {
    const trimmed = value.trim();
    if (trimmed.length <= 1) return trimmed;
    return trimmed.replace(/[\\/]+$/, "");
  };

  const handleRefreshStorageDirs = async () => {
    setLoadingStorageDirs(true);
    try {
      const dirs = await getStorageDirectories();
      setStorageDirs(dirs);
      setStorageDirsLoaded(true);
    } catch (err) {
      onNotify(`刷新存储目录列表失败：${String(err)}`);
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
        onNotify("所选路径与当前数据主目录相同，无需切换");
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
      onNotify("数据主目录当前已是默认目录");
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
        title: "选择数据主目录",
        default_path: storageDirs.current_path,
      });
      if (picked) {
        openStorageSwitchModal(picked);
      }
    } catch (err) {
      onNotify(`打开本地目录选择器失败：${String(err)}`);
    } finally {
      setPickingStorageDir(false);
    }
  };

  const handleConfirmStorageSwitch = async (moveExistingContents: boolean) => {
    if (!pendingDirSwitch || switchingDir) return;
    if (hasDraft || hasOtherDrafts || saving) {
      setPendingDirSwitch(null);
      onNotify("有未保存的输入或进行中的创作，请先处理后再切换目录。");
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
      setSettings(normalizeSettingsForUi(res.settings));

      listJobRuns(25)
        .then((runs) => {
          setJobRuns(runs);
          setJobsLoaded(true);
        })
        .catch(() => {
          // non-fatal
        });

      if (res.requires_restart && !res.restarting) {
        setPendingRestartNotice(res.message);
      } else {
        setPendingRestartNotice(null);
      }

      if (onStorageDirectorySwitched) {
        onStorageDirectorySwitched(res.app_status, res.settings, res.message);
      } else {
        onNotify(res.message);
      }
    } catch (err) {
      onNotify(`切换数据主目录失败：${String(err)}`);
    } finally {
      setSwitchingDir(false);
    }
  };

  const handleRestartApp = async () => {
    if (restartingApp) return;
    if (hasDraft || hasOtherDrafts || saving) {
      onNotify("有未保存的输入或进行中的创作，请先处理后再重启。");
      return;
    }
    setRestartingApp(true);
    try {
      await restartApp();
    } catch (err) {
      setRestartingApp(false);
      onNotify(`重启应用失败：${String(err)}`);
    }
  };

  const persistDirectoryUpdate = async (
    next: SettingsConfig,
    successMessage: string,
    fallbackMessage: string
  ) => {
    editSettings(next);
    await handleSave(next, successMessage, fallbackMessage);
  };

  const addCorpusDirPath = async (rawPath: string) => {
    if (!settings) return;
    const candidate = normalizeDir(rawPath);
    if (!candidate) return;
    if (settings.corpus_dirs.some((d) => normalizeDir(d) === candidate)) {
      onNotify(`该文档目录已在列表中：${candidate}`);
      return;
    }
    const next: SettingsConfig = {
      ...settings,
      corpus_dirs: [...settings.corpus_dirs, candidate],
    };
    await persistDirectoryUpdate(
      next,
      `已添加本地文档目录并自动触发关注点生成：${candidate}`,
      "已添加本地文档目录到列表，请点击左下角「保存更改」重试"
    );
  };

  const handlePickCorpusDir = async () => {
    if (!settings || pickingCorpusDir) return;
    setPickingCorpusDir(true);
    try {
      const picked = await pickDirectory({
        title: "选择本地个人文档目录",
        default_path: settings.corpus_dirs[settings.corpus_dirs.length - 1],
      });
      if (picked) {
        await addCorpusDirPath(picked);
      }
    } catch (err) {
      onNotify(`打开本地目录选择器失败：${String(err)}`);
    } finally {
      setPickingCorpusDir(false);
    }
  };

  const handleRemoveCorpusDir = async (idx: number) => {
    if (!settings) return;
    const removed = settings.corpus_dirs[idx];
    const next: SettingsConfig = {
      ...settings,
      corpus_dirs: settings.corpus_dirs.filter((_, i) => i !== idx),
    };
    await persistDirectoryUpdate(
      next,
      `已移除本地文档目录：${removed}`,
      "已从列表移除目录，请点击左下角「保存更改」重试"
    );
  };

  const addSkillDirPath = async (rawPath: string) => {
    if (!settings) return;
    const candidate = normalizeDir(rawPath);
    if (!candidate) return;
    if (settings.skill_dirs.some((d) => normalizeDir(d) === candidate)) {
      onNotify(`该 Skills 目录已挂载：${candidate}`);
      return;
    }
    const next: SettingsConfig = {
      ...settings,
      skill_dirs: [...settings.skill_dirs, candidate],
    };
    await persistDirectoryUpdate(
      next,
      `已挂载 Skills 目录：${candidate}`,
      "已添加 Skills 目录到列表，请点击左下角「保存更改」重试"
    );
  };

  const handlePickSkillDir = async () => {
    if (!settings || pickingSkillDir) return;
    setPickingSkillDir(true);
    try {
      const picked = await pickDirectory({
        title: "选择 Pi Agent Skills 目录",
        default_path: settings.skill_dirs[settings.skill_dirs.length - 1],
      });
      if (picked) {
        await addSkillDirPath(picked);
      }
    } catch (err) {
      onNotify(`打开本地目录选择器失败：${String(err)}`);
    } finally {
      setPickingSkillDir(false);
    }
  };

  const handleRemoveSkillDir = async (idx: number) => {
    if (!settings || idx === 0) return;
    const removed = settings.skill_dirs[idx];
    const next: SettingsConfig = {
      ...settings,
      skill_dirs: settings.skill_dirs.filter((_, i) => i !== idx),
    };
    await persistDirectoryUpdate(
      next,
      `已移除 Skills 目录：${removed}`,
      "已从列表移除 Skills 目录，请点击左下角「保存更改」重试"
    );
  };

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left section nav */}
      <div
        className="chrome flex w-[210px] shrink-0 flex-col justify-between border-r p-2.5"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div className="space-y-0.5">
          {SECTIONS.map((s) => (
            <button
              key={s.id}
              type="button"
              aria-selected={section === s.id}
              onClick={() => setSection(s.id)}
              className="list-row block w-full rounded-[5px] px-2.5 py-1.5 text-left text-[12.5px]"
              style={{
                fontWeight: section === s.id ? 600 : 400,
                color: section === s.id ? "var(--ink)" : "var(--ink-secondary)",
              }}
            >
              {s.label}
            </button>
          ))}
        </div>

        <button
          type="button"
          data-save
          title={formatShortcut("Mod+S")}
          disabled={saving || !settings}
          onClick={() => void handleSave()}
          className="btn-base btn-primary w-full"
        >
          <Save size={13} />
          <span>{saving ? "保存中…" : dirty ? "保存更改" : "保存全部设置"}</span>
        </button>
      </div>

      {/* Right panel */}
      <div
        key={section}
        className="scroll-region min-w-0 flex-1 px-6 py-5"
        style={{ backgroundColor: "var(--bg-surface)" }}
      >
        <div className="mx-auto max-w-[820px] space-y-6">
          {/* 1. Sources & OPML */}
          {section === "sources" && !settings && (
            <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
              {loadingSettings ? "正在读取订阅源与采集配置…" : "暂未读取到配置"}
            </div>
          )}
          {section === "sources" && settings && (
            <>
              <section className="space-y-3">
                <div className="flex items-center justify-between">
                  <div>
                    <h2 className="text-[14px] font-semibold">RSS 订阅源与 OPML 导入</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      当前共 {settings.rss_feeds.length} 个订阅源，支持条件请求（ETag / Last-Modified）。
                    </p>
                  </div>
                  <label className="btn-base btn-secondary">
                    <Upload size={12} />
                    <span>导入 OPML 文件</span>
                    <input
                      type="file"
                      accept=".opml,.xml"
                      className="hidden"
                      onChange={(e) => {
                        const file = e.target.files?.[0];
                        if (file) void handleOpmlFile(file);
                      }}
                    />
                  </label>
                </div>

                <div
                  className="max-h-[220px] overflow-auto rounded-[6px] border"
                  style={{ borderColor: "var(--border)" }}
                >
                  {settings.rss_feeds.map((feed, idx) => (
                    <div
                      key={feed.id}
                      className="flex items-center justify-between border-b px-3 py-1.5 text-[12.5px] last:border-b-0"
                      style={{ borderColor: "var(--border)" }}
                    >
                      <label className="flex min-w-0 flex-1 items-center gap-2">
                        <input
                          type="checkbox"
                          checked={feed.enabled}
                          onChange={(e) => {
                            const next = [...settings.rss_feeds];
                            next[idx] = { ...feed, enabled: e.target.checked };
                            editSettings({ ...settings, rss_feeds: next });
                          }}
                        />
                        <Rss size={12} style={{ color: "var(--accent)", flexShrink: 0 }} />
                        <span className="truncate font-medium">{feed.title}</span>
                        <span className="selectable truncate font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                          {feed.xml_url}
                        </span>
                      </label>
                      <button
                        type="button"
                        onClick={() =>
                          editSettings({
                            ...settings,
                            rss_feeds: settings.rss_feeds.filter((_, i) => i !== idx),
                          })
                        }
                        className="btn-base btn-ghost btn-sm px-1"
                        aria-label="删除订阅源"
                      >
                        <Trash2 size={12} />
                      </button>
                    </div>
                  ))}
                </div>
              </section>

              <section className="grid grid-cols-1 gap-5 border-t pt-5 md:grid-cols-2" style={{ borderColor: "var(--border)" }}>
                <div>
                  <h3 className="mb-2 text-[13px] font-semibold">6 平台主动搜索开关</h3>
                  <div className="space-y-1.5">
                    {settings.active_search_platforms.map((p, idx) => (
                      <label
                        key={p.platform}
                        className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12.5px]"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                      >
                        <span className="uppercase font-medium">{p.platform}</span>
                        <input
                          type="checkbox"
                          checked={p.enabled}
                          onChange={(e) => {
                            const next = [...settings.active_search_platforms];
                            next[idx] = { ...p, enabled: e.target.checked };
                            editSettings({ ...settings, active_search_platforms: next });
                          }}
                        />
                      </label>
                    ))}
                  </div>

                  <div className="mt-3 space-y-2 rounded-[5px] border p-3" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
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
                            editSettings({ ...settings, active_search_max_per_hour: v });
                          }}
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
                            editSettings({ ...settings, active_search_interval_mins: v });
                          }}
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
                    <h3 className="text-[13px] font-semibold">4 平台外部收藏同步与硬上限</h3>
                    <button
                      type="button"
                      disabled={syncingBookmarks}
                      onClick={handleSyncBookmarksClick}
                      onContextMenu={handleSyncBookmarksContextMenu}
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
                                ? "Saved"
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
                        <span className="flex items-center gap-2 min-w-0">
                          <span className="uppercase font-medium">{p.platform}</span>
                          {scopeHint && (
                            <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                              {scopeHint}
                            </span>
                          )}
                        </span>
                        <span className="flex items-center gap-2.5 shrink-0">
                          <span
                            className="font-mono text-[11.5px] tabular-nums"
                            style={{ color: "var(--ink-secondary)" }}
                            title={`已抓取 ${fetchedCount} 条 / 平台收藏总数 ${remoteTotal ?? "尚未获取"}`}
                          >
                            {fetchedCount}/{remoteTotal ?? "—"}
                          </span>
                          <input
                            type="checkbox"
                            checked={p.enabled}
                            onChange={(e) => {
                              const next = [...settings.bookmark_platforms];
                              next[idx] = { ...p, enabled: e.target.checked };
                              editSettings({ ...settings, bookmark_platforms: next });
                            }}
                          />
                        </span>
                      </label>
                      );
                    })}
                  </div>

                  <div className="mt-3 rounded-[5px] border p-3" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <label className="flex items-center justify-between text-[12.5px]">
                      <span>每平台收藏拉取上限（硬上限 ≤ 500）</span>
                      <input
                        type="number"
                        min={1}
                        max={500}
                        value={settings.max_bookmarks_per_platform}
                        onChange={(e) => {
                          const v = Math.max(1, Math.min(500, Number(e.target.value) || 1));
                          editSettings({ ...settings, max_bookmarks_per_platform: v });
                        }}
                        className="input-desktop w-[84px] text-right tabular-nums"
                      />
                    </label>
                  </div>
                </div>
              </section>

              {/* Chrome 19825 Bridge Diagnostics (merged at bottom of 采集配置) */}
              <section
                id="chrome-bridge-diagnostics"
                className="space-y-4 border-t pt-5"
                style={{ borderColor: "var(--border)" }}
              >
                <div className="flex items-center justify-between">
                  <div>
                    <h2 className="text-[14px] font-semibold">Chrome Extension（127.0.0.1:19825）实时诊断</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      通过本地 Chrome 登录态读取只读检索与 4 平台收藏，未登录平台支持一键唤起登录且不阻断其他平台。
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={syncingBookmarks}
                      onClick={handleSyncBookmarksClick}
                      onContextMenu={handleSyncBookmarksContextMenu}
                      title="按住 Ctrl 点击可清空已抓取收藏并重新抓取"
                      className="btn-base btn-primary"
                    >
                      <Bookmark size={12} />
                      <span>{syncingBookmarks ? "抓取中…" : "抓取社媒收藏"}</span>
                    </button>
                    <button
                      type="button"
                      disabled={checkingChrome}
                      onClick={() => void handleRefreshChrome()}
                      className="btn-base btn-secondary"
                    >
                      <RefreshCw size={12} className={checkingChrome ? "animate-spin" : ""} />
                      <span>{checkingChrome ? "检测中…" : "重新检测"}</span>
                    </button>
                  </div>
                </div>

                {checkingChrome && !chromeDiag && (
                  <div
                    className="rounded-[6px] border px-4 py-3 text-[12.5px]"
                    style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)", color: "var(--ink-muted)" }}
                  >
                    正在检测本地 Chrome 扩展桥（127.0.0.1:19825）与平台登录态…
                  </div>
                )}

                {chromeDiag && (
                  <>
                    <div
                      className="flex items-center justify-between rounded-[6px] border px-4 py-3"
                      style={{
                        borderColor: chromeDiag.connected ? "var(--success)" : "var(--danger)",
                        backgroundColor: chromeDiag.connected ? "var(--success-soft)" : "var(--danger-soft)",
                      }}
                    >
                      <div className="flex items-center gap-2 text-[13px] font-medium">
                        <Chrome size={15} />
                        <span>
                          {chromeDiag.connected
                            ? `已连接本地 Chrome 桥（${chromeDiag.endpoint} · 扩展 v${chromeDiag.extension_version ?? "unknown"}）`
                            : `未检测到本地 Chrome 扩展桥（${chromeDiag.endpoint}）`}
                        </span>
                      </div>
                    </div>

                    <div className="space-y-2">
                      {chromeDiag.platforms.map((p) => (
                        <div
                          key={p.platform}
                          className="flex items-center justify-between rounded-[6px] border px-3.5 py-2.5"
                          style={{
                            borderColor: "var(--border)",
                            backgroundColor: "var(--bg-canvas)",
                          }}
                        >
                          <div className="flex items-center gap-2.5">
                            {p.logged_in ? (
                              <CheckCircle2 size={15} style={{ color: "var(--success)" }} />
                            ) : (
                              <XCircle size={15} style={{ color: "var(--danger)" }} />
                            )}
                            <div>
                              <div className="text-[13px] font-semibold uppercase">{p.platform}</div>
                              <div className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                                {p.account_hint ? `${p.account_hint} · ` : ""}
                                {p.message}
                              </div>
                            </div>
                          </div>

                          <button
                            type="button"
                            onClick={() => void handlePlatformLogin(p.platform)}
                            className={`btn-base btn-sm ${p.logged_in ? "btn-secondary" : "btn-primary"}`}
                          >
                            {p.logged_in ? "刷新会话" : "一键登录"}
                          </button>
                        </div>
                      ))}
                    </div>
                  </>
                )}
              </section>
            </>
          )}

          {/* 1b. Collection Progress & Live Logs */}
          {section === "progress" && (
            <div className="space-y-5">
              {/* Interest generation / cold-start progress card */}
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">关注点生成进度（排他单例）</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      展示本地文档扫描、社媒收藏聚类、P01 分批提取、P02 认知归约与初始 Wiki 演化的实时进度与排队状态。
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={isInterestRunning || clearingProfileWiki || switchingDir || !settings}
                      onClick={handleColdStartClick}
                      onContextMenu={handleColdStartContextMenu}
                      title="按住 Ctrl 点击可清空已抓取内容并重新冷启动"
                      className="btn-base btn-primary btn-sm"
                    >
                      <Play
                        size={12}
                        className={isInterestRunning ? "animate-pulse" : ""}
                      />
                      <span>
                        {isInterestRunning
                          ? "冷启动/生成中…"
                          : "执行分阶段认知冷启动"}
                      </span>
                    </button>
                    {isInterestRunning && (
                      <button
                        type="button"
                        disabled={cancellingTask === "cold_start"}
                        onClick={() => void handleCancelTask("cold_start")}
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
                      onClick={() => setPendingResetAction("clear_profile_wiki")}
                      title="清除自动生成的关注方向、认知画像与个人知识库（保留自定义关键词与本地/上传原文档）"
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
                  const stageTotal = INTEREST_PIPELINE_STAGES.length;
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
                        Math.round(((stageIdx + subRatio) / stageTotal) * 100)
                      );
                    }
                    if (interestRunning) return 5;
                    return status?.interests_ready ? 100 : 0;
                  })();

                  const stageName =
                    INTEREST_PIPELINE_STAGES.find((s) => s.id === liveInterestProgress?.stage)
                      ?.label ??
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
                      ? "关注点已生成，可直接点击「立即同步」开始抓取或等待定时任务"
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
                        <div className="flex items-center gap-2 min-w-0">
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
                        <span
                          className="shrink-0 tabular-nums font-mono text-[11.5px]"
                          style={{ color: "var(--ink-secondary)" }}
                        >
                          {interestRunning &&
                          liveInterestProgress &&
                          liveInterestProgress.total > 0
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

                      <div
                        className="h-2 w-full overflow-hidden rounded-full"
                        style={{ backgroundColor: "var(--bg-subtle)" }}
                      >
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
                          const isSeen =
                            seenInterestStages.has(st.id) ||
                            (!interestRunning && liveInterestProgress?.kind === "completed");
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

              {/* 2. Independent RSS sync progress card */}
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">RSS 每日采集与推荐进度（独立线程）</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      独立拉取 RSS 订阅源并立即完成去重、本地 CPU / JEV 筛选、全文抓取与摘要排序，不被 6 平台主动搜索或收藏抓取阻塞。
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
                        onClick={() => void handleCancelTask("rss_sync")}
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
                      onClick={() => setPendingResetAction("fetched_feed")}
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
                    syncLogs
                      .filter((l) => l.category === "daily_sync")
                      .map((l) => l.stage)
                  );
                  const activeStage = isRssSyncing ? liveProgress?.stage : null;

                  return (
                    <div className="space-y-3">
                      <div className="flex items-center justify-between text-[12px]">
                        <div className="flex items-center gap-2 min-w-0">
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
                        <span className="shrink-0 tabular-nums font-mono text-[11.5px]" style={{ color: "var(--ink-secondary)" }}>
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

                      <div
                        className="h-2 w-full overflow-hidden rounded-full"
                        style={{ backgroundColor: "var(--bg-subtle)" }}
                      >
                        <div
                          className="h-full transition-all duration-200"
                          style={{
                            width: `${pct}%`,
                            backgroundColor: isFailed
                              ? "var(--danger)"
                              : liveProgress?.jev_degraded
                                ? "var(--warning)"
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

              {/* 3. Independent 6-platform active search progress card */}
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">6 平台主动搜索进度（独立线程）</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      独立执行 P03 搜索规划、按每小时频控与间隔节流抓取 6 平台线索，并独立完成筛选、全文抓取与摘要入流。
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
                        onClick={() => void handleCancelTask("active_search")}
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
                      onClick={() => setPendingResetAction("fetched_active_search")}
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
                    syncLogs
                      .filter((l) => l.category === "active_search")
                      .map((l) => l.stage)
                  );
                  const activeStage = isActiveSearching ? liveActiveSearchProgress?.stage : null;

                  return (
                    <div className="space-y-3">
                      <div className="flex items-center justify-between text-[12px]">
                        <div className="flex items-center gap-2 min-w-0">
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
                        <span className="shrink-0 tabular-nums font-mono text-[11.5px]" style={{ color: "var(--ink-secondary)" }}>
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

                      <div
                        className="h-2 w-full overflow-hidden rounded-full"
                        style={{ backgroundColor: "var(--bg-subtle)" }}
                      >
                        <div
                          className="h-full transition-all duration-200"
                          style={{
                            width: `${pct}%`,
                            backgroundColor: isFailed
                              ? "var(--danger)"
                              : liveActiveSearchProgress?.jev_degraded
                                ? "var(--warning)"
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

              {/* 4. Independent 4-platform bookmark sync progress card */}
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">4 平台外部收藏抓取进度（独立线程）</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      独立抓取 Twitter / 知乎 / 微博 / Reddit 外部收藏与点赞并入库；有新增收藏时自动排队触发关注点演化，不阻塞 RSS 与主动搜索。
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={syncingBookmarks}
                      onClick={handleSyncBookmarksClick}
                      onContextMenu={handleSyncBookmarksContextMenu}
                      title="按住 Ctrl 点击可清空已抓取收藏并重新抓取"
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
                          Math.round(
                            (liveBookmarkProgress.completed / liveBookmarkProgress.total) * 100
                          )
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
                        <div className="flex items-center gap-2 min-w-0">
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
                        <span className="shrink-0 tabular-nums font-mono text-[11.5px]" style={{ color: "var(--ink-secondary)" }}>
                          {syncingBookmarks &&
                          liveBookmarkProgress &&
                          liveBookmarkProgress.total > 0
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

                      <div
                        className="h-2 w-full overflow-hidden rounded-full"
                        style={{ backgroundColor: "var(--bg-subtle)" }}
                      >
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

              {/* Live streaming log panel */}
              {(() => {
                const resolveCategory = (entry: SyncLogEntry): "interest_gen" | "daily_sync" | "active_search" | "bookmark_sync" => {
                  if (entry.category) return entry.category;
                  if (
                    entry.job_id === "interest_gen" ||
                    entry.stage === "cold_start" ||
                    INTEREST_PIPELINE_STAGES.some((s) => s.id === entry.stage)
                  ) {
                    return "interest_gen";
                  }
                  if (entry.stage === "active_search") return "active_search";
                  if (entry.stage === "bookmarks" || entry.stage === "bookmark_sync") return "bookmark_sync";
                  return "daily_sync";
                };
                const interestLogCount = syncLogs.filter((e) => resolveCategory(e) === "interest_gen").length;
                const rssLogCount = syncLogs.filter((e) => resolveCategory(e) === "daily_sync").length;
                const searchLogCount = syncLogs.filter((e) => resolveCategory(e) === "active_search").length;
                const bookmarkLogCount = syncLogs.filter((e) => resolveCategory(e) === "bookmark_sync").length;
                const filteredLogs = syncLogs.filter((entry) => {
                  if (logFilter === "all") return true;
                  return resolveCategory(entry) === logFilter;
                });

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
                          ] as const
                        ).map((tab) => (
                          <button
                            key={tab.id}
                            type="button"
                            onClick={() => setLogFilter(tab.id)}
                            className="rounded-[4px] border px-2 py-0.5 transition-colors"
                            style={{
                              borderColor:
                                logFilter === tab.id ? "var(--accent)" : "var(--border)",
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
                          暂无匹配的实时日志。触发关注点生成、RSS 采集、6 平台主动搜索或抓取社媒收藏后，将在此实时输出各阶段进度与报错详情。
                        </div>
                      ) : (
                        <div className="space-y-1">
                          {[...filteredLogs].reverse().map((entry) => {
                            const stageLabel = LOG_STAGE_LABELS[entry.stage] ?? entry.stage;
                            const isInterest = resolveCategory(entry) === "interest_gen";
                            return (
                              <div key={entry.id} className="flex items-start gap-2">
                                <span
                                  className="shrink-0 tabular-nums"
                                  style={{ color: "var(--ink-muted)" }}
                                >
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

          {/* 3. Directory Settings: Top-Level Storage Directories, Corpus Dirs & Skills Dirs */}
          {section === "corpus" && !settings && (
            <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
              {loadingSettings ? "正在读取目录设置…" : "暂未读取到配置"}
            </div>
          )}
          {section === "corpus" && settings && (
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
                  <div className="flex items-center gap-2 min-w-0">
                    <Sparkles size={14} className={status.interest_gen_running ? "animate-pulse shrink-0" : "shrink-0"} />
                    <span className="truncate">
                      {status.interest_gen_running
                        ? `${status.interest_gen_stage ?? "正在排他单例生成关注点"}${
                            status.interest_gen_queued > 0
                              ? ` · 队列待更新 ${status.interest_gen_queued} 项`
                              : ""
                          }`
                        : status.interests_ready
                          ? "关注点已生成就绪，可点击右上角「立即同步」抓取内容或等待定时任务触发；更新文档或抓取新收藏会自动排队更新。"
                          : "尚未生成关注点，当前不会执行内容抓取与智能推荐。选择本地文档目录、上传写作内容或在「采集进度」中抓取社媒收藏后将自动启动生成。"}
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
                  <div className="flex items-center gap-2 min-w-0">
                    <AlertTriangle size={14} className="shrink-0" />
                    <span className="selectable">
                      {pendingRestartNotice} — 为使进程级环境变量与运行时彻底生效，请重启应用。
                    </span>
                  </div>
                  <button
                    type="button"
                    disabled={restartingApp}
                    onClick={() => void handleRestartApp()}
                    className="btn-base btn-primary btn-sm shrink-0"
                  >
                    <RefreshCw size={12} className={restartingApp ? "animate-spin" : ""} />
                    <span>{restartingApp ? "重启中…" : "重启应用"}</span>
                  </button>
                </div>
              )}

              {/* Main storage root directory (all subdirectories derive from root) */}
              <section className="space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="flex items-center gap-1.5 text-[14px] font-semibold">
                      <HardDrive size={14} style={{ color: "var(--accent)" }} />
                      <span>数据主目录</span>
                    </h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      仅需设置数据主目录；配置、数据库、Wiki、缓存、社媒图片、上传、导出与会话子目录均自动跟随主目录。
                    </p>
                  </div>
                  <button
                    type="button"
                    disabled={loadingStorageDirs}
                    onClick={() => void handleRefreshStorageDirs()}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <RefreshCw size={12} className={loadingStorageDirs ? "animate-spin" : ""} />
                    <span>{loadingStorageDirs ? "刷新中…" : "刷新目录"}</span>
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
                    正在读取数据主目录状态…
                  </div>
                ) : storageDirs ? (
                  <div
                    className="rounded-[6px] border"
                    style={{
                      borderColor: "var(--border)",
                      backgroundColor: "var(--bg-canvas)",
                    }}
                  >
                    <div className="space-y-2 px-3.5 py-3" style={{ borderColor: "var(--border)" }}>
                      <div className="flex flex-wrap items-start justify-between gap-2">
                        <div className="min-w-0 flex-1 space-y-0.5">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                              当前主目录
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
                              {storageDirs.is_custom ? "自定义" : "默认"}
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
                                切换后建议重启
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
                              默认路径：{storageDirs.default_path}
                            </div>
                          )}
                          <div
                            className="selectable truncate font-mono text-[11px]"
                            style={{ color: "var(--ink-muted)" }}
                            title={storageDirs.bootstrap_config_path}
                          >
                            引导配置：{storageDirs.bootstrap_config_path}
                          </div>
                        </div>

                        <div className="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            disabled={pickingStorageDir || switchingDir}
                            onClick={() => void handlePickStorageDir()}
                            className="btn-base btn-secondary btn-sm"
                          >
                            <FolderOpen size={12} />
                            <span>{pickingStorageDir ? "选择中…" : "更改主目录…"}</span>
                          </button>
                          <button
                            type="button"
                            disabled={switchingDir}
                            onClick={() => {
                              if (editingStoragePathOpen) {
                                setEditingStoragePathOpen(false);
                              } else {
                                setEditingStoragePathOpen(true);
                                setEditingStoragePath(storageDirs.current_path);
                              }
                            }}
                            className="btn-base btn-ghost btn-sm"
                            title="手动输入主目录路径"
                          >
                            <Pencil size={12} />
                            <span>输入路径</span>
                          </button>
                          {storageDirs.is_custom && (
                            <button
                              type="button"
                              disabled={switchingDir}
                              onClick={() => openStorageSwitchModal(null)}
                              className="btn-base btn-ghost btn-sm"
                              style={{ color: "var(--accent)" }}
                            >
                              <RotateCcw size={12} />
                              <span>恢复默认</span>
                            </button>
                          )}
                        </div>
                      </div>

                      {editingStoragePathOpen && (
                        <div className="flex items-center gap-2 pt-1">
                          <input
                            type="text"
                            value={editingStoragePath}
                            onChange={(e) => setEditingStoragePath(e.target.value)}
                            onKeyDown={(e) => {
                              if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                              if (e.key === "Enter" && editingStoragePath.trim()) {
                                e.preventDefault();
                                openStorageSwitchModal(editingStoragePath);
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                setEditingStoragePathOpen(false);
                              }
                            }}
                            placeholder="输入目标数据主目录绝对路径…"
                            spellCheck={false}
                            autoComplete="off"
                            className="input-desktop flex-1 font-mono text-[12px]"
                          />
                          <button
                            type="button"
                            disabled={!editingStoragePath.trim() || switchingDir}
                            onClick={() => openStorageSwitchModal(editingStoragePath)}
                            className="btn-base btn-primary btn-sm shrink-0"
                          >
                            下一步
                          </button>
                          <button
                            type="button"
                            onClick={() => setEditingStoragePathOpen(false)}
                            className="btn-base btn-ghost btn-sm shrink-0"
                          >
                            取消
                          </button>
                        </div>
                      )}
                    </div>
                  </div>
                ) : null}
              </section>

              <section className="space-y-3 border-t pt-5" style={{ borderColor: "var(--border)" }}>
                <div>
                  <h2 className="text-[14px] font-semibold">本地个人文档目录（.md / .txt / .docx / .pdf）</h2>
                  <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                    自动忽略 .DS_Store 等隐藏文件，添加目录或更新写作文件将自动触发/排队更新关注点。如需手动抓取收藏或执行冷启动，请前往「采集进度」。
                  </p>
                </div>

                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={saving || pickingCorpusDir}
                    onClick={() => void handlePickCorpusDir()}
                    className="btn-base btn-secondary shrink-0"
                  >
                    <FolderOpen size={13} />
                    <span>{pickingCorpusDir ? "选择中…" : "选择本地目录"}</span>
                  </button>
                  <input
                    type="text"
                    aria-label="本地文档目录"
                    disabled={saving}
                    value={newCorpusDir}
                    onChange={(e) => setNewCorpusDir(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                      if (e.key === "Enter" && newCorpusDir.trim()) {
                        e.preventDefault();
                        const val = newCorpusDir;
                        setNewCorpusDir("");
                        void addCorpusDirPath(val);
                      }
                    }}
                    placeholder="或手动输入/粘贴本地文档目录绝对路径…"
                    spellCheck={false}
                    className="input-desktop flex-1 font-mono text-[12px]"
                  />
                  <button
                    type="button"
                    disabled={saving || !newCorpusDir.trim()}
                    onClick={() => {
                      const val = newCorpusDir;
                      setNewCorpusDir("");
                      void addCorpusDirPath(val);
                    }}
                    className="btn-base btn-secondary shrink-0"
                  >
                    <FolderPlus size={13} />
                    <span>添加路径</span>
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
                      暂未添加本地个人文档目录，点击「选择本地目录」选择存放文章、演讲稿或笔记的文件夹。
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
                        onClick={() => void handleRemoveCorpusDir(i)}
                        className="btn-base btn-ghost btn-sm px-1"
                        aria-label="移除本地文档目录"
                      >
                        <Trash2 size={12} />
                      </button>
                    </div>
                  ))}
                </div>
              </section>

              <section className="space-y-3 border-t pt-5" style={{ borderColor: "var(--border)" }}>
                <h2 className="text-[14px] font-semibold">Pi Agent Skills 目录管理</h2>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={saving || pickingSkillDir}
                    onClick={() => void handlePickSkillDir()}
                    className="btn-base btn-secondary shrink-0"
                  >
                    <FolderOpen size={13} />
                    <span>{pickingSkillDir ? "选择中…" : "选择本地目录"}</span>
                  </button>
                  <input
                    type="text"
                    aria-label="Skills 目录"
                    disabled={saving}
                    value={newSkillDir}
                    onChange={(e) => setNewSkillDir(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                      if (e.key === "Enter" && newSkillDir.trim()) {
                        e.preventDefault();
                        const val = newSkillDir;
                        setNewSkillDir("");
                        void addSkillDirPath(val);
                      }
                    }}
                    placeholder="或手动输入/粘贴自定义 SKILL.md 目录路径…"
                    spellCheck={false}
                    className="input-desktop flex-1 font-mono text-[12px]"
                  />
                  <button
                    type="button"
                    disabled={saving || !newSkillDir.trim()}
                    onClick={() => {
                      const val = newSkillDir;
                      setNewSkillDir("");
                      void addSkillDirPath(val);
                    }}
                    className="btn-base btn-secondary shrink-0"
                  >
                    <FolderPlus size={13} />
                    <span>挂载路径</span>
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
                          内置默认
                        </span>
                      ) : (
                        <button
                          type="button"
                          disabled={saving}
                          onClick={() => void handleRemoveSkillDir(i)}
                          className="btn-base btn-ghost btn-sm px-1"
                          aria-label="移除 Skills 目录"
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

          {/* 4. LLM & JEV API Config */}
          {section === "models" && !settings && (
            <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
              {loadingSettings ? "正在读取模型接口配置…" : "暂未读取到配置"}
            </div>
          )}
          {section === "models" && settings && (() => {
            const localLlmConfigured = Boolean(
              settings.local_llm_base_url.trim() && settings.local_llm_model.trim()
            );
            const localTranslateConfigured = Boolean(
              settings.local_translate_base_url.trim() && settings.local_translate_model.trim()
            );
            const localAsrConfigured = Boolean(
              settings.local_asr_base_url.trim() && settings.local_asr_model.trim()
            );
            const localJevIsBm25 =
              settings.local_jev_enabled && settings.local_jev_mode === "local_cpu";
            const localJevConfigured = settings.local_jev_enabled;

            return (
            <div className="space-y-5">
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0 flex-1">
                  <h2 className="text-[14px] font-semibold">模型配置</h2>
                  <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                    优先调用已配置的本地模型；当本地对应模型未配置或不可用时自动无缝回退至外部模型，后台每 5 分钟独立探测并在恢复连通后自动重新加入服务（API Key 均以 AES-256-GCM 加密保存在本地 config/secrets.enc）。
                  </p>
                </div>
                <button
                  type="button"
                  disabled={testingApi}
                  onClick={() => void handleTestConnectivity()}
                  className="btn-base btn-secondary shrink-0"
                >
                  <Activity size={12} />
                  <span>
                    {testingApi
                      ? "测试中…"
                      : modelTierTab === "local"
                        ? "测试本地模型"
                        : "测试连通性"}
                  </span>
                </button>
              </div>

              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="segmented" role="tablist" aria-label="模型配置层级">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={modelTierTab === "external"}
                    aria-pressed={modelTierTab === "external"}
                    onClick={() => setModelTierTab("external")}
                    className="segmented-item"
                  >
                    外部模型
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={modelTierTab === "local"}
                    aria-pressed={modelTierTab === "local"}
                    onClick={() => setModelTierTab("local")}
                    className="segmented-item"
                  >
                    本地模型
                  </button>
                </div>
                <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                  {modelTierTab === "external"
                    ? "Fallback 兜底：本地模型未配置或不可用时自动启用"
                    : "优先调用：留空的类别将自动使用「外部模型」对应配置"}
                </span>
              </div>

              {connectivity && (
                <div
                  className="selectable grid grid-cols-1 gap-2 rounded-[6px] border p-3 text-[12px] sm:grid-cols-2"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.llm_ok ? "var(--success)" : "var(--danger)" }}>
                      {modelTierTab === "local" ? "本地主推理模型" : "主推理模型"} {connectivity.llm_ok ? "正常" : "失败"}
                    </span>
                    {connectivity.llm_latency_ms !== null && (
                      <span className="ml-1.5 tabular-nums">({connectivity.llm_latency_ms}ms)</span>
                    )}
                    <div style={{ color: "var(--ink-secondary)" }}>{connectivity.llm_message}</div>
                  </div>
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.translate_ok ? "var(--success)" : "var(--danger)" }}>
                      {modelTierTab === "local" ? "本地翻译模型" : "翻译模型"} {connectivity.translate_ok ? "正常" : "失败"}
                    </span>
                    {connectivity.translate_latency_ms !== null && (
                      <span className="ml-1.5 tabular-nums">({connectivity.translate_latency_ms}ms)</span>
                    )}
                    <div style={{ color: "var(--ink-secondary)" }}>{connectivity.translate_message}</div>
                  </div>
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.asr_ok ? "var(--success)" : "var(--warning)" }}>
                      {modelTierTab === "local" ? "本地 ASR" : "OpenRouter ASR"} {connectivity.asr_ok ? "正常" : "未就绪"}
                    </span>
                    {connectivity.asr_latency_ms !== null && (
                      <span className="ml-1.5 tabular-nums">({connectivity.asr_latency_ms}ms)</span>
                    )}
                    <div style={{ color: "var(--ink-secondary)" }}>{connectivity.asr_message}</div>
                  </div>
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.jev_ok ? "var(--success)" : "var(--warning)" }}>
                      {modelTierTab === "local"
                        ? localJevIsBm25
                          ? connectivity.jev_ok
                            ? "BM25 本地引擎 正常"
                            : "BM25 本地引擎 异常"
                          : `本地 JEV ${connectivity.jev_ok ? "正常" : "不可用"}`
                        : settings.jev_mode === "local_cpu"
                          ? connectivity.jev_ok
                            ? "BM25 本地引擎 正常"
                            : "BM25 本地引擎 异常"
                          : `JEV ${connectivity.jev_ok ? "正常" : "降级"}`}
                    </span>
                    {connectivity.jev_latency_ms !== null && (
                      <span className="ml-1.5 tabular-nums">({connectivity.jev_latency_ms}ms)</span>
                    )}
                    <div style={{ color: "var(--ink-secondary)" }}>{connectivity.jev_message}</div>
                  </div>
                </div>
              )}

              {modelTierTab === "external" ? (
                <>
                  {/* Primary LLM (External) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        Base URL
                        <input
                          type="text"
                          value={settings.llm_base_url}
                          onChange={(e) => editSettings({ ...settings, llm_base_url: e.target.value })}
                          spellCheck={false}
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                      <label className="block text-[12px]">
                        模型 ID
                        <input
                          type="text"
                          value={settings.llm_model}
                          onChange={(e) => editSettings({ ...settings, llm_model: e.target.value })}
                          spellCheck={false}
                          placeholder={DEFAULT_OPENROUTER_LLM_MODEL}
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                    </div>
                    <label className="block text-[12px]">
                      <span className="flex items-center gap-1.5">
                        <KeyRound size={12} />
                        <span>LLM API Key（{settings.llm_api_key_configured ? "已加密保存，留空保持不变" : "未配置"}）</span>
                      </span>
                      <input
                        type="password"
                        value={settings.llm_api_key_input ?? ""}
                        onChange={(e) => editSettings({ ...settings, llm_api_key_input: e.target.value })}
                        autoComplete="off"
                        placeholder="输入 LLM 独立密钥以更新本地加密配置…"
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                  </section>

                  {/* Translation Model (External) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <h3 className="text-[13px] font-semibold">翻译模型</h3>
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        Base URL
                        <input
                          type="text"
                          value={settings.translate_base_url}
                          onChange={(e) => editSettings({ ...settings, translate_base_url: e.target.value })}
                          spellCheck={false}
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                      <label className="block text-[12px]">
                        模型 ID
                        <input
                          type="text"
                          value={settings.translate_model}
                          onChange={(e) => editSettings({ ...settings, translate_model: e.target.value })}
                          spellCheck={false}
                          placeholder={DEFAULT_OPENROUTER_LLM_MODEL}
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                    </div>
                    <label className="block text-[12px]">
                      <span className="flex items-center gap-1.5">
                        <KeyRound size={12} />
                        <span>
                          翻译模型 API Key（
                          {settings.translate_api_key_configured
                            ? "已加密保存，留空保持不变"
                            : "未配置，与主模型同 Base URL 时默认复用主模型密钥"}
                          ）
                        </span>
                      </span>
                      <input
                        type="password"
                        value={settings.translate_api_key_input ?? ""}
                        onChange={(e) =>
                          editSettings({ ...settings, translate_api_key_input: e.target.value })
                        }
                        autoComplete="off"
                        placeholder="输入翻译模型独立密钥以更新本地加密配置…"
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                  </section>

                  {/* OpenRouter ASR (External) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <h3 className="text-[13px] font-semibold">
                      语音转写（ASR · YouTube 无字幕兜底）
                    </h3>
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        ASR Base URL
                        <input
                          type="text"
                          value={settings.asr_base_url}
                          onChange={(e) => editSettings({ ...settings, asr_base_url: e.target.value })}
                          spellCheck={false}
                          placeholder={DEFAULT_OPENROUTER_JEV_BASE_URL}
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                      <label className="block text-[12px]">
                        ASR 模型 ID
                        <input
                          type="text"
                          value={settings.asr_model}
                          onChange={(e) => editSettings({ ...settings, asr_model: e.target.value })}
                          spellCheck={false}
                          placeholder={DEFAULT_OPENROUTER_ASR_MODEL}
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                    </div>
                    <label className="block text-[12px]">
                      <span className="flex items-center gap-1.5">
                        <KeyRound size={12} />
                        <span>
                          OpenRouter ASR API Key（
                          {settings.asr_api_key_configured
                            ? "已加密保存，留空保持不变"
                            : "未配置，主模型或翻译模型使用 OpenRouter 时自动复用"}
                          ）
                        </span>
                      </span>
                      <input
                        type="password"
                        value={settings.asr_api_key_input ?? ""}
                        onChange={(e) =>
                          editSettings({ ...settings, asr_api_key_input: e.target.value })
                        }
                        autoComplete="off"
                        placeholder="输入 OpenRouter ASR 密钥以更新本地加密配置…"
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                  </section>

                  {/* Relevance & Ranking Engine (External) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-[13px] font-semibold">相关性筛选与推荐模式（BM25 / JEV）</h3>
                      <div className="segmented" role="radiogroup">
                        <button
                          type="button"
                          aria-pressed={settings.jev_mode === "local_cpu"}
                          onClick={() => {
                            if (settings.jev_mode === "local_cpu") return;
                            editSettings({
                              ...settings,
                              jev_mode: "local_cpu",
                              jev_model: "blink-multilingual-64M-int8",
                              jev_api_key_input: "",
                            });
                          }}
                          className="segmented-item"
                        >
                          BM25 模式（默认）
                        </button>
                        <button
                          type="button"
                          aria-pressed={settings.jev_mode === "openrouter_decisions"}
                          onClick={() => {
                            if (settings.jev_mode === "openrouter_decisions") return;
                            const trimmedUrl = settings.jev_base_url.trim().replace(/\/+$/, "");
                            const nextBaseUrl =
                              settings.jev_mode === "typesafe_direct" ||
                              !trimmedUrl ||
                              trimmedUrl === DEFAULT_TYPESAFE_JEV_BASE_URL
                                ? DEFAULT_OPENROUTER_JEV_BASE_URL
                                : settings.jev_base_url;
                            const trimmedModel = settings.jev_model.trim();
                            const nextModel =
                              !trimmedModel ||
                              trimmedModel === "blink-multilingual-64M-int8" ||
                              trimmedModel === "typesafe/jev-1.16" ||
                              trimmedModel === "typesafe-systemone"
                                ? "cloudflare/clef-flash"
                                : settings.jev_model;
                            editSettings({
                              ...settings,
                              jev_mode: "openrouter_decisions",
                              jev_base_url: nextBaseUrl,
                              jev_model: nextModel,
                              jev_api_key_input: "",
                            });
                          }}
                          className="segmented-item"
                        >
                          JEV · OpenRouter
                        </button>
                      </div>
                    </div>
                    {settings.jev_mode === "local_cpu" ? (
                      <div
                        className="rounded-[5px] border px-3 py-2.5 text-[12px] leading-relaxed"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)", color: "var(--ink-secondary)" }}
                      >
                        <div className="font-medium" style={{ color: "var(--ink)" }}>
                          当前为 BM25 本地混合排序模式（默认，零外部 API 消耗、无需密钥）
                        </div>
                        <div className="mt-1">
                          融合 <span className="font-mono">jieba-rs</span> 中英双语多字段 BM25F + 随应用打包的{" "}
                          <span className="font-mono">blink-multilingual-64M-int8</span>（<span className="font-mono">model2vec-rs</span> 256 维静态多语种语义向量）+
                          Rocchio 正/负反馈原型与跨语言 MMR 去重，自动筛选每日 Top 40 高价值内容进入 LLM 摘要。如需切换回云端 JEV 评估，直接点击上方 JEV 选项即可。
                        </div>
                      </div>
                    ) : (
                      <>
                        <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                          <label className="block text-[12px]">
                            JEV Base URL
                            <input
                              type="text"
                              value={settings.jev_base_url}
                              onChange={(e) => editSettings({ ...settings, jev_base_url: e.target.value })}
                              spellCheck={false}
                              className="input-desktop mt-1 w-full font-mono text-[12px]"
                            />
                          </label>
                          <label className="block text-[12px]">
                            JEV 模型
                            <input
                              type="text"
                              value={settings.jev_model}
                              onChange={(e) => editSettings({ ...settings, jev_model: e.target.value })}
                              spellCheck={false}
                              className="input-desktop mt-1 w-full font-mono text-[12px]"
                            />
                          </label>
                        </div>
                        <label className="block text-[12px]">
                          <span className="flex items-center gap-1.5">
                            <KeyRound size={12} />
                            <span>JEV API Key（{settings.jev_api_key_configured ? "已加密保存，留空保持不变" : "未配置"}）</span>
                          </span>
                          <input
                            type="password"
                            value={settings.jev_api_key_input ?? ""}
                            onChange={(e) => editSettings({ ...settings, jev_api_key_input: e.target.value })}
                            autoComplete="off"
                            placeholder="输入 JEV 独立密钥以更新本地加密配置…"
                            className="input-desktop mt-1 w-full font-mono text-[12px]"
                          />
                        </label>
                      </>
                    )}
                  </section>
                </>
              ) : (
                <>
                  {/* Primary LLM (Local) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
                      {renderLocalModelStatusBadge(
                        localLlmConfigured,
                        settings.local_llm_available,
                        settings.local_llm_last_error
                      )}
                    </div>
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        Base URL
                        <input
                          type="text"
                          value={settings.local_llm_base_url}
                          onChange={(e) =>
                            editSettings({ ...settings, local_llm_base_url: e.target.value })
                          }
                          spellCheck={false}
                          placeholder="http://127.0.0.1:11434/v1（留空使用外部模型）"
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                      <label className="block text-[12px]">
                        模型 ID
                        <input
                          type="text"
                          value={settings.local_llm_model}
                          onChange={(e) =>
                            editSettings({ ...settings, local_llm_model: e.target.value })
                          }
                          spellCheck={false}
                          placeholder="例如 qwen3:14b（留空使用外部模型）"
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                    </div>
                    <label className="block text-[12px]">
                      <span className="flex items-center gap-1.5">
                        <KeyRound size={12} />
                        <span>
                          本地 LLM API Key（
                          {settings.local_llm_api_key_configured
                            ? "已加密保存，留空保持不变"
                            : "未配置，本地服务无需鉴权时可留空"}
                          ）
                        </span>
                      </span>
                      <input
                        type="password"
                        value={settings.local_llm_api_key_input ?? ""}
                        onChange={(e) =>
                          editSettings({ ...settings, local_llm_api_key_input: e.target.value })
                        }
                        autoComplete="off"
                        placeholder="输入本地 LLM 密钥以更新本地加密配置…"
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                    {renderLocalModelError(
                      localLlmConfigured,
                      settings.local_llm_available,
                      settings.local_llm_last_error
                    )}
                  </section>

                  {/* Translation Model (Local) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-[13px] font-semibold">翻译模型</h3>
                      {renderLocalModelStatusBadge(
                        localTranslateConfigured,
                        settings.local_translate_available,
                        settings.local_translate_last_error
                      )}
                    </div>
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        Base URL
                        <input
                          type="text"
                          value={settings.local_translate_base_url}
                          onChange={(e) =>
                            editSettings({ ...settings, local_translate_base_url: e.target.value })
                          }
                          spellCheck={false}
                          placeholder="http://127.0.0.1:11434/v1（留空使用外部模型）"
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                      <label className="block text-[12px]">
                        模型 ID
                        <input
                          type="text"
                          value={settings.local_translate_model}
                          onChange={(e) =>
                            editSettings({ ...settings, local_translate_model: e.target.value })
                          }
                          spellCheck={false}
                          placeholder="例如 qwen3:8b（留空使用外部模型）"
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                    </div>
                    <label className="block text-[12px]">
                      <span className="flex items-center gap-1.5">
                        <KeyRound size={12} />
                        <span>
                          本地翻译模型 API Key（
                          {settings.local_translate_api_key_configured
                            ? "已加密保存，留空保持不变"
                            : "未配置，与本地主模型同 Base URL 时默认复用或留空"}
                          ）
                        </span>
                      </span>
                      <input
                        type="password"
                        value={settings.local_translate_api_key_input ?? ""}
                        onChange={(e) =>
                          editSettings({
                            ...settings,
                            local_translate_api_key_input: e.target.value,
                          })
                        }
                        autoComplete="off"
                        placeholder="输入本地翻译模型密钥以更新本地加密配置…"
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                    {renderLocalModelError(
                      localTranslateConfigured,
                      settings.local_translate_available,
                      settings.local_translate_last_error
                    )}
                  </section>

                  {/* ASR (Local) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-[13px] font-semibold">
                        语音转写（ASR · YouTube 无字幕兜底）
                      </h3>
                      {renderLocalModelStatusBadge(
                        localAsrConfigured,
                        settings.local_asr_available,
                        settings.local_asr_last_error
                      )}
                    </div>
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        ASR Base URL
                        <input
                          type="text"
                          value={settings.local_asr_base_url}
                          onChange={(e) =>
                            editSettings({ ...settings, local_asr_base_url: e.target.value })
                          }
                          spellCheck={false}
                          placeholder="http://127.0.0.1:8080/v1（留空使用外部模型）"
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                      <label className="block text-[12px]">
                        ASR 模型 ID
                        <input
                          type="text"
                          value={settings.local_asr_model}
                          onChange={(e) =>
                            editSettings({ ...settings, local_asr_model: e.target.value })
                          }
                          spellCheck={false}
                          placeholder="例如 whisper-large-v3-turbo（留空使用外部模型）"
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                    </div>
                    <label className="block text-[12px]">
                      <span className="flex items-center gap-1.5">
                        <KeyRound size={12} />
                        <span>
                          本地 ASR API Key（
                          {settings.local_asr_api_key_configured
                            ? "已加密保存，留空保持不变"
                            : "未配置，本地服务无需鉴权时可留空"}
                          ）
                        </span>
                      </span>
                      <input
                        type="password"
                        value={settings.local_asr_api_key_input ?? ""}
                        onChange={(e) =>
                          editSettings({ ...settings, local_asr_api_key_input: e.target.value })
                        }
                        autoComplete="off"
                        placeholder="输入本地 ASR 密钥以更新本地加密配置…"
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                    {renderLocalModelError(
                      localAsrConfigured,
                      settings.local_asr_available,
                      settings.local_asr_last_error
                    )}
                  </section>

                  {/* Relevance & Ranking Engine (Local) */}
                  <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <h3 className="text-[13px] font-semibold">相关性筛选与推荐模式（BM25 / JEV）</h3>
                        {renderLocalModelStatusBadge(
                          localJevConfigured,
                          settings.local_jev_available,
                          settings.local_jev_last_error
                        )}
                      </div>
                      <div className="segmented" role="radiogroup">
                        <button
                          type="button"
                          aria-pressed={localJevIsBm25}
                          onClick={() => {
                            if (localJevIsBm25) return;
                            editSettings({
                              ...settings,
                              local_jev_enabled: true,
                              local_jev_mode: "local_cpu",
                              local_jev_model: "blink-multilingual-64M-int8",
                              local_jev_api_key_input: "",
                            });
                          }}
                          className="segmented-item"
                        >
                          BM25 模式
                        </button>
                        <button
                          type="button"
                          aria-pressed={!localJevIsBm25}
                          onClick={() => {
                            if (!localJevIsBm25) return;
                            const nextModel =
                              settings.local_jev_model.trim() === "blink-multilingual-64M-int8"
                                ? ""
                                : settings.local_jev_model;
                            editSettings({
                              ...settings,
                              local_jev_mode: "openrouter_decisions",
                              local_jev_model: nextModel,
                              local_jev_enabled: Boolean(
                                settings.local_jev_base_url.trim() && nextModel.trim()
                              ),
                              local_jev_api_key_input: "",
                            });
                          }}
                          className="segmented-item"
                        >
                          JEV 本地接口
                        </button>
                      </div>
                    </div>
                    {localJevIsBm25 ? (
                      <div
                        className="rounded-[5px] border px-3 py-2.5 text-[12px] leading-relaxed"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)", color: "var(--ink-secondary)" }}
                      >
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <span className="font-medium" style={{ color: "var(--ink)" }}>
                            已显式启用本地 BM25 混合排序（零外部 API 消耗、无需密钥）
                          </span>
                          <button
                            type="button"
                            onClick={() =>
                              editSettings({
                                ...settings,
                                local_jev_enabled: false,
                                local_jev_mode: "openrouter_decisions",
                                local_jev_base_url: "",
                                local_jev_model: "",
                                local_jev_api_key_input: "",
                              })
                            }
                            className="btn-base btn-secondary btn-sm"
                          >
                            清空并跟随外部
                          </button>
                        </div>
                        <div className="mt-1">
                          融合 <span className="font-mono">jieba-rs</span> 中英双语多字段 BM25F + 随应用打包的{" "}
                          <span className="font-mono">blink-multilingual-64M-int8</span>（<span className="font-mono">model2vec-rs</span> 256 维静态多语种语义向量）+
                          Rocchio 正/负反馈原型与跨语言 MMR 去重。
                        </div>
                      </div>
                    ) : (
                      <>
                        <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                          <label className="block text-[12px]">
                            JEV Base URL
                            <input
                              type="text"
                              value={settings.local_jev_base_url}
                              onChange={(e) => {
                                const nextBaseUrl = e.target.value;
                                editSettings({
                                  ...settings,
                                  local_jev_mode: "openrouter_decisions",
                                  local_jev_base_url: nextBaseUrl,
                                  local_jev_enabled: Boolean(
                                    nextBaseUrl.trim() && settings.local_jev_model.trim()
                                  ),
                                });
                              }}
                              spellCheck={false}
                              placeholder="http://127.0.0.1:8000/v1（留空跟随外部配置）"
                              className="input-desktop mt-1 w-full font-mono text-[12px]"
                            />
                          </label>
                          <label className="block text-[12px]">
                            JEV 模型
                            <input
                              type="text"
                              value={settings.local_jev_model}
                              onChange={(e) => {
                                const nextModel = e.target.value;
                                editSettings({
                                  ...settings,
                                  local_jev_mode: "openrouter_decisions",
                                  local_jev_model: nextModel,
                                  local_jev_enabled: Boolean(
                                    settings.local_jev_base_url.trim() && nextModel.trim()
                                  ),
                                });
                              }}
                              spellCheck={false}
                              placeholder="例如 clef-flash（留空跟随外部配置）"
                              className="input-desktop mt-1 w-full font-mono text-[12px]"
                            />
                          </label>
                        </div>
                        <label className="block text-[12px]">
                          <span className="flex items-center gap-1.5">
                            <KeyRound size={12} />
                            <span>
                              本地 JEV API Key（
                              {settings.local_jev_api_key_configured
                                ? "已加密保存，留空保持不变"
                                : "未配置，本地服务无需鉴权时可留空"}
                              ）
                            </span>
                          </span>
                          <input
                            type="password"
                            value={settings.local_jev_api_key_input ?? ""}
                            onChange={(e) =>
                              editSettings({
                                ...settings,
                                local_jev_api_key_input: e.target.value,
                              })
                            }
                            autoComplete="off"
                            placeholder="输入本地 JEV 密钥以更新本地加密配置…"
                            className="input-desktop mt-1 w-full font-mono text-[12px]"
                          />
                        </label>
                      </>
                    )}
                    {renderLocalModelError(
                      localJevConfigured,
                      settings.local_jev_available,
                      settings.local_jev_last_error
                    )}
                  </section>
                </>
              )}
            </div>
            );
          })()}

          {/* 5. Appearance & Desktop RSS Widget (live saved, never marks dirty) */}
          {section === "appearance" && (
            <div className="space-y-5">
              {!appearance ? (
                <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
                  正在读取界面与 Widget 设置…
                </div>
              ) : (
                <>
                  {/* Card 1: Theme & Window Behavior */}
                  <section
                    className="space-y-3 rounded-[6px] border p-4"
                    style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                  >
                    <div>
                      <h2 className="text-[14px] font-semibold">外观与窗口行为</h2>
                      <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                        所有改动立即生效并自动保存，不影响未保存草稿。
                      </p>
                    </div>
                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        外观模式
                        <select
                          value={appearance.theme}
                          onChange={(e) => {
                            const nextTheme = e.target.value as ThemePreference;
                            void applyAppearancePatch({ theme: nextTheme });
                          }}
                          className="input-desktop mt-1 w-full"
                        >
                          <optgroup label="默认与系统">
                            {THEME_OPTIONS.filter((opt) => opt.group === "default").map((opt) => (
                              <option key={opt.value} value={opt.value}>
                                {opt.label}
                              </option>
                            ))}
                          </optgroup>
                          <optgroup label="Ropad 内建主题">
                            {THEME_OPTIONS.filter((opt) => opt.group === "ropad").map((opt) => (
                              <option key={opt.value} value={opt.value}>
                                {opt.label}
                              </option>
                            ))}
                          </optgroup>
                        </select>
                      </label>
                      {(() => {
                        const activeMeta =
                          THEME_OPTIONS.find((opt) => opt.value === appearance.theme) ??
                          THEME_OPTIONS[0];
                        return (
                          <div className="flex flex-col justify-end text-[12px]">
                            <span style={{ color: "var(--ink-secondary)" }}>当前色板预览</span>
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
                          void applyAppearancePatch({ tray_enabled: e.target.checked })
                        }
                      />
                      <span>关闭主窗口时最小化到系统托盘常驻</span>
                    </label>
                  </section>

                  {/* Card 2: Main Window Font & Size */}
                  <section
                    className="space-y-3 rounded-[6px] border p-4"
                    style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                  >
                    <div className="flex items-center justify-between gap-3">
                      <div>
                        <h2 className="text-[14px] font-semibold">主界面字体与字号</h2>
                        <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                          等比缩放主窗口全局文字，保持控件间距与桌面布局密度稳定。
                        </p>
                      </div>
                      <button
                        type="button"
                        onClick={() => {
                          setUiFontCustomOpen(false);
                          setUiFontCustomDraft("");
                          void applyAppearancePatch(
                            { ui_font_family: "", ui_font_size: 13 },
                            "已恢复主界面默认字体与字号"
                          );
                        }}
                        className="btn-base btn-secondary btn-sm shrink-0"
                      >
                        <RotateCcw size={12} />
                        <span>恢复默认</span>
                      </button>
                    </div>

                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <label className="block text-[12px]">
                        界面字体
                        <select
                          value={
                            uiFontCustomOpen || !isPresetFontFamily(appearance.ui_font_family)
                              ? CUSTOM_FONT_OPTION
                              : appearance.ui_font_family
                          }
                          onChange={(e) => {
                            const val = e.target.value;
                            if (val === CUSTOM_FONT_OPTION) {
                              setUiFontCustomOpen(true);
                              setUiFontCustomDraft(appearance.ui_font_family);
                            } else {
                              setUiFontCustomOpen(false);
                              setUiFontCustomDraft(val);
                              void applyAppearancePatch({ ui_font_family: val });
                            }
                          }}
                          className="input-desktop mt-1 w-full"
                        >
                          {FONT_FAMILY_PRESETS.map((p) => (
                            <option key={p.label} value={p.value}>
                              {p.label}
                            </option>
                          ))}
                          <option value={CUSTOM_FONT_OPTION}>自定义字体…</option>
                        </select>
                      </label>

                      <div className="block text-[12px]">
                        <div className="flex items-center justify-between">
                          <span>基准字号（11px – 18px）</span>
                          <span className="tabular-nums font-medium" style={{ color: "var(--ink)" }}>
                            {formatFontSizeLabel(appearance.ui_font_size)}
                          </span>
                        </div>
                        <input
                          type="range"
                          aria-label="主界面基准字号"
                          min={11}
                          max={18}
                          step={0.5}
                          value={appearance.ui_font_size}
                          onChange={(e) => {
                            const nextSize = Number(e.target.value);
                            void applyAppearancePatch({ ui_font_size: nextSize });
                          }}
                          className="mt-2.5 w-full accent-[var(--accent)]"
                        />
                      </div>
                    </div>

                    {uiFontCustomOpen && (
                      <div className="flex items-center gap-2 pt-0.5">
                        <input
                          type="text"
                          aria-label="自定义主界面字体名称"
                          value={uiFontCustomDraft}
                          onChange={(e) => setUiFontCustomDraft(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              void applyAppearancePatch({
                                ui_font_family: uiFontCustomDraft.trim(),
                              });
                            }
                          }}
                          placeholder="输入系统已安装字体名，如 LXGW WenKai 或 HarmonyOS Sans SC"
                          spellCheck={false}
                          className="input-desktop min-w-0 flex-1 text-[12.5px]"
                        />
                        <button
                          type="button"
                          onClick={() =>
                            void applyAppearancePatch({
                              ui_font_family: uiFontCustomDraft.trim(),
                            })
                          }
                          className="btn-base btn-secondary btn-sm shrink-0"
                        >
                          应用字体
                        </button>
                      </div>
                    )}
                  </section>

                  {/* Card 3: Desktop RSS Widget */}
                  {(() => {
                    const widgetMetrics = computeWidgetMinSize(appearance.widget_font_size);
                    return (
                      <section
                        className="space-y-3 rounded-[6px] border p-4"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                      >
                        <div className="flex items-start justify-between gap-3">
                          <div>
                            <h2 className="text-[14px] font-semibold">桌面 Widget</h2>
                            <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                              在桌面壁纸层无边框分页轮播当天未读 RSS 与主动搜索条目（全部或推荐），左键点击浏览器打开原文，右键点击在主界面浏览，点击后将在刷新下一页时自动移出列表。左键按住任意位置可拖动，右下角可缩放。
                            </p>
                          </div>
                          <button
                            type="button"
                            onClick={() =>
                              void applyAppearancePatch(
                                { reset_widget_bounds: true },
                                "已重置桌面 Widget 位置与默认大小"
                              )
                            }
                            className="btn-base btn-secondary btn-sm shrink-0"
                          >
                            <RotateCcw size={12} />
                            <span>重置位置与大小</span>
                          </button>
                        </div>

                        <label className="flex items-center gap-2 text-[12.5px] font-medium">
                          <input
                            type="checkbox"
                            checked={appearance.desktop_widget_enabled}
                            onChange={(e) =>
                              void applyAppearancePatch({
                                desktop_widget_enabled: e.target.checked,
                              })
                            }
                          />
                          <span>显示桌面 Widget</span>
                        </label>

                        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                          <label className="block text-[12px]">
                            播放内容
                            <select
                              aria-label="桌面 Widget 播放内容"
                              value={appearance.widget_feed_mode}
                              onChange={(e) => {
                                const nextMode =
                                  e.target.value === "recommended" ? "recommended" : "all";
                                void applyAppearancePatch({ widget_feed_mode: nextMode });
                              }}
                              className="input-desktop mt-1 w-full"
                            >
                              <option value="all">今日全部（RSS + 主动搜索，默认）</option>
                              <option value="recommended">今日推荐（RSS + 主动搜索）</option>
                            </select>
                          </label>

                          <label className="block text-[12px]">
                            翻页时间（2 – 300 秒）
                            <div className="mt-1 flex items-center gap-1.5">
                              <input
                                type="number"
                                aria-label="桌面 Widget 翻页时间（秒）"
                                min={2}
                                max={300}
                                step={1}
                                value={widgetIntervalDraft}
                                onChange={(e) => {
                                  const raw = e.target.value;
                                  setWidgetIntervalDraft(raw);
                                  if (widgetIntervalTimerRef.current !== null) {
                                    window.clearTimeout(widgetIntervalTimerRef.current);
                                    widgetIntervalTimerRef.current = null;
                                  }
                                  const parsed = Number(raw);
                                  if (
                                    raw.trim() !== "" &&
                                    Number.isFinite(parsed) &&
                                    parsed >= 2 &&
                                    parsed <= 300
                                  ) {
                                    const nextSecs = Math.round(parsed);
                                    widgetIntervalTimerRef.current = window.setTimeout(() => {
                                      widgetIntervalTimerRef.current = null;
                                      void applyAppearancePatch({
                                        widget_page_interval_secs: nextSecs,
                                      });
                                    }, 350);
                                  }
                                }}
                                onBlur={() => {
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
                                    void applyAppearancePatch({
                                      widget_page_interval_secs: clamped,
                                    });
                                  }
                                }}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter") {
                                    e.currentTarget.blur();
                                  }
                                }}
                                className="input-desktop w-full tabular-nums"
                              />
                              <span
                                className="shrink-0 text-[11.5px]"
                                style={{ color: "var(--ink-muted)" }}
                              >
                                秒
                              </span>
                            </div>
                          </label>
                        </div>

                        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                          <label className="block text-[12px]">
                            Widget 字体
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
                                  setWidgetFontCustomOpen(true);
                                  setWidgetFontCustomDraft(appearance.widget_font_family);
                                } else {
                                  setWidgetFontCustomOpen(false);
                                  setWidgetFontCustomDraft(val);
                                  void applyAppearancePatch({ widget_font_family: val });
                                }
                              }}
                              className="input-desktop mt-1 w-full"
                            >
                              {FONT_FAMILY_PRESETS.map((p) => (
                                <option key={p.label} value={p.value}>
                                  {p.label}
                                </option>
                              ))}
                              <option value={CUSTOM_FONT_OPTION}>自定义字体…</option>
                            </select>
                          </label>

                          <div className="block text-[12px]">
                            <div className="flex items-center justify-between">
                              <span>Widget 字号（11px – 24px）</span>
                              <span className="tabular-nums font-medium" style={{ color: "var(--ink)" }}>
                                {formatFontSizeLabel(appearance.widget_font_size)}
                              </span>
                            </div>
                            <input
                              type="range"
                              aria-label="桌面 Widget 字号"
                              min={11}
                              max={24}
                              step={0.5}
                              value={appearance.widget_font_size}
                              onChange={(e) => {
                                const nextSize = Number(e.target.value);
                                void applyAppearancePatch({ widget_font_size: nextSize });
                              }}
                              className="mt-2.5 w-full accent-[var(--accent)]"
                            />
                            <div className="mt-1 text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                              最小尺寸锁定 {widgetMetrics.minWidth}×{widgetMetrics.minHeight}px（保证至少 2 条 × 每行 20 字）
                            </div>
                          </div>
                        </div>

                        {widgetFontCustomOpen && (
                          <div className="flex items-center gap-2 pt-0.5">
                            <input
                              type="text"
                              aria-label="自定义 Widget 字体名称"
                              value={widgetFontCustomDraft}
                              onChange={(e) => setWidgetFontCustomDraft(e.target.value)}
                              onKeyDown={(e) => {
                                if (e.key === "Enter") {
                                  void applyAppearancePatch({
                                    widget_font_family: widgetFontCustomDraft.trim(),
                                  });
                                }
                              }}
                              placeholder="输入系统已安装字体名，如 LXGW WenKai 或 PingFang SC"
                              spellCheck={false}
                              className="input-desktop min-w-0 flex-1 text-[12.5px]"
                            />
                            <button
                              type="button"
                              onClick={() =>
                                void applyAppearancePatch({
                                  widget_font_family: widgetFontCustomDraft.trim(),
                                })
                              }
                              className="btn-base btn-secondary btn-sm shrink-0"
                            >
                              应用字体
                            </button>
                          </div>
                        )}
                      </section>
                    );
                  })()}
                </>
              )}
            </div>
          )}

          {/* 6. Tray Schedule & Job Logs */}
          {section === "schedule" && (
            <div className="space-y-5">
              {!settings ? (
                <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
                  {loadingSettings ? "正在读取定时调度配置…" : "暂未读取到配置"}
                </div>
              ) : (
                <section className="space-y-3 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                  <h2 className="text-[14px] font-semibold">四轨自动调度周期</h2>
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                    <label className="block text-[12px]">
                      RSS 每日采集与推荐
                      <select
                        value={settings.rss_interval_mins ?? 60}
                        onChange={(e) =>
                          editSettings({
                            ...settings,
                            rss_interval_mins: Number(e.target.value),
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
                      4 平台外部收藏抓取
                      <select
                        value={settings.bookmark_interval_mins ?? 240}
                        onChange={(e) =>
                          editSettings({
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
                          editSettings({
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
                    style={{
                      borderColor: "var(--border)",
                      backgroundColor: "var(--bg-surface)",
                    }}
                  >
                    <div className="font-medium" style={{ color: "var(--ink)" }}>
                      关注点生成与认知归约
                    </div>
                    <p className="mt-0.5 leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
                      首次配置语料或社媒收藏后自动破冰并串联首轮采集；日常距上次重算满 7 天且期间有新增个人文档或外部收藏时自动触发（7 天内无新增自动跳过）。
                    </p>
                  </div>

                  <p className="text-[11.5px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
                    启动及休眠唤醒后延迟 5 分钟后台执行；本机回环模型在 Mac GPU &gt; 50% 时自动按优先级单发排队（远端 Colab / 云端 API 不受限）；仅在异常时发送系统通知。
                  </p>
                </section>
              )}

              <section className="space-y-2">
                <div className="flex items-center justify-between">
                  <h3 className="text-[13.5px] font-semibold">后台任务运行日志</h3>
                  <button
                    type="button"
                    disabled={loadingJobs}
                    onClick={() => void handleRefreshJobs()}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <RefreshCw size={12} className={loadingJobs ? "animate-spin" : ""} />
                    <span>{loadingJobs ? "加载中…" : "刷新日志"}</span>
                  </button>
                </div>

                {loadingJobs && jobRuns.length === 0 ? (
                  <div className="rounded-[6px] border px-3 py-4 text-[12px]" style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}>
                    正在加载后台任务日志…
                  </div>
                ) : (
                <div className="overflow-hidden rounded-[6px] border" style={{ borderColor: "var(--border)" }}>
                  <table className="w-full border-collapse text-[12px]">
                    <thead>
                      <tr style={{ backgroundColor: "var(--bg-canvas)", color: "var(--ink-secondary)" }}>
                        <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>任务类型</th>
                        <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>状态</th>
                        <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>时间</th>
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
                        <tr key={job.id} className="border-b last:border-b-0" style={{ borderColor: "var(--border)" }}>
                          <td className="px-3 py-2 font-mono">{job.job_kind}</td>
                          <td className="px-3 py-2">
                            <span
                              style={{
                                color:
                                  job.status === "succeeded"
                                    ? "var(--success)"
                                    : job.status === "failed"
                                      ? "var(--danger)"
                                      : "var(--accent)",
                              }}
                            >
                              {job.status}
                            </span>
                          </td>
                          <td className="px-3 py-2 tabular-nums" style={{ color: "var(--ink-muted)" }}>
                            {job.started_at.slice(5, 16).replace("T", " ")}
                          </td>
                          <td className="selectable px-3 py-2">
                            <div>{job.stats_summary}</div>
                            {job.error_summary && (
                              <div role="alert" style={{ color: "var(--danger)" }}>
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
        </div>
      </div>

      {/* In-app Storage Directory Move Confirmation Modal (matching ApprovalModal.tsx style, Escape closes) */}
      {pendingDirSwitch && (
        <Modal
          labelledBy="storage-switch-modal-title"
          dismissOnBackdrop
          onDismiss={() => { if (!switchingDir) setPendingDirSwitch(null); }}
        >
          <div
            className="w-full max-w-[520px] rounded-[8px] border p-4 shadow-lg"
            style={{
              backgroundColor: "var(--bg-surface)",
              borderColor: "var(--border-strong)",
            }}
          >
            <div className="mb-2 flex items-center gap-2">
              <FolderSync size={16} style={{ color: "var(--accent)" }} />
              <h2 id="storage-switch-modal-title" className="text-[14px] font-semibold">
                切换数据主目录
              </h2>
            </div>

            <p className="mb-3 text-[12.5px]" style={{ color: "var(--ink-secondary)" }}>
              {pendingDirSwitch.targetPath === null
                ? "即将将数据主目录恢复为默认路径，所有子目录将自动跟随。请选择是否将原目录已有内容一并迁移到新目录。"
                : "即将切换数据主目录，所有子目录（配置、数据库、Wiki、缓存、社媒图片、上传、导出、会话）将自动跟随。请选择是否将原目录已有内容一并迁移到新目录。"}
            </p>

            <div
              className="mb-3 space-y-2 rounded-[6px] border p-3 text-[12px]"
              style={{
                backgroundColor: "var(--bg-canvas)",
                borderColor: "var(--border)",
              }}
            >
              <div>
                <div className="mb-0.5 text-[11px] font-medium" style={{ color: "var(--ink-muted)" }}>
                  原路径
                </div>
                <div className="selectable break-all font-mono" style={{ color: "var(--ink-secondary)" }}>
                  {pendingDirSwitch.currentPath}
                </div>
              </div>
              <div className="flex items-center gap-1 text-[11px]" style={{ color: "var(--ink-muted)" }}>
                <ArrowRight size={12} />
                <span>目标路径{pendingDirSwitch.targetPath === null ? "（默认）" : ""}</span>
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
                  <span>
                    切换数据主目录涉及应用进程级运行环境，建议切换后立即重启应用以确保所有后台服务与子进程指向新路径。
                  </span>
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
                  <span>切换后立即重启应用以刷新进程级运行环境</span>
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
                取消
              </button>
              <button
                type="button"
                disabled={switchingDir}
                onClick={() => void handleConfirmStorageSwitch(false)}
                className="btn-base btn-secondary"
              >
                {switchingDir ? "切换中…" : "仅切换目录（不移动内容）"}
              </button>
              <button
                type="button"
                disabled={switchingDir}
                onClick={() => void handleConfirmStorageSwitch(true)}
                className="btn-base btn-primary"
              >
                {switchingDir ? "迁移并切换中…" : "移动原目录内容并切换"}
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
            style={{
              backgroundColor: "var(--bg-surface)",
              borderColor: "var(--border-strong)",
            }}
          >
            <div className="mb-2 flex items-center gap-2">
              <AlertTriangle size={16} style={{ color: "var(--warning)" }} />
              <h2 id="reset-confirm-modal-title" className="text-[14px] font-semibold">
                {pendingResetAction === "bookmarks"
                  ? "清空已抓取社媒收藏并重新抓取"
                  : pendingResetAction === "fetched_feed"
                    ? "清空已抓取的 RSS 内容"
                    : pendingResetAction === "fetched_active_search"
                      ? "清空已抓取的主动搜索内容"
                      : pendingResetAction === "clear_profile_wiki"
                        ? "清除生成的关注方向、认知画像与个人知识库"
                        : "清空已抓取内容并重新冷启动"}
              </h2>
            </div>

            <p className="mb-4 text-[12.5px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
              {pendingResetAction === "bookmarks"
                ? "确认清空本地已抓取的所有社媒收藏内容与去重记录，并立即重新全量抓取？此操作不会影响本地个人文档和已配置参数。"
                : pendingResetAction === "fetched_feed"
                  ? "将清空本地所有已抓取的 RSS 文章与按日期归档目录，同时删除这些 RSS 条目的阅读反馈，并重置 RSS 抓取缓存与 24 小时断连冷却；6 平台主动搜索内容、外部收藏、个人文档与个人知识库均不受影响。确认继续？"
                  : pendingResetAction === "fetched_active_search"
                    ? "将清空本地所有已抓取的 6 平台主动搜索条目及其阅读反馈记录；已抓取的 RSS 内容、外部收藏、个人文档与个人知识库均不受影响。确认继续？"
                    : pendingResetAction === "clear_profile_wiki"
                      ? "确认清除自动生成的关注方向与候选兴趣、个人认知画像、监控目录冷启动提取缓存，以及个人知识库（LLM Wiki）中的全部生成内容与提交历史？「自定义关键词」、本地磁盘原文件、手动上传的个人文档以及已抓取的社媒收藏和 RSS 均会完整保留。"
                      : "确认清空已抓取的所有社媒收藏、本地文档摄取缓存与历史冷启动断点，并从头重新执行分阶段认知冷启动？此操作不会删除磁盘上的原始个人文档。"}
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
                取消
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
                className="btn-base btn-primary"
              >
                {pendingResetAction === "bookmarks"
                  ? "清空并重新抓取"
                  : pendingResetAction === "fetched_feed"
                    ? clearingFetched
                      ? "清除中…"
                      : "确认清除"
                    : pendingResetAction === "fetched_active_search"
                      ? clearingActiveSearch
                        ? "清除中…"
                        : "确认清除"
                      : pendingResetAction === "clear_profile_wiki"
                        ? clearingProfileWiki
                          ? "清除中…"
                          : "确认清除"
                        : "清空并重新冷启动"}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
