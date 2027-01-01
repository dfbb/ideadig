import { useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  BookOpen,
  Compass,
  Cpu,
  FolderOpen,
  HelpCircle,
  MessageSquareText,
  Moon,
  PenTool,
  RefreshCw,
  Rss,
  Search,
  Settings,
  Sliders,
  Sparkles,
  UserCheck,
} from "lucide-react";
import { useI18n, type TranslationKey } from "../i18n";
import { formatShortcut } from "../lib/desktopShell";
import { listFeed, wikiSearch } from "../lib/ipc";
import type { FeedItem, ViewId, WikiSearchHit } from "../lib/types";
import type { SettingsSection } from "../views/settings/settingsState";
import { Modal } from "./Modal";

export interface CommandPaletteProps {
  open: boolean;
  feedDate: string;
  onClose: () => void;
  onSelectView: (view: ViewId) => void;
  onJumpSettings: (section: SettingsSection) => void;
  onJumpWikiPage: (pageId: string) => void;
  onJumpFeedItem: (item: FeedItem) => void;
  onTriggerSync: () => void;
  onTriggerRssSync: () => void;
  onTriggerActiveSearch: () => void;
  onTriggerBookmarkSync: () => void;
  onToggleTheme: () => void;
  onToggleSidebar?: () => void;
  onOpenShortcuts: () => void;
  onNewChat: () => void;
  onNewStudio: () => void;
}

type PaletteGroup = "navigation" | "actions" | "settings" | "wiki" | "feed";

const GROUP_LABEL_KEYS: Record<PaletteGroup, TranslationKey> = {
  navigation: "chrome.palette.group.navigation",
  actions: "chrome.palette.group.actions",
  settings: "chrome.palette.group.settings",
  wiki: "chrome.palette.group.wiki",
  feed: "chrome.palette.group.feed",
};

interface PaletteEntry {
  id: string;
  group: PaletteGroup;
  title: string;
  subtitle?: string;
  keywords?: string;
  shortcut?: string;
  icon: typeof Search;
  run: () => void;
}

