import { useEffect, useState } from "react";
import {
  BookOpen,
  Compass,
  HelpCircle,
  MessageSquareText,
  Moon,
  PanelLeftClose,
  PenTool,
  Rss,
  Search,
  Settings,
  Sun,
  UserCheck,
} from "lucide-react";
import { formatShortcut, isThemeDark, type ThemePreference } from "../lib/desktopShell";
import type { AppStatus, ViewId } from "../lib/types";

interface SidebarProps {
  activeView: ViewId;
  drafts: Partial<Record<ViewId, boolean>>;
  onSelectView: (view: ViewId) => void;
  status: AppStatus | null;
  theme: ThemePreference;
  onToggleTheme: () => void;
  onOpenChromeDiagnostics?: () => void;
  onOpenCommandPalette?: () => void;
  onOpenShortcuts?: () => void;
  onOpenCorpus?: () => void;
  onToggleCollapse?: () => void;
}

const NAV_ITEMS: Array<{
  id: ViewId;
  label: string;
  shortcut: string;
  icon: typeof Rss;
}> = [
  { id: "feed", label: "今日阅读流", shortcut: "Mod+1", icon: Rss },
  { id: "wiki", label: "个人知识库", shortcut: "Mod+2", icon: BookOpen },
  { id: "chat", label: "知识对话", shortcut: "Mod+3", icon: MessageSquareText },
  { id: "studio", label: "创作台", shortcut: "Mod+4", icon: PenTool },
  { id: "profile", label: "认知与兴趣", shortcut: "Mod+5", icon: UserCheck },
  { id: "settings", label: "采集与设置", shortcut: "Mod+,", icon: Settings },
];

