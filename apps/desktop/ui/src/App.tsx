import { useCallback, useEffect, useState } from "react";
import { X } from "lucide-react";
import { ApprovalModal } from "./components/ApprovalModal";
import { Sidebar } from "./components/Sidebar";
import { SyncStatusPill } from "./components/SyncStatusPill";
import {
  applyTheme,
  initDesktopShell,
  isPlatformMod,
  type ThemePreference,
} from "./lib/desktopShell";
import {
  getAppStatus,
  getSettings,
  onJobError,
  onPiApprovalRequest,
  onSyncProgress,
  onWikiEvolved,
  piRespondApproval,
  saveSettings,
  triggerDailySync,
} from "./lib/ipc";
import type {
  AppStatus,
  FeedItem,
  PiApprovalRequestEvent,
  PiReferenceContext,
  SyncProgressEvent,
  ViewId,
  WikiPageDetail,
} from "./lib/types";
import { ChatView } from "./views/ChatView";
import { FeedView } from "./views/FeedView";
import { ProfileView } from "./views/ProfileView";
import { SettingsView } from "./views/SettingsView";
import { StudioView } from "./views/StudioView";
import { WikiView } from "./views/WikiView";

interface ToastItem {
  id: number;
  message: string;
  isError?: boolean;
}

const VIEW_BY_INDEX: ViewId[] = ["feed", "wiki", "chat", "studio", "profile", "settings"];