export function CommandPalette({
  open,
  feedDate,
  onClose,
  onSelectView,
  onJumpSettings,
  onJumpWikiPage,
  onJumpFeedItem,
  onTriggerSync,
  onTriggerRssSync,
  onTriggerActiveSearch,
  onTriggerBookmarkSync,
  onToggleTheme,
  onToggleSidebar,
  onOpenShortcuts,
  onNewChat,
  onNewStudio,
}: CommandPaletteProps) {
  const { t } = useI18n();
  const [query, setQuery] = useState("");
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [wikiHits, setWikiHits] = useState<WikiSearchHit[]>([]);
  const [feedHits, setFeedHits] = useState<FeedItem[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const itemRefs = useRef<Array<HTMLButtonElement | null>>([]);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    setSelectedIndex(0);
    setWikiHits([]);
    setFeedHits([]);
    setSearchError(null);
    const timer = window.setTimeout(() => inputRef.current?.focus(), 0);
    return () => window.clearTimeout(timer);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const trimmed = query.trim();
    if (trimmed.length < 2) {
      setWikiHits([]);
      setFeedHits([]);
      setSearching(false);
      setSearchError(null);
      return;
    }
    let cancelled = false;
    setSearching(true);
    setSearchError(null);
    const timer = window.setTimeout(() => {
      let failed = false;
      Promise.all([
        wikiSearch({ query: trimmed, limit: 5 }).catch(() => {
          failed = true;
          return [] as WikiSearchHit[];
        }),
        listFeed({ tab: "recommended", date: feedDate, query: trimmed, limit: 5 }).catch(() => {
          failed = true;
          return [] as FeedItem[];
        }),
        listFeed({ tab: "all", date: feedDate, query: trimmed, limit: 5 }).catch(() => [] as FeedItem[]),
      ]).then(([wikis, recFeeds, allFeeds]) => {
        if (cancelled) return;
        const mergedFeeds: FeedItem[] = [];
        const seenIds = new Set<string>();
        for (const item of [...recFeeds, ...allFeeds]) {
          if (seenIds.has(item.id)) continue;
          seenIds.add(item.id);
          mergedFeeds.push(item);
          if (mergedFeeds.length >= 6) break;
        }
        setWikiHits(wikis);
        setFeedHits(mergedFeeds);
        setSearchError(
          failed && wikis.length === 0 && mergedFeeds.length === 0
            ? t("chrome.palette.searchError")
            : null
        );
        setSearching(false);
      });
    }, 150);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [open, query, feedDate, t]);

  const staticEntries = useMemo<PaletteEntry[]>(
    () => [
      // Primary workspaces
      {
        id: "nav-feed",
        group: "navigation",
        title: t("shell.menu.navFeed"),
        subtitle: t("chrome.palette.nav.feed.subtitle"),
        keywords: t("chrome.palette.nav.feed.keywords"),
        shortcut: "Mod+1",
        icon: Rss,
        run: () => onSelectView("feed"),
      },
      {
        id: "nav-wiki",
        group: "navigation",
        title: t("shell.menu.navWiki"),
        subtitle: t("chrome.palette.nav.wiki.subtitle"),
        keywords: t("chrome.palette.nav.wiki.keywords"),
        shortcut: "Mod+2",
        icon: BookOpen,
        run: () => onSelectView("wiki"),
      },
      {
        id: "nav-chat",
        group: "navigation",
        title: t("shell.menu.navChat"),
        subtitle: t("chrome.palette.nav.chat.subtitle"),
        keywords: t("chrome.palette.nav.chat.keywords"),
        shortcut: "Mod+3",
        icon: MessageSquareText,
        run: () => onSelectView("chat"),
      },
      {
        id: "nav-studio",
        group: "navigation",
        title: t("shell.menu.navStudio"),
        subtitle: t("chrome.palette.nav.studio.subtitle"),
        keywords: t("chrome.palette.nav.studio.keywords"),
        shortcut: "Mod+4",
        icon: PenTool,
        run: () => onSelectView("studio"),
      },
      {
        id: "nav-profile",
        group: "navigation",
        title: t("shell.menu.navProfile"),
        subtitle: t("chrome.palette.nav.profile.subtitle"),
        keywords: t("chrome.palette.nav.profile.keywords"),
        shortcut: "Mod+5",
        icon: UserCheck,
        run: () => onSelectView("profile"),
      },
      {
        id: "nav-settings",
        group: "navigation",
        title: t("chrome.sidebar.navSettings"),
        subtitle: t("chrome.palette.nav.settings.subtitle"),
        keywords: t("chrome.palette.nav.settings.keywords"),
        shortcut: "Mod+,",
        icon: Settings,
        run: () => onSelectView("settings"),
      },
      // Quick actions
      {
        id: "act-sync-all",
        group: "actions",
        title: t("chrome.palette.act.syncAll.title"),
        subtitle: t("chrome.palette.act.syncAll.subtitle"),
        keywords: t("chrome.palette.act.syncAll.keywords"),
        icon: RefreshCw,
        run: onTriggerSync,
      },
      {
        id: "act-sync-rss",
        group: "actions",
        title: t("chrome.palette.act.syncRss.title"),
        subtitle: t("chrome.palette.act.syncRss.subtitle"),
        keywords: t("chrome.palette.act.syncRss.keywords"),
        icon: Rss,
        run: onTriggerRssSync,
      },
      {
        id: "act-active-search",
        group: "actions",
        title: t("chrome.palette.act.activeSearch.title"),
        subtitle: t("chrome.palette.act.activeSearch.subtitle"),
        keywords: t("chrome.palette.act.activeSearch.keywords"),
        icon: Compass,
        run: onTriggerActiveSearch,
      },
      {
        id: "act-bookmarks",
        group: "actions",
        title: t("chrome.palette.act.bookmarks.title"),
        subtitle: t("chrome.palette.act.bookmarks.subtitle"),
        keywords: t("chrome.palette.act.bookmarks.keywords"),
        icon: Sparkles,
        run: onTriggerBookmarkSync,
      },
      {
        id: "act-new-chat",
        group: "actions",
        title: t("chrome.palette.act.newChat.title"),
        subtitle: t("chrome.palette.act.newChat.subtitle"),
        keywords: t("chrome.palette.act.newChat.keywords"),
        icon: MessageSquareText,
        run: onNewChat,
      },
      {
        id: "act-new-studio",
        group: "actions",
        title: t("chrome.palette.act.newStudio.title"),
        subtitle: t("chrome.palette.act.newStudio.subtitle"),
        keywords: t("chrome.palette.act.newStudio.keywords"),
        icon: PenTool,
        run: onNewStudio,
      },
      {
        id: "act-theme",
        group: "actions",
        title: t("chrome.palette.act.theme.title"),
        subtitle: t("chrome.palette.act.theme.subtitle"),
        keywords: t("chrome.palette.act.theme.keywords"),
        icon: Moon,
        run: onToggleTheme,
      },
      ...(onToggleSidebar
        ? [
            {
              id: "act-sidebar",
              group: "actions" as const,
              title: t("shell.menu.toggleSidebar"),
              subtitle: t("chrome.palette.act.sidebar.subtitle"),
              keywords: t("chrome.palette.act.sidebar.keywords"),
              shortcut: "Mod+\\",
              icon: Sliders,
              run: onToggleSidebar,
            },
          ]
        : []),
      {
        id: "act-shortcuts",
        group: "actions",
        title: t("chrome.palette.act.shortcuts.title"),
        subtitle: t("chrome.palette.act.shortcuts.subtitle"),
        keywords: t("chrome.palette.act.shortcuts.keywords"),
        shortcut: "?",
        icon: HelpCircle,
        run: onOpenShortcuts,
      },
      // Direct settings jumps
      {
        id: "set-rss",
        group: "settings",
        title: t("chrome.palette.set.rss.title"),
        subtitle: t("chrome.palette.set.rss.subtitle"),
        keywords: t("chrome.palette.set.rss.keywords"),
        icon: Rss,
        run: () => onJumpSettings("rss"),
      },
      {
        id: "set-sources",
        group: "settings",
        title: t("chrome.palette.set.sources.title"),
        subtitle: t("chrome.palette.set.sources.subtitle"),
        keywords: t("chrome.palette.set.sources.keywords"),
        icon: Search,
        run: () => onJumpSettings("sources"),
      },
      {
        id: "set-progress",
        group: "settings",
        title: t("chrome.palette.set.progress.title"),
        subtitle: t("chrome.palette.set.progress.subtitle"),
        keywords: t("chrome.palette.set.progress.keywords"),
        icon: Activity,
        run: () => onJumpSettings("progress"),
      },
      {
        id: "set-schedule",
        group: "settings",
        title: t("chrome.palette.set.schedule.title"),
        subtitle: t("chrome.palette.set.schedule.subtitle"),
        keywords: t("chrome.palette.set.schedule.keywords"),
        icon: Activity,
        run: () => onJumpSettings("schedule"),
      },
      {
        id: "set-models",
        group: "settings",
        title: t("chrome.palette.set.models.title"),
        subtitle: t("chrome.palette.set.models.subtitle"),
        keywords: t("chrome.palette.set.models.keywords"),
        icon: Cpu,
        run: () => onJumpSettings("models"),
      },
      {
        id: "set-profiles",
        group: "settings",
        title: t("chrome.palette.set.profiles.title"),
        subtitle: t("chrome.palette.set.profiles.subtitle"),
        keywords: t("chrome.palette.set.profiles.keywords"),
        icon: Sliders,
        run: () => onJumpSettings("content_profiles"),
      },
      {
        id: "set-recommendation",
        group: "settings",
        title: t("chrome.palette.set.recommendation.title"),
        subtitle: t("chrome.palette.set.recommendation.subtitle"),
        keywords: t("chrome.palette.set.recommendation.keywords"),
        icon: Sparkles,
        run: () => onJumpSettings("recommendation"),
      },
      {
        id: "set-corpus",
        group: "settings",
        title: t("chrome.palette.set.corpus.title"),
        subtitle: t("chrome.palette.set.corpus.subtitle"),
        keywords: t("chrome.palette.set.corpus.keywords"),
        icon: FolderOpen,
        run: () => onJumpSettings("corpus"),
      },
      {
        id: "set-appearance",
        group: "settings",
        title: t("chrome.palette.set.appearance.title"),
        subtitle: t("chrome.palette.set.appearance.subtitle"),
        keywords: t("chrome.palette.set.appearance.keywords"),
        icon: Moon,
        run: () => onJumpSettings("appearance"),
      },
    ],
    [
      t,
      onSelectView,
      onJumpSettings,
      onTriggerSync,
      onTriggerRssSync,
      onTriggerActiveSearch,
      onTriggerBookmarkSync,
      onToggleTheme,
      onToggleSidebar,
      onOpenShortcuts,
      onNewChat,
      onNewStudio,
    ]
  );

  const entries = useMemo<PaletteEntry[]>(() => {
    const q = query.trim().toLowerCase();
    const filteredStatic = q
      ? staticEntries.filter((entry) => {
          const groupLabel = t(GROUP_LABEL_KEYS[entry.group]);
          const haystack = `${entry.title} ${entry.subtitle ?? ""} ${entry.keywords ?? ""} ${groupLabel}`.toLowerCase();
          return q.split(/\s+/).every((part) => haystack.includes(part));
        })
      : staticEntries;

    const cleanSnippet = (raw: string | null | undefined, fallback: string) => {
      if (!raw) return fallback;
      const cleaned = raw
        .replace(/<\/?[^>]+>/g, "")
        .replace(/^#+\s*/gm, "")
        .replace(/\[(?:FACT|EXT_VIEW|STANCE|INFER|AI_INFERENCE|S\d+)\]/g, "")
        .replace(/\*\*([^*]+)\*\*/g, "$1")
        .replace(/\s+/g, " ")
        .trim();
      return cleaned || fallback;
    };

    const dynamicWiki: PaletteEntry[] = wikiHits.map((hit) => ({
      id: `wiki-${hit.id}`,
      group: "wiki",
      title: hit.title,
      subtitle: cleanSnippet(hit.snippet, hit.path),
      icon: BookOpen,
      run: () => onJumpWikiPage(hit.id),
    }));

    const dynamicFeed: PaletteEntry[] = feedHits.map((item) => ({
      id: `feed-${item.id}`,
      group: "feed",
      title: item.translated_title || item.title,
      subtitle: item.source_title || item.platform,
      icon: Rss,
      run: () => onJumpFeedItem(item),
    }));

    return [...filteredStatic, ...dynamicWiki, ...dynamicFeed];
  }, [query, staticEntries, wikiHits, feedHits, onJumpWikiPage, onJumpFeedItem, t]);

  useEffect(() => {
    setSelectedIndex((prev) => {
      if (entries.length === 0) return 0;
      return Math.min(prev, entries.length - 1);
    });
  }, [entries.length]);

  useEffect(() => {
    itemRefs.current[selectedIndex]?.scrollIntoView({ block: "nearest" });
  }, [selectedIndex]);

  if (!open) return null;

  const execute = (entry: PaletteEntry | undefined) => {
    if (!entry) return;
    onClose();
    entry.run();
  };

  let lastGroup: string | null = null;

  return (
    <Modal labelledBy="command-palette-title" onDismiss={onClose} dismissOnBackdrop>
      <div
        className="w-full max-w-[580px] overflow-hidden rounded-[8px] border shadow-xl"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-strong)",
        }}
      >
        <h2 id="command-palette-title" className="sr-only">
          {t("chrome.palette.modalTitle")}
        </h2>
        <div
          className="flex items-center gap-2 border-b px-3.5 py-2.5"
          style={{ borderColor: "var(--border)" }}
        >
          <Search size={15} style={{ color: "var(--ink-muted)", flexShrink: 0 }} />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setSelectedIndex(0);
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === "ArrowDown") {
                e.preventDefault();
                if (entries.length > 0) setSelectedIndex((i) => (i + 1) % entries.length);
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                if (entries.length > 0) {
                  setSelectedIndex((i) => (i - 1 + entries.length) % entries.length);
                }
              } else if (e.key === "Enter") {
                e.preventDefault();
                execute(entries[selectedIndex]);
              }
            }}
            placeholder={t("chrome.palette.inputPlaceholder")}
            aria-label={t("chrome.palette.inputAria")}
            spellCheck={false}
            autoComplete="off"
            className="min-w-0 w-full bg-transparent text-[13.5px] outline-none"
            style={{ color: "var(--ink)" }}
          />
          {searching && (
            <span className="shrink-0 text-[11px]" style={{ color: "var(--ink-muted)" }}>
              {t("chrome.palette.searching")}
            </span>
          )}
          {!searching && searchError && (
            <span className="shrink-0 text-[11px]" style={{ color: "var(--warning)" }}>
              {searchError}
            </span>
          )}
        </div>

        <div
          role="listbox"
          aria-label={t("chrome.palette.resultsAria")}
          className="scroll-region max-h-[358px] px-1.5 pb-2.5 pt-1"
        >
          {entries.length === 0 ? (
            <div
              className="px-4 py-8 text-center text-[12.5px]"
              style={{ color: "var(--ink-muted)" }}
            >
              {t("chrome.palette.empty", { query })}
            </div>
          ) : (
            entries.map((entry, idx) => {
              const Icon = entry.icon;
              const selected = idx === selectedIndex;
              const showGroupHeader = entry.group !== lastGroup;
              lastGroup = entry.group;
              return (
                <div key={entry.id}>
                  {showGroupHeader && (
                    <div
                      className="px-2.5 pb-1 pt-2 text-[10.5px] font-semibold uppercase tracking-wide"
                      style={{ color: "var(--ink-muted)" }}
                    >
                      {t(GROUP_LABEL_KEYS[entry.group])}
                    </div>
                  )}
                  <button
                    ref={(el) => {
                      itemRefs.current[idx] = el;
                    }}
                    type="button"
                    role="option"
                    aria-selected={selected}
                    onMouseEnter={() => setSelectedIndex(idx)}
                    onClick={() => execute(entry)}
                    className="flex w-full items-center justify-between gap-3 rounded-[5px] px-2.5 py-1.5 text-left transition-colors"
                    style={{
                      backgroundColor: selected ? "var(--bg-selected)" : "transparent",
                      color: "var(--ink)",
                    }}
                  >
                    <span className="flex min-w-0 items-center gap-2.5">
                      <Icon
                        size={14}
                        style={{
                          color: selected ? "var(--accent)" : "var(--ink-muted)",
                          flexShrink: 0,
                        }}
                      />
                      <span className="min-w-0">
                        <span
                          className="block truncate text-[13px] font-medium"
                          title={entry.title}
                        >
                          {entry.title}
                        </span>
                        {entry.subtitle && (
                          <span
                            className="block truncate text-[11.5px]"
                            title={entry.subtitle}
                            style={{ color: "var(--ink-muted)" }}
                          >
                            {entry.subtitle}
                          </span>
                        )}
                      </span>
                    </span>
                    {entry.shortcut && (
                      <kbd className="kbd-hint shrink-0">
                        {entry.shortcut === "?" ? "?" : formatShortcut(entry.shortcut)}
                      </kbd>
                    )}
                  </button>
                </div>
              );
            })
          )}
        </div>

        <div
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-0.5 border-t px-3.5 py-1.5 text-[11px]"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
            color: "var(--ink-muted)",
          }}
        >
          <span>{t("chrome.palette.footerKeys")}</span>
          <span>{t("chrome.palette.footerHint")}</span>
        </div>
      </div>
    </Modal>
  );
}