export function Sidebar({
  activeView,
  drafts,
  onSelectView,
  status,
  theme,
  onToggleTheme,
  onOpenChromeDiagnostics,
  onOpenCommandPalette,
  onOpenShortcuts,
  onOpenCorpus,
  onToggleCollapse,
}: SidebarProps) {
  const [systemDark, setSystemDark] = useState(() =>
    typeof window !== "undefined" && window.matchMedia
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : false
  );
  useEffect(() => {
    if (theme !== "system" || typeof window === "undefined" || !window.matchMedia) return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    setSystemDark(mq.matches);
    const onChange = (e: MediaQueryListEvent) => setSystemDark(e.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, [theme]);
  const resolvedDark = isThemeDark(theme, systemDark);
  const engineConnected = Boolean(status?.diting_running || status?.chrome_bridge_connected);
  const bridgeDisconnected = status != null && !engineConnected;
  const unauthPlatforms = status?.chrome_unauthenticated_platforms ?? [];
  const cookieExpired = Boolean(engineConnected && unauthPlatforms.length > 0);
  const engineLabel = status?.diting_running
    ? "采集引擎就绪"
    : engineConnected
      ? "Chrome 已连接"
      : "采集引擎离线";
  const engineTooltip = status?.diting_running
    ? `内置采集引擎（Diting v${status.diting_version ?? "unknown"}）运行中 · Chrome 扩展${status.extension_connected ? "已连接" : "未连接（按需回退）"}`
    : engineConnected
      ? "Chrome 扩展桥已连接"
      : "浏览器采集引擎离线，点击前往采集配置诊断";

  return (
    <aside
      className="chrome flex h-full shrink-0 flex-col border-r"
      style={{
        width: "var(--sidebar-w)",
        backgroundColor: "var(--bg-sidebar)",
        borderColor: "var(--border)",
      }}
    >
      {/* Top macOS traffic-light safe drag region (WC-02, WC-04, WC-05) */}
      <div
        data-tauri-drag-region
        className="titlebar-mac-gutter flex shrink-0 items-center justify-between border-b pr-3"
        style={{
          height: "var(--titlebar-h)",
          borderColor: "var(--border)",
        }}
      >
        <div
          data-tauri-drag-region
          className="flex items-center gap-1.5 text-[14px] font-semibold tracking-tight"
          style={{ color: "var(--ink)" }}
        >
          <Compass size={15} style={{ color: "var(--accent)" }} />
          <span data-tauri-drag-region>IdeaDig</span>
        </div>
        {onToggleCollapse && (
          <button
            type="button"
            onClick={onToggleCollapse}
            title={`收起侧边栏 (${formatShortcut("Mod+\\")})`}
            aria-label="收起侧边栏"
            className="btn-base btn-ghost btn-sm px-1"
          >
            <PanelLeftClose size={13} />
          </button>
        )}
      </div>

      {/* Global quick-jump / command palette trigger */}
      {onOpenCommandPalette && (
        <div className="shrink-0 px-2 pt-2">
          <button
            type="button"
            onClick={onOpenCommandPalette}
            title={`快速跳转工作区、设置或检索内容 (${formatShortcut("Mod+K")})`}
            className="flex w-full items-center justify-between gap-2 rounded-[5px] border px-2 py-1 text-[12px] transition-colors hover:bg-[var(--bg-hover)]"
            style={{
              height: "28px",
              borderColor: "var(--border-strong)",
              backgroundColor: "var(--bg-surface)",
              color: "var(--ink-muted)",
            }}
          >
            <span className="flex min-w-0 items-center gap-1.5">
              <Search size={12} className="shrink-0" />
              <span className="truncate">快速跳转 / 检索</span>
            </span>
            <kbd className="kbd-hint shrink-0">{formatShortcut("Mod+K")}</kbd>
          </button>
        </div>
      )}

      {/* Primary navigation */}
      <nav
        aria-label="主工作区导航"
        className="scroll-region flex-1 space-y-0.5 px-2 py-2"
      >
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const selected = activeView === item.id;
          const unreadBadge =
            item.id === "feed" && status && status.unread_feed_count > 0
              ? status.unread_feed_count
              : null;

          return (
            <button
              key={item.id}
              type="button"
              aria-current={selected ? "page" : undefined}
              onClick={() => onSelectView(item.id)}
              className="list-row flex w-full items-center justify-between rounded-[5px] px-2.5 text-left"
              style={{
                height: "30px",
                color: selected ? "var(--ink)" : "var(--ink-secondary)",
                fontWeight: selected ? 600 : 400,
              }}
            >
              <span className="flex min-w-0 items-center gap-2">
                <Icon
                  size={14}
                  style={{
                    color: selected ? "var(--accent)" : "var(--ink-muted)",
                    flexShrink: 0,
                  }}
                />
                <span className="truncate">{item.label}</span>
              </span>
              <span className="flex shrink-0 items-center gap-1.5">
                {drafts[item.id] && (
                  <span className="size-1.5 rounded-full bg-[var(--accent)]" title="有未保存的内容或正在生成">
                    <span className="sr-only">有未保存的内容或正在生成</span>
                  </span>
                )}
                {unreadBadge !== null && (
                  <span
                    title={`全日期累计未读推荐 ${unreadBadge} 篇`}
                    className="tabular-nums rounded px-1.5 py-0.5 text-[11px] font-medium"
                    style={{
                      backgroundColor: selected
                        ? "var(--accent)"
                        : "var(--bg-subtle)",
                      color: selected ? "var(--accent-fg)" : "var(--ink-secondary)",
                    }}
                  >
                    {unreadBadge}
                  </span>
                )}
                <kbd className="kbd-hint">{formatShortcut(item.shortcut)}</kbd>
              </span>
            </button>
          );
        })}
      </nav>

      {/* Bottom compact vault status & theme toggle */}
      <div
        className="shrink-0 border-t px-3 py-2.5 text-[12px]"
        style={{
          borderColor: "var(--border)",
          color: "var(--ink-muted)",
        }}
      >
        <div className="mb-2 flex items-center justify-between tabular-nums">
          <button
            type="button"
            onClick={onOpenCorpus}
            title="前往个人语料与存储目录配置"
            className="rounded px-1 py-0.5 transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--ink)]"
          >
            语料 {status?.corpus_count ?? 0}
          </button>
          <button
            type="button"
            onClick={() => onSelectView("wiki")}
            title="前往个人知识库"
            className="rounded px-1 py-0.5 transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--ink)]"
          >
            知识页 {status?.wiki_page_count ?? 0}
          </button>
        </div>
        <div className="flex items-center justify-between gap-1.5">
          {bridgeDisconnected || cookieExpired ? (
            <button
              type="button"
              onClick={onOpenChromeDiagnostics}
              title={
                bridgeDisconnected
                  ? engineTooltip
                  : `登录态失效：${unauthPlatforms.join(" / ")}（点击前往采集配置诊断）`
              }
              className="flex min-w-0 items-center gap-1.5 truncate text-[11px] font-medium"
              style={{
                border: "1px solid var(--danger)",
                backgroundColor: "color-mix(in srgb, var(--danger) 10%, transparent)",
                color: "var(--danger)",
                borderRadius: "5px",
                padding: "3px 7px",
              }}
            >
              <span
                className="inline-block h-1.5 w-1.5 shrink-0 rounded-full"
                style={{ backgroundColor: "var(--danger)" }}
              />
              <span className="truncate">
                {bridgeDisconnected
                  ? "浏览器引擎离线"
                  : `社媒未登录 (${unauthPlatforms.length})`}
              </span>
            </button>
          ) : (
            <span
              className="flex min-w-0 items-center gap-1.5 truncate text-[11px]"
              title={engineTooltip}
            >
              <span
                className="inline-block h-1.5 w-1.5 shrink-0 rounded-full"
                style={{
                  backgroundColor: engineConnected
                    ? "var(--success)"
                    : "var(--ink-muted)",
                }}
              />
              <span className="truncate">{engineLabel}</span>
            </span>
          )}
          <div className="flex shrink-0 items-center gap-0.5">
            {onOpenShortcuts && (
              <button
                type="button"
                onClick={onOpenShortcuts}
                title="键盘快捷键一览 (?)"
                className="btn-base btn-ghost btn-sm px-1.5"
                aria-label="键盘快捷键一览"
              >
                <HelpCircle size={13} />
              </button>
            )}
            <button
              type="button"
              onClick={onToggleTheme}
              title="切换浅色/深色外观"
              className="btn-base btn-ghost btn-sm px-1.5"
              aria-label="切换浅色或深色主题"
            >
              {resolvedDark ? <Sun size={13} /> : <Moon size={13} />}
            </button>
          </div>
        </div>
      </div>
    </aside>
  );
}