export function App() {
  const [activeView, setActiveView] = useState<ViewId>("feed");
  const [theme, setTheme] = useState<ThemePreference>("light");
  const [status, setStatus] = useState<AppStatus | null>(null);
  const [syncing, setSyncing] = useState(false);
  const [liveProgress, setLiveProgress] = useState<SyncProgressEvent | null>(null);
  const [refreshToken, setRefreshToken] = useState(0);

  // Cross-view handoff seeds
  const [wikiJumpId, setWikiJumpId] = useState<string | null>(null);
  const [chatSeedRef, setChatSeedRef] = useState<PiReferenceContext | null>(null);
  const [chatSeedPrompt, setChatSeedPrompt] = useState<string | null>(null);
  const [studioSeedTopic, setStudioSeedTopic] = useState<string | null>(null);
  const [studioSeedWikiIds, setStudioSeedWikiIds] = useState<string[]>([]);

  // Approval modal & selectable toast notifications
  const [approvalReq, setApprovalReq] = useState<PiApprovalRequestEvent | null>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  const notify = useCallback((message: string, isError = false) => {
    const id = Date.now() + Math.floor(Math.random() * 1000);
    setToasts((prev) => [...prev.slice(-2), { id, message, isError }]);
    window.setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 4500);
  }, []);

  const refreshStatus = useCallback(() => {
    getAppStatus()
      .then((st) => {
        setStatus(st);
        setSyncing(st.syncing);
      })
      .catch(() => {
        // non-fatal
      });
  }, []);

  // Desktop shell initialization + theme load
  useEffect(() => {
    const cleanupShell = initDesktopShell();
    refreshStatus();
    getSettings()
      .then((cfg) => {
        setTheme(cfg.theme);
        applyTheme(cfg.theme);
      })
      .catch(() => applyTheme("light"));
    return cleanupShell;
  }, [refreshStatus]);

  const handleThemeChange = useCallback((next: ThemePreference) => {
    setTheme(next);
    applyTheme(next);
  }, []);

  const handleToggleTheme = useCallback(() => {
    const next: ThemePreference = theme === "dark" ? "light" : "dark";
    setTheme(next);
    applyTheme(next);
    getSettings()
      .then((s) => saveSettings({ ...s, theme: next }))
      .catch(() => {
        // non-fatal
      });
  }, [theme]);

  // Global keyboard shortcuts: Mod+1..6 view switching, Mod+, Settings (DK-01, DK-04)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!isPlatformMod(e)) return;
      if (e.key === ",") {
        e.preventDefault();
        setActiveView("settings");
        return;
      }
      const num = Number(e.key);
      if (num >= 1 && num <= 6) {
        e.preventDefault();
        setActiveView(VIEW_BY_INDEX[num - 1]);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  // Global Tauri events
  useEffect(() => {
    const unlisteners: Array<() => void> = [];

    onSyncProgress((ev) => {
      setLiveProgress(ev);
      const finished = ev.total > 0 && ev.completed >= ev.total;
      setSyncing(!finished);
      if (finished) {
        setRefreshToken((n) => n + 1);
        refreshStatus();
      }
    }).then((fn) => unlisteners.push(fn));

    onWikiEvolved((ev) => {
      setRefreshToken((n) => n + 1);
      refreshStatus();
      notify(`知识库已更新：${ev.summary} (${ev.commit_oid.slice(0, 7)})`);
    }).then((fn) => unlisteners.push(fn));

    onPiApprovalRequest((req) => {
      setApprovalReq(req);
    }).then((fn) => unlisteners.push(fn));

    onJobError((err) => {
      notify(`后台任务失败 [${err.job_kind}]：${err.message}`, true);
      setSyncing(false);
    }).then((fn) => unlisteners.push(fn));

    return () => {
      for (const fn of unlisteners) fn();
    };
  }, [notify, refreshStatus]);

  const handleTriggerSync = async () => {
    if (syncing) return;
    setSyncing(true);
    try {
      const res = await triggerDailySync({ force: true });
      setSyncing(false);
      setRefreshToken((n) => n + 1);
      refreshStatus();
      notify(
        `同步完成：拉取 ${res.fetched_total} 条，聚类 ${res.clustered_total} 条，入流 ${res.passed_jev} 条`
      );
    } catch (err) {
      setSyncing(false);
      notify(`每日同步失败：${String(err)}`, true);
    }
  };

  const handleAskPiWithFeed = useCallback((item: FeedItem) => {
    setChatSeedRef({ kind: "feed", id: item.id, title: item.title });
    setChatSeedPrompt(`结合我的个人知识库，对《${item.title}》做方法论深度拆解并检查与我既有立场的异同：`);
    setActiveView("chat");
  }, []);

  const handleAskPiWithWiki = useCallback((page: WikiPageDetail) => {
    setChatSeedRef({ kind: "wiki", id: page.id, title: page.title });
    setChatSeedPrompt(`围绕当前知识库页面《${page.title}》，请提出证伪检验与下一步值得深挖的问题：`);
    setActiveView("chat");
  }, []);

  const handleJumpToWiki = useCallback((wikiId: string) => {
    setWikiJumpId(wikiId);
    setActiveView("wiki");
  }, []);

  const handleTransferToStudio = useCallback((topic: string, wikiIds: string[]) => {
    setStudioSeedTopic(topic);
    setStudioSeedWikiIds(wikiIds);
    setActiveView("studio");
  }, []);

  const handleRespondApproval = async (requestId: string, approved: boolean) => {
    setApprovalReq(null);
    try {
      await piRespondApproval({ request_id: requestId, approved });
    } catch (err) {
      notify(`回复工具审批失败：${String(err)}`, true);
    }
  };

  return (
    <div className="flex h-full w-full overflow-hidden">
      <Sidebar
        activeView={activeView}
        onSelectView={setActiveView}
        status={status}
        theme={theme}
        onToggleTheme={handleToggleTheme}
      />

      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        <SyncStatusPill
          activeView={activeView}
          status={status}
          liveProgress={liveProgress}
          syncing={syncing}
          onTriggerSync={() => void handleTriggerSync()}
        />

        <main className="relative min-h-0 flex-1 overflow-hidden">
          {activeView === "feed" && (
            <FeedView
              onAskPiWithFeed={handleAskPiWithFeed}
              onNotify={notify}
              refreshToken={refreshToken}
            />
          )}
          {activeView === "wiki" && (
            <WikiView
              initialPageId={wikiJumpId}
              onAskPiWithWiki={handleAskPiWithWiki}
              onNotify={notify}
              refreshToken={refreshToken}
            />
          )}
          {activeView === "chat" && (
            <ChatView
              seedReference={chatSeedRef}
              seedPrompt={chatSeedPrompt}
              onConsumeSeed={() => {
                setChatSeedRef(null);
                setChatSeedPrompt(null);
              }}
              onJumpToWiki={handleJumpToWiki}
              onTransferToStudio={handleTransferToStudio}
              onNotify={notify}
            />
          )}
          {activeView === "studio" && (
            <StudioView
              seedTopic={studioSeedTopic}
              seedWikiIds={studioSeedWikiIds}
              onConsumeSeed={() => {
                setStudioSeedTopic(null);
                setStudioSeedWikiIds([]);
              }}
              onNotify={notify}
            />
          )}
          {activeView === "profile" && <ProfileView onNotify={notify} />}
          {activeView === "settings" && (
            <SettingsView onThemeChange={handleThemeChange} onNotify={notify} />
          )}

          {/* Selectable toast status / error notifications (DN-04) */}
          {toasts.length > 0 && (
            <div className="pointer-events-none fixed bottom-4 right-4 z-40 flex max-w-[400px] flex-col gap-1.5">
              {toasts.map((t) => (
                <div
                  key={t.id}
                  role={t.isError ? "alert" : "status"}
                  className="pointer-events-auto selectable flex items-start justify-between gap-2 rounded-[6px] border px-3 py-2 text-[12.5px] shadow-md"
                  style={{
                    backgroundColor: "var(--bg-surface)",
                    borderColor: t.isError ? "var(--danger)" : "var(--border-strong)",
                    color: t.isError ? "var(--danger)" : "var(--ink)",
                  }}
                >
                  <span>{t.message}</span>
                  <button
                    type="button"
                    onClick={() => setToasts((prev) => prev.filter((x) => x.id !== t.id))}
                    className="btn-ghost shrink-0 rounded p-0.5"
                    aria-label="关闭提示"
                  >
                    <X size={12} />
                  </button>
                </div>
              ))}
            </div>
          )}
        </main>
      </div>

      <ApprovalModal request={approvalReq} onRespond={(id, ok) => void handleRespondApproval(id, ok)} />
    </div>
  );
}

export default App;
