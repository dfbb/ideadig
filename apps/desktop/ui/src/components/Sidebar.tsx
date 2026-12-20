import {
  BookOpen,
  Compass,
  MessageSquareText,
  Moon,
  PenTool,
  Rss,
  Settings,
  Sun,
  UserCheck,
} from "lucide-react";
import { formatShortcut, type ThemePreference } from "../lib/desktopShell";
import type { AppStatus, ViewId } from "../lib/types";

interface SidebarProps {
  activeView: ViewId;
  onSelectView: (view: ViewId) => void;
  status: AppStatus | null;
  theme: ThemePreference;
  onToggleTheme: () => void;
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
  { id: "settings", label: "采集与设置", shortcut: "Mod+6", icon: Settings },
];

export function Sidebar({
  activeView,
  onSelectView,
  status,
  theme,
  onToggleTheme,
}: SidebarProps) {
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
          className="flex items-center gap-1.5 font-semibold tracking-tight"
          style={{ fontSize: "14px", color: "var(--ink)" }}
        >
          <Compass size={15} style={{ color: "var(--accent)" }} />
          <span data-tauri-drag-region>IdeaDig</span>
        </div>
      </div>

      {/* Primary navigation */}
      <nav
        aria-label="主工作区导航"
        className="scroll-region flex-1 space-y-0.5 px-2 py-2.5"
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
              role="tab"
              aria-selected={selected}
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
                {unreadBadge !== null && (
                  <span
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
          <span>语料 {status?.corpus_count ?? 0}</span>
          <span>Wiki {status?.wiki_page_count ?? 0}</span>
        </div>
        <div className="flex items-center justify-between">
          <span className="flex min-w-0 items-center gap-1.5 truncate text-[11px]">
            <span
              className="inline-block h-1.5 w-1.5 shrink-0 rounded-full"
              style={{
                backgroundColor: status?.chrome_bridge_connected
                  ? "var(--success)"
                  : "var(--ink-muted)",
              }}
            />
            <span className="truncate">
              {status?.chrome_bridge_connected ? "Chrome 19825 已连接" : "Chrome 桥未连接"}
            </span>
          </span>
          <button
            type="button"
            onClick={onToggleTheme}
            title="切换浅色/深色外观"
            className="btn-base btn-ghost btn-sm px-1.5"
            aria-label="切换浅色或深色主题"
          >
            {theme === "dark" ? <Sun size={13} /> : <Moon size={13} />}
          </button>
        </div>
      </div>
    </aside>
  );
}
