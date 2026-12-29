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
import { useI18n, type TranslationKey } from "../i18n";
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
  labelKey: TranslationKey;
  shortcut: string;
  icon: typeof Rss;
}> = [
  { id: "feed", labelKey: "shell.menu.navFeed", shortcut: "Mod+1", icon: Rss },
  { id: "wiki", labelKey: "shell.menu.navWiki", shortcut: "Mod+2", icon: BookOpen },
  { id: "chat", labelKey: "shell.menu.navChat", shortcut: "Mod+3", icon: MessageSquareText },
  { id: "studio", labelKey: "shell.menu.navStudio", shortcut: "Mod+4", icon: PenTool },
  { id: "profile", labelKey: "shell.menu.navProfile", shortcut: "Mod+5", icon: UserCheck },
  { id: "settings", labelKey: "chrome.sidebar.navSettings", shortcut: "Mod+,", icon: Settings },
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
  const { t } = useI18n();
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
    ? t("chrome.sidebar.engineReady")
    : engineConnected
      ? t("chrome.sidebar.chromeConnected")
      : t("chrome.sidebar.engineOffline");
  const engineTooltip = status?.diting_running
    ? t("chrome.sidebar.tooltipDitingRunning", {
        version: status.diting_version ?? "unknown",
        extensionState: status.extension_connected
          ? t("chrome.sidebar.extensionConnected")
          : t("chrome.sidebar.extensionFallback"),
      })
    : engineConnected
      ? t("chrome.sidebar.tooltipChromeConnected")
      : t("chrome.sidebar.tooltipEngineOffline");
  const collapseTooltip = t("chrome.sidebar.collapseTooltip", {
    shortcut: formatShortcut("Mod+\\"),
  });
  const quickJumpLabel = t("chrome.sidebar.quickJump");
  const quickJumpTooltip = t("chrome.sidebar.quickJumpTooltip", {
    shortcut: formatShortcut("Mod+K"),
  });
  const cookieExpiredTooltip = t("chrome.sidebar.cookieExpiredTooltip", {
    platforms: unauthPlatforms.join(" / "),
  });
  const statusButtonLabel = bridgeDisconnected
    ? t("chrome.sidebar.browserOfflineShort")
    : t("chrome.sidebar.socialUnauthShort", { count: unauthPlatforms.length });
  const statusButtonTooltip = bridgeDisconnected ? engineTooltip : cookieExpiredTooltip;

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
            title={collapseTooltip}
            aria-label={t("chrome.sidebar.collapse")}
            className="btn-base btn-ghost btn-sm shrink-0 px-1"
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
            title={quickJumpTooltip}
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
              <span className="truncate" title={quickJumpTooltip}>
                {quickJumpLabel}
              </span>
            </span>
            <kbd className="kbd-hint shrink-0">{formatShortcut("Mod+K")}</kbd>
          </button>
        </div>
      )}

      {/* Primary navigation */}
      <nav
        aria-label={t("chrome.sidebar.navAria")}
        className="scroll-region flex-1 space-y-0.5 px-2 py-2"
      >
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const label = t(item.labelKey);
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
              className="list-row flex w-full items-center justify-between gap-1.5 rounded-[5px] px-2.5 text-left"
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
                <span className="truncate" title={label}>
                  {label}
                </span>
              </span>
              <span className="flex shrink-0 items-center gap-1.5">
                {drafts[item.id] && (
                  <span
                    className="size-1.5 rounded-full bg-[var(--accent)]"
                    title={t("chrome.sidebar.unsavedOrGenerating")}
                  >
                    <span className="sr-only">{t("chrome.sidebar.unsavedOrGenerating")}</span>
                  </span>
                )}
                {unreadBadge !== null && (
                  <span
                    title={t("chrome.sidebar.unreadBadgeTooltip", { count: unreadBadge })}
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
        <div className="mb-2 flex items-center justify-between gap-2 tabular-nums">
          <button
            type="button"
            onClick={onOpenCorpus}
            title={t("chrome.sidebar.corpusTooltip")}
            className="min-w-0 truncate rounded px-1 py-0.5 transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--ink)]"
          >
            {t("chrome.sidebar.corpusLabel", { count: status?.corpus_count ?? 0 })}
          </button>
          <button
            type="button"
            onClick={() => onSelectView("wiki")}
            title={t("chrome.sidebar.wikiTooltip")}
            className="min-w-0 truncate rounded px-1 py-0.5 transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--ink)]"
          >
            {t("chrome.sidebar.wikiLabel", { count: status?.wiki_page_count ?? 0 })}
          </button>
        </div>
        <div className="flex items-center justify-between gap-1.5">
          {bridgeDisconnected || cookieExpired ? (
            <button
              type="button"
              onClick={onOpenChromeDiagnostics}
              title={statusButtonTooltip}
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
              <span className="truncate" title={statusButtonTooltip}>
                {statusButtonLabel}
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
              <span className="truncate" title={engineTooltip}>
                {engineLabel}
              </span>
            </span>
          )}
          <div className="flex shrink-0 items-center gap-0.5">
            {onOpenShortcuts && (
              <button
                type="button"
                onClick={onOpenShortcuts}
                title={t("chrome.sidebar.shortcutsTooltip")}
                className="btn-base btn-ghost btn-sm px-1.5"
                aria-label={t("shell.menu.openShortcuts")}
              >
                <HelpCircle size={13} />
              </button>
            )}
            <button
              type="button"
              onClick={onToggleTheme}
              title={t("chrome.sidebar.toggleThemeTooltip")}
              className="btn-base btn-ghost btn-sm px-1.5"
              aria-label={t("chrome.sidebar.toggleThemeAria")}
            >
              {resolvedDark ? <Sun size={13} /> : <Moon size={13} />}
            </button>
          </div>
        </div>
      </div>
    </aside>
  );
}
