import { Activity, lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { emit, listen } from "@tauri-apps/api/event";
import { AlertTriangle, X } from "lucide-react";
import { ApprovalModal } from "./components/ApprovalModal";
import { CommandPalette } from "./components/CommandPalette";
import { Modal } from "./components/Modal";
import { ShortcutHelpModal } from "./components/ShortcutHelpModal";
import { Sidebar } from "./components/Sidebar";
import { SyncStatusPill } from "./components/SyncStatusPill";
import { localizeBackendMessage, useI18n } from "./i18n";
import { invalidateContentProfileNames } from "./lib/contentProfiles";
import { selectLatestTranslationStatus, type SettingsSection } from "./views/settings/settingsState";
import {
  applyTheme,
  applyUiTypography,
  initDesktopShell,
  isEditableTarget,
  isPlatformMod,
  isTauriRuntime,
  toggleThemePreference,
  type ThemePreference,
} from "./lib/desktopShell";
import {
  checkChromeBridge,
  dismissChromeDisconnectDialog,
  getAppStatus,
  getUiAppearance,
  themePreference,
  getTodayLocalDate,
  onActiveSearchProgress,
  onAnomalyNotification,
  onBookmarkSyncProgress,
  onChromeDisconnectPrompt,
  onContentTranslationProgress,
  onFeedTitlesTranslated,
  onInterestGeneration,
  onJobError,
  onPiApprovalRequest,
  onSyncProgress,
  onUiPrefsUpdated,
  onWidgetOpenFeedItem,
  onWikiEvolved,
  piRespondApproval,
  syncSocialBookmarks,
  triggerActiveSearch,
  triggerDailySync,
} from "./lib/ipc";
import type {
  AppStatus,
  ContentTranslationStatus,
  FeedFocusRequest,
  FeedItem,
  InterestGenerationEvent,
  PiApprovalRequestEvent,
  PiReferenceContext,
  SettingsConfig,
  SyncLogEntry,
  SyncProgressEvent,
  ViewId,
  WikiPageDetail,
} from "./lib/types";
import { FeedView } from "./views/FeedView";

const ChatView = lazy(() => import("./views/ChatView").then((m) => ({ default: m.ChatView })));

const WikiView = lazy(() => import("./views/WikiView").then((m) => ({ default: m.WikiView })));

const StudioView = lazy(() => import("./views/StudioView").then((m) => ({ default: m.StudioView })));

const ProfileView = lazy(() => import("./views/ProfileView").then((m) => ({ default: m.ProfileView })));

const SettingsView = lazy(() => import("./views/SettingsView").then((m) => ({ default: m.SettingsView })));

export interface NotifyOptions {
  isError?: boolean;
  actionLabel?: string;
  onAction?: () => void;
  durationMs?: number;
}

export type NotifyFn = (message: string, isErrorOrOpts?: boolean | NotifyOptions) => void;

interface ToastItem {
  id: number;
  message: string;
  isError?: boolean;
  actionLabel?: string;
  onAction?: () => void;
}

const VIEW_BY_INDEX: ViewId[] = ["feed", "wiki", "chat", "studio", "profile", "settings"];

export function App() {
  const { t, formatDateTime } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
  const formatDateTimeRef = useRef(formatDateTime);
  formatDateTimeRef.current = formatDateTime;

  const [activeView, setActiveView] = useState<ViewId>("feed");
  const [mountedViews, setMountedViews] = useState<Set<ViewId>>(() => new Set(["feed"]));
  const [viewHistory, setViewHistory] = useState<ViewId[]>(["feed"]);
  const [historyIdx, setHistoryIdx] = useState(0);
  const [commandPaletteOpen, setCommandPaletteOpen] = useState(false);
  const [shortcutHelpOpen, setShortcutHelpOpen] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem("ideadig.sidebarCollapsed") === "1";
    } catch {
      return false;
    }
  });
  const [chatNewSeq, setChatNewSeq] = useState(0);
  const [studioNewSeq, setStudioNewSeq] = useState(0);

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem("ideadig.sidebarCollapsed", next ? "1" : "0");
      } catch {
        // ignore storage errors
      }
      return next;
    });
  }, []);

  const navigateToView = useCallback((nextView: ViewId) => {
    setMountedViews((prev) => {
      if (prev.has(nextView)) return prev;
      const next = new Set(prev);
      next.add(nextView);
      return next;
    });
    setActiveView((current) => {
      if (current === nextView) return current;
      setViewHistory((hist) => {
        const sliced = hist.slice(0, historyIdx + 1);
        const updated = [...sliced, nextView].slice(-25);
        setHistoryIdx(updated.length - 1);
        return updated;
      });
      return nextView;
    });
  }, [historyIdx]);

  const canGoBack = historyIdx > 0;
  const canGoForward = historyIdx < viewHistory.length - 1;

  const goBack = useCallback(() => {
    if (historyIdx <= 0) return;
    const nextIdx = historyIdx - 1;
    const target = viewHistory[nextIdx];
    setHistoryIdx(nextIdx);
    setActiveView(target);
  }, [historyIdx, viewHistory]);

  const goForward = useCallback(() => {
    if (historyIdx >= viewHistory.length - 1) return;
    const nextIdx = historyIdx + 1;
    const target = viewHistory[nextIdx];
    setHistoryIdx(nextIdx);
    setActiveView(target);
  }, [historyIdx, viewHistory]);
  const [wikiDirty, setWikiDirty] = useState(false);
  const [chatDirty, setChatDirty] = useState(false);
  const [studioDirty, setStudioDirty] = useState(false);
  const [profileDirty, setProfileDirty] = useState(false);
  const [settingsDirty, setSettingsDirty] = useState(false);
  const dirty = wikiDirty || chatDirty || studioDirty || profileDirty || settingsDirty;
  useEffect(() => {
    if (isTauriRuntime()) void emit("draft-state", dirty);
  }, [dirty]);

  const [feedDate, setFeedDate] = useState<string>(() => getTodayLocalDate());
  const [theme, setTheme] = useState<ThemePreference>("light");
  const [status, setStatus] = useState<AppStatus | null>(null);
  const [syncing, setSyncing] = useState(false);
  const [activeSearchRunning, setActiveSearchRunning] = useState(false);
  const [bookmarkSyncRunning, setBookmarkSyncRunning] = useState(false);
  const [liveProgress, setLiveProgress] = useState<SyncProgressEvent | null>(null);
  const [liveActiveSearchProgress, setLiveActiveSearchProgress] =
    useState<SyncProgressEvent | null>(null);
  const [liveBookmarkProgress, setLiveBookmarkProgress] =
    useState<SyncProgressEvent | null>(null);
  const [liveInterestProgress, setLiveInterestProgress] = useState<InterestGenerationEvent | null>(
    null
  );
  const [liveTranslation, setLiveTranslation] = useState<ContentTranslationStatus | null>(null);
  const [syncLogs, setSyncLogs] = useState<SyncLogEntry[]>([]);
  const [settingsSectionSeed, setSettingsSectionSeed] = useState<SettingsSection | null>(null);
  const [refreshToken, setRefreshToken] = useState(0);

  // Cross-view handoff seeds
  const [feedFocusRequest, setFeedFocusRequest] = useState<FeedFocusRequest | null>(null);
  const feedFocusSeqRef = useRef(0);
  const [wikiJumpId, setWikiJumpId] = useState<string | null>(null);
  const [chatSeedRef, setChatSeedRef] = useState<PiReferenceContext | null>(null);
  const [chatSeedPrompt, setChatSeedPrompt] = useState<string | null>(null);
  const [chatSeedSeq, setChatSeedSeq] = useState(0);
  const [studioSeedTopic, setStudioSeedTopic] = useState<string | null>(null);
  const [studioSeedWikiIds, setStudioSeedWikiIds] = useState<string[]>([]);

  // Approval modal, Chrome disconnect reminder modal & selectable toast notifications
  const [approvalReq, setApprovalReq] = useState<PiApprovalRequestEvent | null>(null);
  const [showChromeDisconnectModal, setShowChromeDisconnectModal] = useState(false);
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  const notify: NotifyFn = useCallback((message: string, isErrorOrOpts?: boolean | NotifyOptions) => {
    const opts: NotifyOptions =
      typeof isErrorOrOpts === "boolean" ? { isError: isErrorOrOpts } : (isErrorOrOpts ?? {});
    const id = Date.now() + Math.floor(Math.random() * 1000);
    setToasts((prev) => [
      ...prev.slice(-2),
      {
        id,
        message,
        isError: opts.isError,
        actionLabel: opts.actionLabel,
        onAction: opts.onAction,
      },
    ]);
    const duration = opts.durationMs ?? (opts.actionLabel || opts.isError ? 7000 : 4500);
    window.setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, duration);
  }, []);

  const statusRequest = useRef(0);
  const refreshStatus = useCallback(() => {
    const request = ++statusRequest.current;
    getAppStatus()
      .then((st) => {
        if (request !== statusRequest.current) return;
        setStatus((prev) => {
          const sameValue = (a: unknown, b: unknown): boolean => {
            if (a === b) return true;
            if (Array.isArray(a) && Array.isArray(b)) {
              return a.length === b.length && a.every((v, i) => sameValue(v, b[i]));
            }
            if (
              a &&
              b &&
              typeof a === "object" &&
              typeof b === "object" &&
              !Array.isArray(a) &&
              !Array.isArray(b)
            ) {
              const ka = Object.keys(a as Record<string, unknown>);
              const kb = Object.keys(b as Record<string, unknown>);
              return (
                ka.length === kb.length &&
                ka.every((k) =>
                  sameValue(
                    (a as Record<string, unknown>)[k],
                    (b as Record<string, unknown>)[k]
                  )
                )
              );
            }
            return false;
          };
          if (
            prev &&
            (Object.keys(st) as (keyof AppStatus)[]).every((key) =>
              sameValue(st[key], prev[key])
            )
          ) {
            return prev;
          }
          return st;
        });
        setSyncing(st.syncing);
        setActiveSearchRunning(st.active_search_running);
        setBookmarkSyncRunning(st.bookmark_sync_running);
        if (st.chrome_bridge_connected) {
          setShowChromeDisconnectModal(false);
        } else if (st.pending_chrome_disconnect_dialog && !document.hidden) {
          setShowChromeDisconnectModal(true);
        }
      })
      .catch(() => {
        // non-fatal
      });
  }, []);

  const handleBridgeStatusChange = useCallback((connected: boolean) => {
    setStatus((prev) =>
      prev && prev.chrome_bridge_connected !== connected
        ? { ...prev, chrome_bridge_connected: connected }
        : prev
    );
    if (connected) {
      setShowChromeDisconnectModal(false);
    }
    refreshStatus();
  }, [refreshStatus]);

  useEffect(() => {
    if (status?.chrome_bridge_connected || (status && !status.pending_chrome_disconnect_dialog)) {
      setShowChromeDisconnectModal(false);
    } else if (status?.pending_chrome_disconnect_dialog && !document.hidden) {
      setShowChromeDisconnectModal(true);
    }
  }, [status?.chrome_bridge_connected, status?.pending_chrome_disconnect_dialog]);

  // Desktop shell initialization + appearance load & live cross-window sync
  useEffect(() => {
    const cleanupShell = initDesktopShell();
    refreshStatus();
    let disposed = false;
    // Automatically run browser engine (Diting / Chrome 19825) & platform login detection on startup.
    checkChromeBridge()
      .then(() => {
        if (!disposed) refreshStatus();
      })
      .catch(() => {
        // non-fatal on startup
      });
    const unlisteners: Array<() => void> = [];
    const register = (stop: () => void) => {
      if (disposed) stop();
      else unlisteners.push(stop);
    };
    getUiAppearance()
      .then((prefs) => {
        if (disposed) return;
        setTheme(prefs.theme);
        applyTheme(prefs.theme);
        applyUiTypography(prefs.ui_font_family, prefs.ui_font_size ?? 13);
      })
      .catch((err) => {
        if (!disposed) notify(tRef.current("app.loadAppearanceFailed", { error: String(err) }), true);
      });
    onUiPrefsUpdated((prefs) => {
      if (disposed) return;
      setTheme(prefs.theme);
      applyTheme(prefs.theme);
      applyUiTypography(prefs.ui_font_family, prefs.ui_font_size ?? 13);
    }).then(register);
    const menu = isTauriRuntime() ? listen("open-settings", () => {
      if (!document.querySelector('[aria-modal="true"]')) navigateToView("settings");
    }) : null;
    const menuNav = isTauriRuntime() ? listen<string>("menu-navigate-view", (ev) => {
      const target = ev.payload as ViewId;
      if (VIEW_BY_INDEX.includes(target) && !document.querySelector('[aria-modal="true"]')) {
        navigateToView(target);
      }
    }) : null;
    const menuSidebar = isTauriRuntime() ? listen("menu-toggle-sidebar", () => {
      toggleSidebar();
    }) : null;
    const menuShortcuts = isTauriRuntime() ? listen("menu-open-shortcuts", () => {
      setCommandPaletteOpen(false);
      setShortcutHelpOpen((prev) => !prev);
    }) : null;
    return () => {
      disposed = true;
      for (const fn of unlisteners) fn();
      void menu?.then((stop) => stop());
      void menuNav?.then((stop) => stop());
      void menuSidebar?.then((stop) => stop());
      void menuShortcuts?.then((stop) => stop());
      cleanupShell();
    };
  }, [refreshStatus, notify, navigateToView, toggleSidebar]);

  // Keep sidebar Chrome bridge & vault status in sync after extension connects or window regains focus.
  useEffect(() => {
    const onFocusOrVisible = () => {
      if (!document.hidden) refreshStatus();
    };
    window.addEventListener("focus", onFocusOrVisible);
    document.addEventListener("visibilitychange", onFocusOrVisible);
    const intervalMs = status?.chrome_bridge_connected ? 30_000 : 3_000;
    const timer = window.setInterval(() => {
      if (!document.hidden) refreshStatus();
    }, intervalMs);
    return () => {
      window.removeEventListener("focus", onFocusOrVisible);
      document.removeEventListener("visibilitychange", onFocusOrVisible);
      window.clearInterval(timer);
    };
  }, [refreshStatus, status?.chrome_bridge_connected]);

  const themeSaving = useRef(false);
  const handleThemeChange = useCallback(async (next: ThemePreference) => {
    if (themeSaving.current || next === theme) return;
    themeSaving.current = true;
    setTheme(next);
    applyTheme(next);
    try {
      await themePreference(next);
    } catch (err) {
      applyTheme(theme);
      setTheme(theme);
      notify(tRef.current("app.saveAppearanceFailed", { error: String(err) }), true);
    } finally {
      themeSaving.current = false;
    }
  }, [theme, notify]);

  const handleStorageDirectorySwitched = useCallback(
    (nextStatus: AppStatus, nextSettings: SettingsConfig, message?: string) => {
      ++statusRequest.current;
      setStatus(nextStatus);
      setSyncing(nextStatus.syncing);
      setActiveSearchRunning(nextStatus.active_search_running);
      setBookmarkSyncRunning(nextStatus.bookmark_sync_running);
      setLiveProgress(null);
      setLiveActiveSearchProgress(null);
      setLiveBookmarkProgress(null);
      setLiveInterestProgress(null);
      setLiveTranslation(null);
      setTheme(nextSettings.theme);
      applyTheme(nextSettings.theme);
      applyUiTypography(nextSettings.ui_font_family, nextSettings.ui_font_size ?? 13);
      invalidateContentProfileNames();
      setRefreshToken((n) => n + 1);
      notify(message || tRef.current("app.storageSwitched", { path: nextStatus.data_dir }));
    },
    [notify]
  );

  const handleToggleTheme = useCallback(() => {
    const next = toggleThemePreference(
      theme,
      document.documentElement.classList.contains("dark")
    );
    void handleThemeChange(next);
  }, [theme, handleThemeChange]);

  // Global keyboard shortcuts: Mod+K command palette, ? help, Mod+[/] history, Mod+1..6, Mod+,, Mod+S
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing || e.keyCode === 229 || e.defaultPrevented) return;
      const modalOpen = Boolean(document.querySelector('[aria-modal="true"]'));

      // Mod+K toggles Command Palette even when no other modal is open
      if (isPlatformMod(e) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "k") {
        if (!modalOpen || commandPaletteOpen) {
          e.preventDefault();
          setShortcutHelpOpen(false);
          setCommandPaletteOpen((prev) => !prev);
        }
        return;
      }

      // '?' toggles Keyboard Shortcut Cheat Sheet outside editable fields
      if (
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        e.key === "?" &&
        !isEditableTarget(e.target)
      ) {
        if (!modalOpen || shortcutHelpOpen) {
          e.preventDefault();
          setCommandPaletteOpen(false);
          setShortcutHelpOpen((prev) => !prev);
        }
        return;
      }

      if (!isPlatformMod(e) || e.altKey || e.shiftKey || modalOpen) return;
      const lower = e.key.toLowerCase();
      if (lower === "s") {
        e.preventDefault();
        document.querySelector<HTMLButtonElement>("main [data-save]:not([disabled])")?.click();
        return;
      }
      if (e.key === "\\") {
        e.preventDefault();
        toggleSidebar();
        return;
      }
      if (e.key === "[") {
        e.preventDefault();
        goBack();
        return;
      }
      if (e.key === "]") {
        e.preventDefault();
        goForward();
        return;
      }
      if (e.key === ",") {
        e.preventDefault();
        navigateToView("settings");
        return;
      }
      if (lower === "n") {
        if (activeView === "chat") {
          e.preventDefault();
          setChatNewSeq((n) => n + 1);
          return;
        }
        if (activeView === "studio") {
          e.preventDefault();
          setStudioNewSeq((n) => n + 1);
          return;
        }
      }
      const num = Number(e.key);
      if (num >= 1 && num <= 6) {
        e.preventDefault();
        navigateToView(VIEW_BY_INDEX[num - 1]);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activeView, commandPaletteOpen, shortcutHelpOpen, goBack, goForward, navigateToView, toggleSidebar]);

  // Global Tauri events
  useEffect(() => {
    const unlisteners: Array<() => void> = [];
    let disposed = false;
    const register = (stop: () => void) => {
      if (disposed) stop();
      else unlisteners.push(stop);
    };

    onSyncProgress((ev) => {
      setLiveProgress(ev);
      const isTerminal =
        ev.stage === "同步完成" ||
        ev.stage === "done" ||
        ev.stage === "failed" ||
        ev.stage === "cancelled";
      setSyncing(!isTerminal);
      const isWarn =
        ev.stage === "cancelled" ||
        ev.detail.includes("失败") ||
        ev.detail.includes("降级") ||
        ev.detail.includes("未连接");
      setSyncLogs((prev) => [
        ...prev.slice(-399),
        {
          id: `log-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          timestamp: formatDateTimeRef.current(new Date(), { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }),
          job_id: ev.job_id,
          category: "daily_sync",
          stage: ev.stage,
          detail: ev.detail,
          completed: ev.completed,
          total: ev.total,
          level: ev.stage === "failed" ? "error" : isWarn ? "warn" : "info",
        },
      ]);
      if (isTerminal) {
        if (ev.stage !== "failed") {
          notify(ev.detail);
        }
        setRefreshToken((n) => n + 1);
        refreshStatus();
      } else if (ev.stage === "translate" && ev.total > 0 && ev.completed >= ev.total) {
        setRefreshToken((n) => n + 1);
      }
    }).then(register);

    onActiveSearchProgress((ev) => {
      setLiveActiveSearchProgress(ev);
      const isTerminal =
        ev.stage === "同步完成" ||
        ev.stage === "done" ||
        ev.stage === "failed" ||
        ev.stage === "cancelled";
      setActiveSearchRunning(!isTerminal);
      const isWarn =
        ev.stage === "cancelled" ||
        ev.detail.includes("失败") ||
        ev.detail.includes("降级") ||
        ev.detail.includes("未连接") ||
        ev.detail.includes("上限");
      setSyncLogs((prev) => [
        ...prev.slice(-399),
        {
          id: `srch-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          timestamp: formatDateTimeRef.current(new Date(), { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }),
          job_id: ev.job_id,
          category: "active_search",
          stage: ev.stage,
          detail: ev.detail,
          completed: ev.completed,
          total: ev.total,
          level: ev.stage === "failed" ? "error" : isWarn ? "warn" : "info",
        },
      ]);
      if (isTerminal) {
        if (ev.stage !== "failed") {
          notify(ev.detail);
        }
        setRefreshToken((n) => n + 1);
        refreshStatus();
      } else if (ev.stage === "translate" && ev.total > 0 && ev.completed >= ev.total) {
        setRefreshToken((n) => n + 1);
      }
    }).then(register);

    onFeedTitlesTranslated(() => {
      setRefreshToken((n) => n + 1);
    }).then(register);

    onAnomalyNotification((ev) => {
      const title =
        ev.dedup_key === "model_degraded_to_free"
          ? ev.title || tRef.current("app.degradedFallbackTitle")
          : ev.title;
      const message = ev.body
        ? tRef.current("shell.toast.titleBody", { title, body: ev.body })
        : title;
      notify(message, true);
    }).then(register);

    onWidgetOpenFeedItem((ev) => {
      const seq = ++feedFocusSeqRef.current;
      if (ev.feed_date) {
        setFeedDate(ev.feed_date);
      }
      setFeedFocusRequest({ ...ev, seq });
      navigateToView("feed");
    }).then(register);

    onBookmarkSyncProgress((ev) => {
      setLiveBookmarkProgress(ev);
      const isTerminal = ev.stage === "同步完成" || ev.stage === "done" || ev.stage === "failed";
      setBookmarkSyncRunning(!isTerminal);
      const isWarn =
        ev.detail.includes("跳过") ||
        ev.detail.includes("失败") ||
        ev.detail.includes("未连接");
      setSyncLogs((prev) => [
        ...prev.slice(-399),
        {
          id: `bm-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          timestamp: formatDateTimeRef.current(new Date(), { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }),
          job_id: ev.job_id,
          category: "bookmark_sync",
          stage: ev.stage,
          detail: ev.detail,
          completed: ev.completed,
          total: ev.total,
          level: ev.stage === "failed" ? "error" : isWarn ? "warn" : "info",
        },
      ]);
      if (isTerminal) {
        if (ev.stage !== "failed") {
          notify(ev.detail);
        }
        setRefreshToken((n) => n + 1);
        refreshStatus();
      }
    }).then(register);

    onContentTranslationProgress((ev) => {
      setLiveTranslation((prev) => selectLatestTranslationStatus(prev, ev.status));
      setSyncLogs((prev) => [
        ...prev.slice(-399),
        {
          id: `tq-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          timestamp: formatDateTimeRef.current(new Date(), { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }),
          job_id: ev.status.run_id ?? "content_translation",
          category: "content_translation",
          stage: ev.stage,
          detail: ev.detail,
          completed: ev.status.completed,
          total: ev.status.total,
          level: ev.level,
        },
      ]);
    }).then(register);

    onWikiEvolved((ev) => {
      setRefreshToken((n) => n + 1);
      refreshStatus();
      notify(
        tRef.current("app.wikiEvolved", {
          summary: ev.summary,
          oid: ev.commit_oid.slice(0, 7),
        })
      );
    }).then(register);

    onPiApprovalRequest((req) => {
      setApprovalReq(req);
    }).then(register);

    onChromeDisconnectPrompt(() => {
      refreshStatus();
    }).then(register);

    onJobError((err) => {
      notify(
        tRef.current("app.jobFailed", {
          jobKind: err.job_kind,
          message: localizeBackendMessage(err.message, tRef.current),
        }),
        true
      );
      const category: SyncLogEntry["category"] =
        err.job_kind === "cold_start"
          ? "interest_gen"
          : err.job_kind === "active_search"
            ? "active_search"
            : err.job_kind === "bookmark_sync"
              ? "bookmark_sync"
              : "daily_sync";
      setSyncLogs((prev) => [
        ...prev.slice(-399),
        {
          id: `err-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          timestamp: formatDateTimeRef.current(new Date(), { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }),
          job_id: err.job_id,
          category,
          stage: err.job_kind,
          detail: err.message,
          completed: 0,
          total: 0,
          level: "error",
        },
      ]);
      if (err.job_kind === "active_search") {
        setActiveSearchRunning(false);
      } else if (err.job_kind === "bookmark_sync") {
        setBookmarkSyncRunning(false);
      } else if (err.job_kind === "daily_sync") {
        setSyncing(false);
      }
      refreshStatus();
    }).then(register);

    onInterestGeneration((ev) => {
      setLiveInterestProgress(ev);
      setStatus((prev) =>
        prev
          ? {
              ...prev,
              interests_ready: ev.interests_ready,
              interest_gen_running:
                ev.kind === "started" || ev.kind === "queued"
                  ? true
                  : ev.kind === "completed" || ev.kind === "failed" || ev.kind === "cancelled"
                    ? false
                    : prev.interest_gen_running || ev.stage !== "bookmark_cluster",
              interest_gen_queued: ev.queued_count,
              interest_gen_stage:
                ev.kind === "started" || ev.kind === "progress" || ev.kind === "queued"
                  ? ev.detail || ev.stage
                  : null,
            }
          : prev
      );
      const isWarn =
        ev.kind === "cancelled" ||
        ev.detail.includes("跳过") ||
        ev.detail.includes("未连接") ||
        ev.detail.includes("失败") ||
        ev.detail.includes("不存在");
      setSyncLogs((prev) => [
        ...prev.slice(-399),
        {
          id: `int-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          timestamp: formatDateTimeRef.current(new Date(), { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }),
          job_id: "interest_gen",
          category: "interest_gen",
          stage: ev.stage || "interest_gen",
          detail: ev.detail,
          completed: ev.completed,
          total: ev.total,
          level: ev.kind === "failed" ? "error" : isWarn ? "warn" : "info",
        },
      ]);
      if (ev.kind === "completed") {
        setRefreshToken((n) => n + 1);
        refreshStatus();
        notify(ev.detail, !ev.interests_ready);
      } else if (ev.kind === "failed") {
        refreshStatus();
        notify(
          tRef.current("app.interestGenFailed", { error: ev.error ?? ev.detail }),
          true
        );
      } else if (ev.kind === "cancelled") {
        setRefreshToken((n) => n + 1);
        refreshStatus();
        notify(ev.detail || tRef.current("app.interestGenCancelled"));
      } else if (ev.kind === "started" || ev.kind === "queued") {
        notify(ev.detail);
      }
    }).then(register);

    return () => {
      disposed = true;
      for (const fn of unlisteners) fn();
    };
  }, [notify, refreshStatus]);

  const statusRef = useRef(status);
  statusRef.current = status;

  const checkInterestsReadyForSync = useCallback((): boolean => {
    const currentStatus = statusRef.current;
    if (currentStatus && !currentStatus.interests_ready) {
      if (currentStatus.interest_gen_running) {
        notify(tRef.current("errors.noInterestsRunning"), true);
      } else {
        notify(tRef.current("errors.noInterests"), true);
      }
      return false;
    }
    return true;
  }, [notify]);

  const handleTriggerSync = useCallback(async () => {
    if (!checkInterestsReadyForSync()) return;
    try {
      await triggerDailySync({ force: true });
      refreshStatus();
      notify(tRef.current("app.syncStartedAll"));
    } catch (err) {
      notify(
        tRef.current("app.syncStartFailed", {
          error: localizeBackendMessage(String(err), tRef.current),
        }),
        true
      );
    }
  }, [checkInterestsReadyForSync, notify, refreshStatus]);

  const handleTriggerSyncAction = useCallback(() => {
    void handleTriggerSync();
  }, [handleTriggerSync]);

  const handleConsumeFeedFocusRequest = useCallback((seq: number) => {
    setFeedFocusRequest((prev) => (prev?.seq === seq ? null : prev));
  }, []);

  const handleTriggerRssSync = async () => {
    if (syncing) return;
    if (!checkInterestsReadyForSync()) return;
    setSyncing(true);
    try {
      await triggerDailySync({ force: true, rss_only: true });
      refreshStatus();
      notify(tRef.current("app.rssSyncStarted"));
    } catch (err) {
      setSyncing(false);
      notify(
        tRef.current("app.rssSyncStartFailed", {
          error: localizeBackendMessage(String(err), tRef.current),
        }),
        true
      );
    }
  };

  const handleTriggerActiveSearch = async () => {
    if (activeSearchRunning) return;
    if (!checkInterestsReadyForSync()) return;
    setActiveSearchRunning(true);
    try {
      const res = await triggerActiveSearch();
      refreshStatus();
      notify(res.message);
    } catch (err) {
      setActiveSearchRunning(false);
      notify(
        tRef.current("app.activeSearchStartFailed", {
          error: localizeBackendMessage(String(err), tRef.current),
        }),
        true
      );
    }
  };

  const handleTriggerBookmarkSync = async (resetExisting = false) => {
    if (bookmarkSyncRunning) return;
    setBookmarkSyncRunning(true);
    try {
      const res = await syncSocialBookmarks(resetExisting ? { reset_existing: true } : undefined);
      refreshStatus();
      notify(res.message);
    } catch (err) {
      setBookmarkSyncRunning(false);
      notify(
        tRef.current("app.bookmarkSyncStartFailed", {
          error: localizeBackendMessage(String(err), tRef.current),
        }),
        true
      );
    }
  };

  const jumpSettings = useCallback(
    (section: SettingsSection) => {
      setSettingsSectionSeed(section);
      navigateToView("settings");
    },
    [navigateToView]
  );

  const handleAskPiWithFeed = useCallback(
    (item: FeedItem) => {
      const title = item.translated_title || item.title;
      setChatSeedRef({ kind: "feed", id: item.id, title });
      setChatSeedPrompt("");
      setChatSeedSeq((n) => n + 1);
      navigateToView("chat");
    },
    [navigateToView]
  );

  const handleAskPiWithWiki = useCallback(
    (page: WikiPageDetail) => {
      setChatSeedRef({ kind: "wiki", id: page.id, title: page.title });
      setChatSeedPrompt(tRef.current("app.askPiWikiPrompt", { title: page.title }));
      setChatSeedSeq((n) => n + 1);
      navigateToView("chat");
    },
    [navigateToView]
  );

  const handleJumpToWiki = useCallback(
    (wikiId: string) => {
      setWikiJumpId(wikiId);
      navigateToView("wiki");
    },
    [navigateToView]
  );

  const handleTransferToStudio = useCallback(
    (topic: string, wikiIds: string[]) => {
      setStudioSeedTopic(topic);
      setStudioSeedWikiIds(wikiIds);
      navigateToView("studio");
    },
    [navigateToView]
  );

  const handleTransferFeedToStudio = useCallback(
    (item: FeedItem) => {
      const title = item.translated_title || item.title;
      handleTransferToStudio(tRef.current("app.studioFromFeedTopic", { title }), []);
    },
    [handleTransferToStudio]
  );

  const handleTransferWikiToStudio = useCallback(
    (page: WikiPageDetail) => {
      handleTransferToStudio(page.title, [page.id]);
    },
    [handleTransferToStudio]
  );

  const handleJumpToFeedItem = useCallback(
    (item: FeedItem) => {
      const seq = ++feedFocusSeqRef.current;
      setFeedFocusRequest({
        item_id: item.id,
        platform: item.platform,
        target_tab: item.is_bookmark ? "bookmarks" : "recommended",
        feed_date: feedDate,
        seq,
      });
      navigateToView("feed");
    },
    [feedDate, navigateToView]
  );

  const handleRespondApproval = async (requestId: string, approved: boolean) => {
    setApprovalReq(null);
    try {
      await piRespondApproval({ request_id: requestId, approved });
    } catch (err) {
      notify(tRef.current("app.approvalRespondFailed", { error: String(err) }), true);
    }
  };

  const handleDismissChromeDisconnectModal = useCallback(
    async (openSettings: boolean) => {
      setShowChromeDisconnectModal(false);
      try {
        await dismissChromeDisconnectDialog();
      } catch {
        // non-fatal
      }
      if (openSettings) {
        jumpSettings("sources");
      }
      refreshStatus();
    },
    [refreshStatus, jumpSettings]
  );

  return (
    <div className="flex h-full w-full overflow-hidden">
      {!sidebarCollapsed && (
        <Sidebar
          activeView={activeView}
          drafts={{ wiki: wikiDirty, chat: chatDirty, studio: studioDirty, profile: profileDirty, settings: settingsDirty }}
          onSelectView={navigateToView}
          status={status}
          theme={theme}
          onToggleTheme={handleToggleTheme}
          onOpenChromeDiagnostics={() => jumpSettings("sources")}
          onOpenCommandPalette={() => setCommandPaletteOpen(true)}
          onOpenShortcuts={() => setShortcutHelpOpen(true)}
          onOpenCorpus={() => jumpSettings("corpus")}
          onToggleCollapse={toggleSidebar}
        />
      )}

      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        <SyncStatusPill
          activeView={activeView}
          feedDate={feedDate}
          onChangeFeedDate={setFeedDate}
          canGoBack={canGoBack}
          canGoForward={canGoForward}
          onGoBack={goBack}
          onGoForward={goForward}
          sidebarCollapsed={sidebarCollapsed}
          onToggleSidebar={toggleSidebar}
          status={status}
          liveProgress={liveProgress}
          liveActiveSearchProgress={liveActiveSearchProgress}
          liveBookmarkProgress={liveBookmarkProgress}
          liveInterestProgress={liveInterestProgress}
          liveTranslation={liveTranslation}
          syncLogs={syncLogs}
          syncing={syncing}
          activeSearchRunning={activeSearchRunning}
          bookmarkSyncRunning={bookmarkSyncRunning}
          onTriggerSync={() => void handleTriggerSync()}
          onTriggerRssSync={() => void handleTriggerRssSync()}
          onTriggerActiveSearch={() => void handleTriggerActiveSearch()}
          onTriggerBookmarkSync={() => void handleTriggerBookmarkSync(false)}
          onOpenSyncProgress={() => jumpSettings("progress")}
          onOpenInterestSetup={() => jumpSettings("corpus")}
        />

        <main className="relative min-h-0 flex-1 overflow-hidden">
          <Activity mode={activeView === "feed" ? "visible" : "hidden"}>
            <FeedView
              isActive={activeView === "feed"}
              feedDate={feedDate}
              onChangeFeedDate={setFeedDate}
              status={status}
              focusRequest={feedFocusRequest}
              onConsumeFocusRequest={handleConsumeFeedFocusRequest}
              onAskPiWithFeed={handleAskPiWithFeed}
              onTransferFeedToStudio={handleTransferFeedToStudio}
              onTriggerSync={handleTriggerSyncAction}
              onJumpSettings={jumpSettings}
              onNotify={notify}
              onRefreshStatus={refreshStatus}
              refreshToken={refreshToken}
            />
          </Activity>
          <Suspense fallback={<div role="status" className="p-5">{t("common.opening")}</div>}>
            {(mountedViews.has("wiki") || wikiDirty) && (
              <Activity mode={activeView === "wiki" ? "visible" : "hidden"}>
                <WikiView
                  onDirtyChange={setWikiDirty}
                  initialPageId={wikiJumpId}
                  onAskPiWithWiki={handleAskPiWithWiki}
                  onTransferWikiToStudio={handleTransferWikiToStudio}
                  onJumpSettings={jumpSettings}
                  onNotify={notify}
                  refreshToken={refreshToken}
                />
              </Activity>
            )}
            {(mountedViews.has("chat") || chatDirty) && (
              <Activity mode={activeView === "chat" ? "visible" : "hidden"}>
                <ChatView
                  onDirtyChange={setChatDirty}
                  seedReference={chatSeedRef}
                  seedPrompt={chatSeedPrompt}
                  seedSeq={chatSeedSeq}
                  newSessionSeq={chatNewSeq}
                  onConsumeSeed={() => {
                    setChatSeedRef(null);
                    setChatSeedPrompt(null);
                  }}
                  onJumpToWiki={handleJumpToWiki}
                  onTransferToStudio={handleTransferToStudio}
                  onJumpSettings={jumpSettings}
                  onNotify={notify}
                />
              </Activity>
            )}
            {(mountedViews.has("studio") || studioDirty) && (
              <Activity mode={activeView === "studio" ? "visible" : "hidden"}>
                <StudioView
                  onDirtyChange={setStudioDirty}
                  seedTopic={studioSeedTopic}
                  seedWikiIds={studioSeedWikiIds}
                  newProjectSeq={studioNewSeq}
                  onConsumeSeed={() => {
                    setStudioSeedTopic(null);
                    setStudioSeedWikiIds([]);
                  }}
                  onNotify={notify}
                />
              </Activity>
            )}
            {(mountedViews.has("profile") || profileDirty) && (
              <Activity mode={activeView === "profile" ? "visible" : "hidden"}>
                <ProfileView
                  onDirtyChange={setProfileDirty}
                  onJumpSettings={jumpSettings}
                  onNotify={notify}
                  refreshToken={refreshToken}
                />
              </Activity>
            )}
            {(mountedViews.has("settings") || settingsDirty) && (
              <Activity mode={activeView === "settings" ? "visible" : "hidden"}>
                <SettingsView
                  isActive={activeView === "settings"}
                  onDirtyChange={setSettingsDirty}
                  theme={theme}
                  hasOtherDrafts={wikiDirty || chatDirty || studioDirty || profileDirty}
                  onBridgeStatusChange={handleBridgeStatusChange}
                  onSettingsSaved={refreshStatus}
                  onFetchedFeedCleared={() => {
                    refreshStatus();
                    setRefreshToken((n) => n + 1);
                  }}
                  onProfileWikiCleared={() => {
                    setLiveInterestProgress(null);
                    refreshStatus();
                    setRefreshToken((n) => n + 1);
                  }}
                  onStorageDirectorySwitched={handleStorageDirectorySwitched}
                  onNotify={notify}
                  status={status}
                  syncing={syncing}
                  activeSearchRunning={activeSearchRunning}
                  bookmarkSyncRunning={bookmarkSyncRunning}
                  liveProgress={liveProgress}
                  liveActiveSearchProgress={liveActiveSearchProgress}
                  liveBookmarkProgress={liveBookmarkProgress}
                  liveInterestProgress={liveInterestProgress}
                  liveTranslation={liveTranslation}
                  syncLogs={syncLogs}
                  refreshToken={refreshToken}
                  onClearSyncLogs={() => setSyncLogs([])}
                  onTriggerRssSync={() => void handleTriggerRssSync()}
                  onTriggerActiveSearch={() => void handleTriggerActiveSearch()}
                  onTriggerBookmarkSync={(reset) => handleTriggerBookmarkSync(reset)}
                  initialSection={settingsSectionSeed}
                  onConsumeInitialSection={() => setSettingsSectionSeed(null)}
                />
              </Activity>
            )}
          </Suspense>

          {/* Selectable toast status / error notifications with optional Undo / CTA action */}
          {toasts.length > 0 && (
            <div className="pointer-events-none fixed bottom-14 right-4 z-40 flex max-w-[440px] flex-col gap-1.5">
              {toasts.map((t) => (
                <div
                  key={t.id}
                  role={t.isError ? "alert" : "status"}
                  className="pointer-events-auto selectable flex items-center justify-between gap-2.5 rounded-[6px] border px-3 py-2 text-[12.5px] shadow-md"
                  style={{
                    backgroundColor: "var(--bg-surface)",
                    borderColor: t.isError ? "var(--danger)" : "var(--border-strong)",
                    color: t.isError ? "var(--danger)" : "var(--ink)",
                  }}
                >
                  <span className="flex min-w-0 items-start gap-2 leading-snug">
                    {t.isError && <AlertTriangle size={14} className="mt-0.5 shrink-0" />}
                    <span className="min-w-0">{t.message}</span>
                  </span>
                  <div className="flex shrink-0 items-center gap-1">
                    {t.actionLabel && t.onAction && (
                      <button
                        type="button"
                        onClick={() => {
                          setToasts((prev) => prev.filter((x) => x.id !== t.id));
                          t.onAction?.();
                        }}
                        className="btn-base btn-secondary btn-sm font-medium"
                      >
                        {t.actionLabel}
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => setToasts((prev) => prev.filter((x) => x.id !== t.id))}
                      className="btn-ghost shrink-0 rounded p-0.5"
                      aria-label={tRef.current("common.dismiss")}
                    >
                      <X size={12} />
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </main>
      </div>

      <CommandPalette
        open={commandPaletteOpen}
        feedDate={feedDate}
        onClose={() => setCommandPaletteOpen(false)}
        onSelectView={navigateToView}
        onJumpSettings={jumpSettings}
        onJumpWikiPage={handleJumpToWiki}
        onJumpFeedItem={handleJumpToFeedItem}
        onTriggerSync={() => void handleTriggerSync()}
        onTriggerRssSync={() => void handleTriggerRssSync()}
        onTriggerActiveSearch={() => void handleTriggerActiveSearch()}
        onTriggerBookmarkSync={() => void handleTriggerBookmarkSync(false)}
        onToggleTheme={handleToggleTheme}
        onToggleSidebar={toggleSidebar}
        onOpenShortcuts={() => setShortcutHelpOpen(true)}
        onNewChat={() => {
          navigateToView("chat");
          setChatNewSeq((n) => n + 1);
        }}
        onNewStudio={() => {
          navigateToView("studio");
          setStudioNewSeq((n) => n + 1);
        }}
      />

      <ShortcutHelpModal
        open={shortcutHelpOpen}
        onClose={() => setShortcutHelpOpen(false)}
      />

      <ApprovalModal request={approvalReq} onRespond={(id, ok) => void handleRespondApproval(id, ok)} />

      {showChromeDisconnectModal && (
        <Modal
          labelledBy="chrome-disconnect-modal-title"
          onDismiss={() => void handleDismissChromeDisconnectModal(false)}
        >
          <div
            className="w-full max-w-[460px] rounded-[8px] border p-4 shadow-lg"
            style={{
              backgroundColor: "var(--bg-surface)",
              borderColor: "var(--border-strong)",
            }}
          >
            <div className="mb-2 flex items-center gap-2">
              <AlertTriangle size={16} style={{ color: "var(--danger)" }} />
              <h2 id="chrome-disconnect-modal-title" className="text-[14px] font-semibold">
                {t("app.chromeDisconnect.title")}
              </h2>
            </div>

            <p className="mb-4 text-[13px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
              {t("app.chromeDisconnect.body")}
            </p>

            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                onClick={() => void handleDismissChromeDisconnectModal(false)}
                className="btn-base btn-secondary"
              >
                {t("app.chromeDisconnect.snoozeToday")}
              </button>
              <button
                type="button"
                onClick={() => void handleDismissChromeDisconnectModal(true)}
                className="btn-base btn-primary"
              >
                {t("app.chromeDisconnect.openSettings")}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}

export default App;
