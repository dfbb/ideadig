import { useEffect, useState } from "react";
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
  Sparkles,
  Trash2,
  Upload,
  XCircle,
} from "lucide-react";
import type { ThemePreference } from "../lib/desktopShell";
import {
  checkChromeBridge,
  getSettings,
  getStorageDirectories,
  importOpml,
  listJobRuns,
  pickDirectory,
  restartApp,
  runColdStart,
  saveSettings,
  syncSocialBookmarks,
  testApiConnectivity,
  triggerPlatformLogin,
  updateStorageDirectory,
} from "../lib/ipc";
import type {
  ApiConnectivityResult,
  AppStatus,
  ChromeBridgeDiagnostics,
  InterestGenerationEvent,
  JobRunRecord,
  SettingsConfig,
  StorageDirectoriesStatus,
  StorageDirectoryEntry,
  StorageDirectoryKind,
  SyncLogEntry,
  SyncProgressEvent,
} from "../lib/types";

type SettingsSection = "sources" | "progress" | "chrome" | "corpus" | "models" | "schedule";

interface PendingStorageSwitch {
  entry: StorageDirectoryEntry;
  targetPath: string | null;
  restartIfNeeded: boolean;
}

interface SettingsViewProps {
  onThemeChange: (theme: ThemePreference) => void;
  onBridgeStatusChange?: (connected: boolean) => void;
  onSettingsSaved?: () => void;
  onStorageDirectorySwitched?: (
    status: AppStatus,
    settings: SettingsConfig,
    message?: string
  ) => void;
  onNotify: (msg: string) => void;
  status?: AppStatus | null;
  syncing?: boolean;
  liveProgress?: SyncProgressEvent | null;
  liveInterestProgress?: InterestGenerationEvent | null;
  syncLogs?: SyncLogEntry[];
  onClearSyncLogs?: () => void;
  onTriggerSync?: () => void;
  initialSection?: SettingsSection | null;
  onConsumeInitialSection?: () => void;
}

const DEFAULT_OPENROUTER_JEV_BASE_URL = "https://openrouter.ai/api/v1";
const DEFAULT_TYPESAFE_JEV_BASE_URL = "https://api.typesafe.ai";

const SECTIONS: Array<{ id: SettingsSection; label: string }> = [
  { id: "sources", label: "RSS / OPML 与平台采集" },
  { id: "progress", label: "采集进度" },
  { id: "chrome", label: "Chrome 19825 诊断" },
  { id: "corpus", label: "目录设置" },
  { id: "models", label: "LLM 与 JEV / BM25" },
  { id: "schedule", label: "托盘调度与任务日志" },
];

const PIPELINE_STAGES: Array<{ id: string; label: string }> = [
  { id: "rss", label: "RSS 拉取" },
  { id: "active_search", label: "主动搜索" },
  { id: "bookmarks", label: "平台收藏" },
  { id: "dedupe", label: "去重聚类" },
  { id: "jev", label: "智能筛选" },
  { id: "hydrate", label: "全文抓取" },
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
  dedupe: "去重聚类",
  jev: "智能筛选",
  hydrate: "全文抓取",
  summarize: "LLM 摘要",
  rank: "排序入库",
  同步完成: "同步完成",
  corpus_scan: "扫描文档",
  bookmark_cluster: "收藏聚类",
  doc_map: "P01 提取",
  profile_reduce: "P02 归约",
  wiki_seed: "Wiki 演化",
  finalize: "关注点完成",
  interest_queue: "更新队列",
  interest_gen: "关注点生成",
  cold_start: "冷启动",
  daily_sync: "每日同步",
};

export function SettingsView({
  onThemeChange,
  onBridgeStatusChange,
  onSettingsSaved,
  onStorageDirectorySwitched,
  onNotify,
  status = null,
  syncing = false,
  liveProgress = null,
  liveInterestProgress = null,
  syncLogs = [],
  onClearSyncLogs,
  onTriggerSync,
  initialSection = null,
  onConsumeInitialSection,
}: SettingsViewProps) {
  const [section, setSection] = useState<SettingsSection>(initialSection ?? "sources");
  const [logFilter, setLogFilter] = useState<"all" | "interest_gen" | "daily_sync">("all");
  const [settings, setSettings] = useState<SettingsConfig | null>(null);
  const [loadingSettings, setLoadingSettings] = useState(true);
  const [chromeDiag, setChromeDiag] = useState<ChromeBridgeDiagnostics | null>(null);
  const [connectivity, setConnectivity] = useState<ApiConnectivityResult | null>(null);
  const [jobRuns, setJobRuns] = useState<JobRunRecord[]>([]);
  const [loadingJobs, setLoadingJobs] = useState(false);
  const [jobsLoaded, setJobsLoaded] = useState(false);

  const [storageDirs, setStorageDirs] = useState<StorageDirectoriesStatus | null>(null);
  const [loadingStorageDirs, setLoadingStorageDirs] = useState(false);
  const [storageDirsLoaded, setStorageDirsLoaded] = useState(false);
  const [pickingStorageKind, setPickingStorageKind] = useState<StorageDirectoryKind | null>(null);
  const [editingStorageKind, setEditingStorageKind] = useState<StorageDirectoryKind | null>(null);
  const [editingStoragePath, setEditingStoragePath] = useState("");
  const [pendingDirSwitch, setPendingDirSwitch] = useState<PendingStorageSwitch | null>(null);
  const [switchingDir, setSwitchingDir] = useState(false);
  const [pendingRestartNotice, setPendingRestartNotice] = useState<string | null>(null);
  const [restartingApp, setRestartingApp] = useState(false);

  const [newCorpusDir, setNewCorpusDir] = useState("");
  const [newSkillDir, setNewSkillDir] = useState("");
  const [pickingCorpusDir, setPickingCorpusDir] = useState(false);
  const [pickingSkillDir, setPickingSkillDir] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testingApi, setTestingApi] = useState(false);
  const [checkingChrome, setCheckingChrome] = useState(false);
  const [chromeLoaded, setChromeLoaded] = useState(false);
  const [coldStarting, setColdStarting] = useState(false);
  const [syncingBookmarks, setSyncingBookmarks] = useState(false);

  // Load core settings asynchronously without blocking the page shell or waiting on Chrome bridge.
  useEffect(() => {
    let cancelled = false;
    setLoadingSettings(true);
    getSettings()
      .then((cfg) => {
        if (!cancelled) setSettings(cfg);
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载设置失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingSettings(false);
      });
    return () => {
      cancelled = true;
    };
  }, [onNotify]);

  // Lazily check Chrome 19825 bridge only when opening the Chrome diagnostics section.
  useEffect(() => {
    if (section !== "chrome" || chromeLoaded) return;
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

  useEffect(() => {
    if (!initialSection) return;
    setSection(initialSection);
    onConsumeInitialSection?.();
  }, [initialSection, onConsumeInitialSection]);

  // Lazily load job run logs when opening the schedule or progress section.
  useEffect(() => {
    if ((section !== "schedule" && section !== "progress") || jobsLoaded) return;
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

  // Escape closes the directory switch confirmation modal.
  useEffect(() => {
    if (!pendingDirSwitch) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !switchingDir) {
        e.preventDefault();
        setPendingDirSwitch(null);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [pendingDirSwitch, switchingDir]);

  const handleSave = async () => {
    if (!settings) return;
    setSaving(true);
    try {
      const clamped: SettingsConfig = {
        ...settings,
        max_bookmarks_per_platform: Math.max(1, Math.min(500, settings.max_bookmarks_per_platform)),
      };
      const saved = await saveSettings(clamped);
      setSettings(saved);
      onThemeChange(saved.theme);
      onSettingsSaved?.();
      onNotify("已保存配置（密钥已加密保存至本地文件）");
    } catch (err) {
      onNotify(`保存设置失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleOpmlFile = async (file: File) => {
    try {
      const xml = await file.text();
      const res = await importOpml({ opml_xml: xml });
      const fresh = await getSettings();
      setSettings(fresh);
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
    setTestingApi(true);
    try {
      const res = await testApiConnectivity({
        llm_base_url: settings.llm_base_url,
        llm_model: settings.llm_model,
        llm_api_key_input: settings.llm_api_key_input,
        jev_mode: settings.jev_mode,
        jev_base_url: settings.jev_base_url,
        jev_model: settings.jev_model,
        jev_api_key_input: settings.jev_api_key_input,
      });
      setConnectivity(res);
    } catch (err) {
      onNotify(`连通性测试失败：${String(err)}`);
    } finally {
      setTestingApi(false);
    }
  };

  const handleColdStart = async () => {
    if (!settings || coldStarting) return;
    setColdStarting(true);
    try {
      const res = await runColdStart({
        corpus_dirs: settings.corpus_dirs,
        include_bookmarks: true,
        bookmark_platforms: settings.bookmark_platforms.filter((p) => p.enabled).map((p) => p.platform),
        max_bookmarks_per_platform: Math.min(500, settings.max_bookmarks_per_platform),
      });
      onNotify(
        `冷启动完成：摄取 ${res.ingested_docs} 篇本地文档、${res.bookmark_items} 条收藏，生成 ${res.wiki_pages_created} 篇初始 Wiki`
      );
      const runs = await listJobRuns(25);
      setJobRuns(runs);
    } catch (err) {
      onNotify(`冷启动失败：${String(err)}`);
    } finally {
      setColdStarting(false);
    }
  };

  const handleSyncBookmarks = async () => {
    if (syncingBookmarks) return;
    setSyncingBookmarks(true);
    try {
      const res = await syncSocialBookmarks();
      onNotify(res.message);
    } catch (err) {
      onNotify(`抓取社媒收藏失败：${String(err)}`);
    } finally {
      setSyncingBookmarks(false);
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

  const openStorageSwitchModal = (entry: StorageDirectoryEntry, rawTargetPath: string | null) => {
    if (rawTargetPath !== null) {
      const normalizedTarget = normalizeDir(rawTargetPath);
      if (!normalizedTarget) return;
      if (normalizedTarget === normalizeDir(entry.current_path)) {
        onNotify(`「${entry.label}」所选路径与当前目录相同，无需切换`);
        return;
      }
      setEditingStorageKind(null);
      setPendingDirSwitch({
        entry,
        targetPath: normalizedTarget,
        restartIfNeeded: entry.requires_restart,
      });
      return;
    }

    if (normalizeDir(entry.current_path) === normalizeDir(entry.default_path)) {
      onNotify(`「${entry.label}」当前已是默认目录`);
      return;
    }
    setEditingStorageKind(null);
    setPendingDirSwitch({
      entry,
      targetPath: null,
      restartIfNeeded: entry.requires_restart,
    });
  };

  const handlePickStorageDir = async (entry: StorageDirectoryEntry) => {
    if (pickingStorageKind) return;
    setPickingStorageKind(entry.kind);
    try {
      const picked = await pickDirectory({
        title: `选择${entry.label}`,
        default_path: entry.current_path,
      });
      if (picked) {
        openStorageSwitchModal(entry, picked);
      }
    } catch (err) {
      onNotify(`打开本地目录选择器失败：${String(err)}`);
    } finally {
      setPickingStorageKind(null);
    }
  };

  const handleConfirmStorageSwitch = async (moveExistingContents: boolean) => {
    if (!pendingDirSwitch || switchingDir) return;
    const { entry, targetPath, restartIfNeeded } = pendingDirSwitch;
    setSwitchingDir(true);
    try {
      const res = await updateStorageDirectory({
        kind: entry.kind,
        new_path: targetPath,
        move_existing_contents: moveExistingContents,
        restart_if_needed: entry.requires_restart ? restartIfNeeded : false,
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
      onNotify(`切换「${entry.label}」失败：${String(err)}`);
    } finally {
      setSwitchingDir(false);
    }
  };

  const handleRestartApp = async () => {
    if (restartingApp) return;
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
    setSettings(next);
    try {
      const clamped: SettingsConfig = {
        ...next,
        max_bookmarks_per_platform: Math.max(1, Math.min(500, next.max_bookmarks_per_platform)),
      };
      const saved = await saveSettings(clamped);
      setSettings(saved);
      onNotify(successMessage);
    } catch {
      onNotify(fallbackMessage);
    }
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
      "已添加本地文档目录到列表，请点击左下角「保存全部设置」保存"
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
      "已从列表移除目录，请点击左下角「保存全部设置」保存"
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
      "已添加 Skills 目录到列表，请点击左下角「保存全部设置」保存"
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
      "已从列表移除 Skills 目录，请点击左下角「保存全部设置」保存"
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
          disabled={saving || !settings}
          onClick={() => void handleSave()}
          className="btn-base btn-primary w-full"
        >
          <Save size={13} />
          <span>{saving ? "保存中…" : "保存全部设置"}</span>
        </button>
      </div>

      {/* Right panel */}
      <div
        className="scroll-region flex-1 px-6 py-5"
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
                            setSettings({ ...settings, rss_feeds: next });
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
                          setSettings({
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
                            setSettings({ ...settings, active_search_platforms: next });
                          }}
                        />
                      </label>
                    ))}
                  </div>
                </div>

                <div>
                  <div className="mb-2 flex items-center justify-between gap-2">
                    <h3 className="text-[13px] font-semibold">4 平台外部收藏同步与硬上限</h3>
                    <button
                      type="button"
                      disabled={syncingBookmarks}
                      onClick={() => void handleSyncBookmarks()}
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
                      return (
                      <label
                        key={p.platform}
                        className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12.5px]"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                      >
                        <span className="flex items-center gap-2">
                          <span className="uppercase font-medium">{p.platform}</span>
                          {scopeHint && (
                            <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                              {scopeHint}
                            </span>
                          )}
                        </span>
                        <input
                          type="checkbox"
                          checked={p.enabled}
                          onChange={(e) => {
                            const next = [...settings.bookmark_platforms];
                            next[idx] = { ...p, enabled: e.target.checked };
                            setSettings({ ...settings, bookmark_platforms: next });
                          }}
                        />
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
                          setSettings({ ...settings, max_bookmarks_per_platform: v });
                        }}
                        className="input-desktop w-[84px] text-right tabular-nums"
                      />
                    </label>
                  </div>
                </div>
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
                      disabled={syncingBookmarks}
                      onClick={() => void handleSyncBookmarks()}
                      className="btn-base btn-secondary btn-sm"
                    >
                      <Bookmark size={12} />
                      <span>{syncingBookmarks ? "抓取收藏中…" : "抓取社媒收藏"}</span>
                    </button>
                    <button
                      type="button"
                      disabled={coldStarting || Boolean(status?.interest_gen_running) || !settings}
                      onClick={() => void handleColdStart()}
                      className="btn-base btn-primary btn-sm"
                    >
                      <Play
                        size={12}
                        className={coldStarting || status?.interest_gen_running ? "animate-pulse" : ""}
                      />
                      <span>
                        {coldStarting || status?.interest_gen_running
                          ? "冷启动/生成中…"
                          : "执行分阶段认知冷启动"}
                      </span>
                    </button>
                  </div>
                </div>

                {(() => {
                  const interestRunning = Boolean(status?.interest_gen_running);
                  const interestQueued = status?.interest_gen_queued ?? 0;
                  const interestFailed = liveInterestProgress?.kind === "failed";
                  const interestCompleted =
                    !interestRunning &&
                    (liveInterestProgress?.kind === "completed" || Boolean(status?.interests_ready));
                  const stageIdx = INTEREST_PIPELINE_STAGES.findIndex(
                    (s) => s.id === liveInterestProgress?.stage
                  );
                  const stageTotal = INTEREST_PIPELINE_STAGES.length;
                  const pct = (() => {
                    if (interestFailed) return 0;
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

              {/* Daily sync collection progress card */}
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">每日采集与推荐进度</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      展示 RSS、6 平台主动搜索、收藏同步、本地 CPU / JEV 筛选、全文抓取与摘要排序的实时进度。
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    {onTriggerSync && (
                      <button
                        type="button"
                        disabled={syncing}
                        onClick={onTriggerSync}
                        className="btn-base btn-primary btn-sm"
                      >
                        <RefreshCw size={12} className={syncing ? "animate-spin" : ""} />
                        <span>{syncing ? "采集中…" : "立即同步"}</span>
                      </button>
                    )}
                    {onClearSyncLogs && (
                      <button
                        type="button"
                        disabled={syncLogs.length === 0}
                        onClick={onClearSyncLogs}
                        className="btn-base btn-secondary btn-sm"
                      >
                        清空日志
                      </button>
                    )}
                  </div>
                </div>

                {/* Live progress bar */}
                {(() => {
                  const pct =
                    liveProgress && liveProgress.total > 0
                      ? Math.min(100, Math.round((liveProgress.completed / liveProgress.total) * 100))
                      : syncing
                        ? 0
                        : liveProgress
                          ? 100
                          : 0;
                  const stageName =
                    PIPELINE_STAGES.find((s) => s.id === liveProgress?.stage)?.label ??
                    liveProgress?.stage ??
                    (syncing ? "正在启动同步" : "等待开始");
                  const seenStages = new Set(syncLogs.map((l) => l.stage));
                  const activeStage = syncing ? liveProgress?.stage : null;

                  return (
                    <div className="space-y-3">
                      <div className="flex items-center justify-between text-[12px]">
                        <div className="flex items-center gap-2 min-w-0">
                          <span
                            className="inline-block h-2 w-2 shrink-0 rounded-full"
                            style={{
                              backgroundColor: syncing
                                ? "var(--accent)"
                                : liveProgress
                                  ? "var(--success)"
                                  : "var(--ink-muted)",
                            }}
                          />
                          <span className="font-medium">{stageName}</span>
                          {liveProgress?.detail && (
                            <span className="truncate" style={{ color: "var(--ink-secondary)" }}>
                              — {liveProgress.detail}
                            </span>
                          )}
                        </div>
                        <span className="shrink-0 tabular-nums font-mono text-[11.5px]" style={{ color: "var(--ink-secondary)" }}>
                          {liveProgress && liveProgress.total > 0
                            ? `${liveProgress.completed}/${liveProgress.total} (${pct}%)`
                            : syncing
                              ? "准备中…"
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
                            backgroundColor: liveProgress?.jev_degraded
                              ? "var(--warning)"
                              : "var(--accent)",
                          }}
                        />
                      </div>

                      {/* Stage pipeline chips */}
                      <div className="flex flex-wrap gap-1.5 pt-1">
                        {PIPELINE_STAGES.map((st) => {
                          const isCurrent = activeStage === st.id;
                          const isSeen = seenStages.has(st.id);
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

              {/* Live streaming log panel */}
              {(() => {
                const isInterestEntry = (entry: SyncLogEntry) =>
                  entry.category === "interest_gen" ||
                  entry.job_id === "interest_gen" ||
                  entry.stage === "cold_start" ||
                  INTEREST_PIPELINE_STAGES.some((s) => s.id === entry.stage);
                const interestLogCount = syncLogs.filter(isInterestEntry).length;
                const dailyLogCount = syncLogs.length - interestLogCount;
                const filteredLogs = syncLogs.filter((entry) => {
                  if (logFilter === "interest_gen") return isInterestEntry(entry);
                  if (logFilter === "daily_sync") return !isInterestEntry(entry);
                  return true;
                });

                return (
                  <section className="space-y-2">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-[13px] font-semibold">
                        实时运行日志（{filteredLogs.length} 条）
                      </h3>
                      <div className="flex items-center gap-1 text-[11.5px]">
                        {(
                          [
                            { id: "all", label: `全部 (${syncLogs.length})` },
                            { id: "interest_gen", label: `关注点生成 (${interestLogCount})` },
                            { id: "daily_sync", label: `每日采集 (${dailyLogCount})` },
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
                      </div>
                    </div>
                    <div
                      className="selectable max-h-[340px] overflow-auto rounded-[6px] border p-3 font-mono text-[11.5px] leading-relaxed"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      {filteredLogs.length === 0 ? (
                        <div style={{ color: "var(--ink-muted)" }}>
                          暂无匹配的实时日志。触发关注点生成、抓取社媒收藏或点击「立即同步」后，将在此实时输出各阶段进度与报错详情。
                        </div>
                      ) : (
                        <div className="space-y-1">
                          {[...filteredLogs].reverse().map((entry) => {
                            const stageLabel = LOG_STAGE_LABELS[entry.stage] ?? entry.stage;
                            const isInterest = isInterestEntry(entry);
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

              {/* Recent persisted job history */}
              <section className="space-y-2">
                <div className="flex items-center justify-between">
                  <h3 className="text-[13px] font-semibold">历史采集记录</h3>
                  <button
                    type="button"
                    disabled={loadingJobs}
                    onClick={() => void handleRefreshJobs()}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <RefreshCw size={12} className={loadingJobs ? "animate-spin" : ""} />
                    <span>{loadingJobs ? "加载中…" : "刷新记录"}</span>
                  </button>
                </div>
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
                            {loadingJobs ? "正在加载历史记录…" : "暂无历史采集记录"}
                          </td>
                        </tr>
                      )}
                      {jobRuns.slice(0, 10).map((job) => (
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
              </section>
            </div>
          )}

          {/* 2. Chrome 19825 Bridge Diagnostics */}
          {section === "chrome" && (
            <section className="space-y-4">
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
                    onClick={() => void handleSyncBookmarks()}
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

              {/* Top-level storage directories */}
              <section className="space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="flex items-center gap-1.5 text-[14px] font-semibold">
                      <HardDrive size={14} style={{ color: "var(--accent)" }} />
                      <span>顶级数据存储目录（数据主目录 / 数据库 / Wiki / 缓存 / 社媒图片 / 上传 / 导出 / 会话）</span>
                    </h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      可单独自定义各核心数据目录；切换时会询问是否将原目录内容迁移至新目录，并立即刷新应用状态。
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

                {storageDirs?.bootstrap_config_path && (
                  <div
                    className="flex flex-wrap items-center gap-1.5 rounded-[5px] border px-3 py-1.5 text-[11.5px]"
                    style={{
                      borderColor: "var(--border)",
                      backgroundColor: "var(--bg-canvas)",
                      color: "var(--ink-muted)",
                    }}
                  >
                    <span>引导配置文件：</span>
                    <code className="selectable font-mono" style={{ color: "var(--ink-secondary)" }}>
                      {storageDirs.bootstrap_config_path}
                    </code>
                  </div>
                )}

                {loadingStorageDirs && !storageDirs ? (
                  <div
                    className="rounded-[6px] border px-3.5 py-3 text-[12.5px]"
                    style={{
                      borderColor: "var(--border)",
                      backgroundColor: "var(--bg-canvas)",
                      color: "var(--ink-muted)",
                    }}
                  >
                    正在读取顶级存储目录状态…
                  </div>
                ) : (
                  <div
                    className="divide-y rounded-[6px] border"
                    style={{
                      borderColor: "var(--border)",
                      backgroundColor: "var(--bg-canvas)",
                    }}
                  >
                    {(storageDirs?.entries ?? []).map((entry) => {
                      const isEditing = editingStorageKind === entry.kind;
                      const isPicking = pickingStorageKind === entry.kind;
                      return (
                        <div
                          key={entry.kind}
                          className="space-y-2 px-3.5 py-2.5"
                          style={{ borderColor: "var(--border)" }}
                        >
                          <div className="flex flex-wrap items-start justify-between gap-2">
                            <div className="min-w-0 flex-1 space-y-0.5">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <span className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                                  {entry.label}
                                </span>
                                <span
                                  className="rounded-[4px] border px-1.5 py-0 text-[10.5px] font-medium"
                                  style={
                                    entry.is_custom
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
                                  {entry.is_custom ? "自定义" : "默认"}
                                </span>
                                {entry.requires_restart && (
                                  <span
                                    className="rounded-[4px] border px-1.5 py-0 text-[10.5px] font-medium"
                                    style={{
                                      borderColor: "var(--warning)",
                                      backgroundColor: "var(--warning-soft)",
                                      color: "var(--warning)",
                                    }}
                                  >
                                    需重启生效
                                  </span>
                                )}
                              </div>
                              <p className="text-[11.5px]" style={{ color: "var(--ink-secondary)" }}>
                                {entry.description}
                              </p>
                              <div
                                className="selectable truncate pt-0.5 font-mono text-[12px]"
                                style={{ color: "var(--ink)" }}
                                title={entry.current_path}
                              >
                                {entry.current_path}
                              </div>
                              {entry.is_custom && (
                                <div
                                  className="selectable truncate font-mono text-[11px]"
                                  style={{ color: "var(--ink-muted)" }}
                                  title={entry.default_path}
                                >
                                  默认路径：{entry.default_path}
                                </div>
                              )}
                            </div>

                            <div className="flex shrink-0 items-center gap-1.5">
                              <button
                                type="button"
                                disabled={isPicking || switchingDir}
                                onClick={() => void handlePickStorageDir(entry)}
                                className="btn-base btn-secondary btn-sm"
                              >
                                <FolderOpen size={12} />
                                <span>{isPicking ? "选择中…" : "更改目录…"}</span>
                              </button>
                              <button
                                type="button"
                                disabled={switchingDir}
                                onClick={() => {
                                  if (isEditing) {
                                    setEditingStorageKind(null);
                                  } else {
                                    setEditingStorageKind(entry.kind);
                                    setEditingStoragePath(entry.current_path);
                                  }
                                }}
                                className="btn-base btn-ghost btn-sm"
                                title="手动输入目录路径"
                              >
                                <Pencil size={12} />
                                <span>输入路径</span>
                              </button>
                              {entry.is_custom && (
                                <button
                                  type="button"
                                  disabled={switchingDir}
                                  onClick={() => openStorageSwitchModal(entry, null)}
                                  className="btn-base btn-ghost btn-sm"
                                  style={{ color: "var(--accent)" }}
                                >
                                  <RotateCcw size={12} />
                                  <span>恢复默认</span>
                                </button>
                              )}
                            </div>
                          </div>

                          {isEditing && (
                            <div className="flex items-center gap-2 pt-1">
                              <input
                                type="text"
                                value={editingStoragePath}
                                onChange={(e) => setEditingStoragePath(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter" && editingStoragePath.trim()) {
                                    e.preventDefault();
                                    openStorageSwitchModal(entry, editingStoragePath);
                                  } else if (e.key === "Escape") {
                                    e.preventDefault();
                                    setEditingStorageKind(null);
                                  }
                                }}
                                placeholder="输入目标目录绝对路径…"
                                spellCheck={false}
                                autoComplete="off"
                                className="input-desktop flex-1 font-mono text-[12px]"
                              />
                              <button
                                type="button"
                                disabled={!editingStoragePath.trim() || switchingDir}
                                onClick={() => openStorageSwitchModal(entry, editingStoragePath)}
                                className="btn-base btn-primary btn-sm shrink-0"
                              >
                                下一步
                              </button>
                              <button
                                type="button"
                                onClick={() => setEditingStorageKind(null)}
                                className="btn-base btn-ghost btn-sm shrink-0"
                              >
                                取消
                              </button>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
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
                    disabled={pickingCorpusDir}
                    onClick={() => void handlePickCorpusDir()}
                    className="btn-base btn-secondary shrink-0"
                  >
                    <FolderOpen size={13} />
                    <span>{pickingCorpusDir ? "选择中…" : "选择本地目录"}</span>
                  </button>
                  <input
                    type="text"
                    value={newCorpusDir}
                    onChange={(e) => setNewCorpusDir(e.target.value)}
                    onKeyDown={(e) => {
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
                    disabled={!newCorpusDir.trim()}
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
                    disabled={pickingSkillDir}
                    onClick={() => void handlePickSkillDir()}
                    className="btn-base btn-secondary shrink-0"
                  >
                    <FolderOpen size={13} />
                    <span>{pickingSkillDir ? "选择中…" : "选择本地目录"}</span>
                  </button>
                  <input
                    type="text"
                    value={newSkillDir}
                    onChange={(e) => setNewSkillDir(e.target.value)}
                    onKeyDown={(e) => {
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
                    disabled={!newSkillDir.trim()}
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
          {section === "models" && settings && (
            <div className="space-y-5">
              <div className="flex items-center justify-between">
                <div>
                  <h2 className="text-[14px] font-semibold">LLM 与 JEV / BM25 接口配置</h2>
                  <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                    API Key 使用 AES-256-GCM 加密保存在本地 config/secrets.enc（仅当前用户可读），绝不写入 settings.toml、wiki/ 或 pi-agent/models.json。
                  </p>
                </div>
                <button
                  type="button"
                  disabled={testingApi}
                  onClick={() => void handleTestConnectivity()}
                  className="btn-base btn-secondary"
                >
                  <Activity size={12} />
                  <span>{testingApi ? "测试中…" : "测试连通性"}</span>
                </button>
              </div>

              {connectivity && (
                <div
                  className="selectable grid grid-cols-1 gap-2 rounded-[6px] border p-3 text-[12px] sm:grid-cols-2"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.llm_ok ? "var(--success)" : "var(--danger)" }}>
                      LLM {connectivity.llm_ok ? "正常" : "失败"}
                    </span>
                    {connectivity.llm_latency_ms !== null && (
                      <span className="ml-1.5 tabular-nums">({connectivity.llm_latency_ms}ms)</span>
                    )}
                    <div style={{ color: "var(--ink-secondary)" }}>{connectivity.llm_message}</div>
                  </div>
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.jev_ok ? "var(--success)" : "var(--warning)" }}>
                      {settings.jev_mode === "local_cpu"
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

              {/* Primary LLM */}
              <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <label className="block text-[12px]">
                    Base URL
                    <input
                      type="text"
                      value={settings.llm_base_url}
                      onChange={(e) => setSettings({ ...settings, llm_base_url: e.target.value })}
                      spellCheck={false}
                      className="input-desktop mt-1 w-full font-mono text-[12px]"
                    />
                  </label>
                  <label className="block text-[12px]">
                    模型 ID
                    <input
                      type="text"
                      value={settings.llm_model}
                      onChange={(e) => setSettings({ ...settings, llm_model: e.target.value })}
                      spellCheck={false}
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
                    onChange={(e) => setSettings({ ...settings, llm_api_key_input: e.target.value })}
                    autoComplete="off"
                    placeholder="输入 LLM 独立密钥以更新本地加密配置…"
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
              </section>

              {/* Relevance & Ranking Engine (Local CPU default / optional cloud JEV) */}
              <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h3 className="text-[13px] font-semibold">相关性筛选与推荐模式（BM25 / JEV）</h3>
                  <div className="segmented" role="radiogroup">
                    <button
                      type="button"
                      aria-pressed={settings.jev_mode === "local_cpu"}
                      onClick={() => {
                        if (settings.jev_mode === "local_cpu") return;
                        setSettings({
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
                        setSettings({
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
                    <button
                      type="button"
                      aria-pressed={settings.jev_mode === "typesafe_direct"}
                      onClick={() => {
                        if (settings.jev_mode === "typesafe_direct") return;
                        const trimmedUrl = settings.jev_base_url.trim().replace(/\/+$/, "");
                        const nextBaseUrl =
                          settings.jev_mode === "openrouter_decisions" ||
                          !trimmedUrl ||
                          trimmedUrl === DEFAULT_OPENROUTER_JEV_BASE_URL
                            ? DEFAULT_TYPESAFE_JEV_BASE_URL
                            : settings.jev_base_url;
                        const trimmedModel = settings.jev_model.trim();
                        const nextModel =
                          !trimmedModel ||
                          trimmedModel === "blink-multilingual-64M-int8" ||
                          trimmedModel === "cloudflare/clef-flash"
                            ? "typesafe/jev-1.16"
                            : settings.jev_model;
                        setSettings({
                          ...settings,
                          jev_mode: "typesafe_direct",
                          jev_base_url: nextBaseUrl,
                          jev_model: nextModel,
                          jev_api_key_input: "",
                        });
                      }}
                      className="segmented-item"
                    >
                      JEV · TypeSafe 直连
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
                          onChange={(e) => setSettings({ ...settings, jev_base_url: e.target.value })}
                          spellCheck={false}
                          className="input-desktop mt-1 w-full font-mono text-[12px]"
                        />
                      </label>
                      <label className="block text-[12px]">
                        JEV 模型
                        <input
                          type="text"
                          value={settings.jev_model}
                          onChange={(e) => setSettings({ ...settings, jev_model: e.target.value })}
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
                        onChange={(e) => setSettings({ ...settings, jev_api_key_input: e.target.value })}
                        autoComplete="off"
                        placeholder="输入 JEV 独立密钥以更新本地加密配置…"
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                  </>
                )}
              </section>
            </div>
          )}

          {/* 5. Tray Schedule & Job Logs */}
          {section === "schedule" && (
            <div className="space-y-5">
              {!settings ? (
                <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
                  {loadingSettings ? "正在读取托盘与调度配置…" : "暂未读取到配置"}
                </div>
              ) : (
                <section className="space-y-3 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                  <h2 className="text-[14px] font-semibold">托盘定时同步与外观</h2>
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      Cron 表达式（默认每日 07:00）
                      <input
                        type="text"
                        value={settings.schedule_cron}
                        onChange={(e) => setSettings({ ...settings, schedule_cron: e.target.value })}
                        spellCheck={false}
                        className="input-desktop mt-1 w-full font-mono text-[12px]"
                      />
                    </label>
                    <label className="block text-[12px]">
                      外观主题
                      <select
                        value={settings.theme}
                        onChange={(e) => {
                          const t = e.target.value as ThemePreference;
                          setSettings({ ...settings, theme: t });
                          onThemeChange(t);
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <option value="light">暖纸浅色（默认）</option>
                        <option value="dark">深炭暗色</option>
                        <option value="system">跟随系统</option>
                      </select>
                    </label>
                  </div>

                  <div className="flex flex-wrap gap-5 pt-1 text-[12.5px]">
                    <label className="flex items-center gap-2">
                      <input
                        type="checkbox"
                        checked={settings.tray_enabled}
                        onChange={(e) => setSettings({ ...settings, tray_enabled: e.target.checked })}
                      />
                      <span>关闭主窗口时最小化到系统托盘常驻</span>
                    </label>
                    <label className="flex items-center gap-2">
                      <input
                        type="checkbox"
                        checked={settings.catch_up_on_start}
                        onChange={(e) => setSettings({ ...settings, catch_up_on_start: e.target.checked })}
                      />
                      <span>启动时若错过定时窗口自动补跑每日同步</span>
                    </label>
                  </div>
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
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="storage-switch-modal-title"
          className="fixed inset-0 z-50 flex items-center justify-center p-4"
          style={{ backgroundColor: "rgba(15, 17, 21, 0.45)" }}
          onClick={(e) => {
            if (e.target === e.currentTarget && !switchingDir) {
              setPendingDirSwitch(null);
            }
          }}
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
              <h2 id="storage-switch-modal-title" className="font-semibold" style={{ fontSize: "14px" }}>
                切换存储目录 — {pendingDirSwitch.entry.label}
              </h2>
            </div>

            <p className="mb-3 text-[12.5px]" style={{ color: "var(--ink-secondary)" }}>
              {pendingDirSwitch.targetPath === null
                ? `即将将「${pendingDirSwitch.entry.label}」恢复为默认存储路径。请选择是否将原目录已有内容一并迁移到新目录。`
                : `即将切换「${pendingDirSwitch.entry.label}」的存储位置。请选择是否将原目录已有内容一并迁移到新目录。`}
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
                  {pendingDirSwitch.entry.current_path}
                </div>
              </div>
              <div className="flex items-center gap-1 text-[11px]" style={{ color: "var(--ink-muted)" }}>
                <ArrowRight size={12} />
                <span>目标路径{pendingDirSwitch.targetPath === null ? "（默认）" : ""}</span>
              </div>
              <div className="selectable break-all font-mono font-medium" style={{ color: "var(--ink)" }}>
                {pendingDirSwitch.targetPath ?? pendingDirSwitch.entry.default_path}
              </div>
            </div>

            {pendingDirSwitch.entry.requires_restart && (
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
                    「{pendingDirSwitch.entry.label}」涉及应用进程级运行环境，建议切换后立即重启应用以确保所有后台服务与子进程指向新路径。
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
        </div>
      )}
    </div>
  );
}
