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

interface PaletteEntry {
  id: string;
  group: "导航" | "常用操作" | "设置直达" | "知识库" | "阅读流";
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
        setSearchError(failed && wikis.length === 0 && mergedFeeds.length === 0 ? "部分检索源暂不可用" : null);
        setSearching(false);
      });
    }, 150);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [open, query, feedDate]);

  const staticEntries = useMemo<PaletteEntry[]>(
    () => [
      // Primary workspaces
      {
        id: "nav-feed",
        group: "导航",
        title: "今日阅读流",
        subtitle: "查看 AI 精选推荐、全部 RSS、主动搜索与外部收藏",
        keywords: "feed rss read 阅读 推荐 信息流",
        shortcut: "Mod+1",
        icon: Rss,
        run: () => onSelectView("feed"),
      },
      {
        id: "nav-wiki",
        group: "导航",
        title: "个人知识库",
        subtitle: "浏览四层认知 Wiki、概念图谱与修订历史",
        keywords: "wiki knowledge 知识库 图谱 主张",
        shortcut: "Mod+2",
        icon: BookOpen,
        run: () => onSelectView("wiki"),
      },
      {
        id: "nav-chat",
        group: "导航",
        title: "知识对话",
        subtitle: "基于个人知识库与文章深度追问、方法论分析",
        keywords: "chat pi ai 对话 提问 问答",
        shortcut: "Mod+3",
        icon: MessageSquareText,
        run: () => onSelectView("chat"),
      },
      {
        id: "nav-studio",
        group: "导航",
        title: "创作台",
        subtitle: "基于知识库证据生成深度文章、研报或 PPT 演示",
        keywords: "studio write doc ppt 创作 写作 演示",
        shortcut: "Mod+4",
        icon: PenTool,
        run: () => onSelectView("studio"),
      },
      {
        id: "nav-profile",
        group: "导航",
        title: "认知与兴趣",
        subtitle: "管理兴趣方向关键词、个人立场与思维方法论",
        keywords: "profile interest stance methodology 认知 兴趣 立场 方法论",
        shortcut: "Mod+5",
        icon: UserCheck,
        run: () => onSelectView("profile"),
      },
      {
        id: "nav-settings",
        group: "导航",
        title: "采集与设置",
        subtitle: "信息源、AI 模型、内容分类、推荐策略与外观",
        keywords: "settings config 设置 配置",
        shortcut: "Mod+,",
        icon: Settings,
        run: () => onSelectView("settings"),
      },
      // Quick actions
      {
        id: "act-sync-all",
        group: "常用操作",
        title: "立即全面同步",
        subtitle: "并行启动 RSS、6 平台主动搜索与外部收藏抓取",
        keywords: "sync fetch refresh 同步 抓取 刷新",
        icon: RefreshCw,
        run: onTriggerSync,
      },
      {
        id: "act-sync-rss",
        group: "常用操作",
        title: "仅抓取 RSS 与推荐",
        subtitle: "拉取订阅源并运行评分、去重与推荐排序",
        keywords: "rss sync 订阅 抓取",
        icon: Rss,
        run: onTriggerRssSync,
      },
      {
        id: "act-active-search",
        group: "常用操作",
        title: "启动主动搜索",
        subtitle: "围绕兴趣方向在 6 平台主动发现高增量内容",
        keywords: "search active 主动搜索 探索",
        icon: Compass,
        run: onTriggerActiveSearch,
      },
      {
        id: "act-bookmarks",
        group: "常用操作",
        title: "抓取社媒收藏",
        subtitle: "同步外部平台收藏作为强正样本",
        keywords: "bookmark social 收藏 同步",
        icon: Sparkles,
        run: onTriggerBookmarkSync,
      },
      {
        id: "act-new-chat",
        group: "常用操作",
        title: "新建知识对话",
        subtitle: "打开知识对话并开启空白会话",
        keywords: "new chat 新建 对话",
        icon: MessageSquareText,
        run: onNewChat,
      },
      {
        id: "act-new-studio",
        group: "常用操作",
        title: "新建创作选题",
        subtitle: "前往创作台开始新的文章或 PPT 项目",
        keywords: "new studio write 新建 创作 写作",
        icon: PenTool,
        run: onNewStudio,
      },
      {
        id: "act-theme",
        group: "常用操作",
        title: "切换浅色 / 深色主题",
        subtitle: "在当前主题组的浅色与深色模式间切换",
        keywords: "theme dark light 主题 暗色 浅色 外观",
        icon: Moon,
        run: onToggleTheme,
      },
      ...(onToggleSidebar
        ? [
            {
              id: "act-sidebar",
              group: "常用操作" as const,
              title: "展开 / 收起左侧导航栏",
              subtitle: "释放更多横向空间用于精读、知识库与写作",
              keywords: "sidebar collapse zen focus 侧边栏 收起 专注",
              shortcut: "Mod+\\",
              icon: Sliders,
              run: onToggleSidebar,
            },
          ]
        : []),
      {
        id: "act-shortcuts",
        group: "常用操作",
        title: "查看键盘快捷键一览",
        subtitle: "快速掌握阅读、导航与创作的全部快捷键",
        keywords: "shortcut hotkey help 快捷键 帮助",
        shortcut: "?",
        icon: HelpCircle,
        run: onOpenShortcuts,
      },
      // Direct settings jumps
      {
        id: "set-sources",
        group: "设置直达",
        title: "设置 · 采集源与浏览器诊断",
        subtitle: "导入 OPML、管理 RSS 订阅源、主动搜索与浏览器连接",
        keywords: "opml rss chrome diting browser 采集源 浏览器 诊断 登录",
        icon: Rss,
        run: () => onJumpSettings("sources"),
      },
      {
        id: "set-progress",
        group: "设置直达",
        title: "设置 · 采集进度与实时日志",
        subtitle: "查看关注点生成、RSS、搜索、收藏与翻译进度",
        keywords: "progress log translate coldstart 进度 日志 翻译 冷启动",
        icon: Activity,
        run: () => onJumpSettings("progress"),
      },
      {
        id: "set-schedule",
        group: "设置直达",
        title: "设置 · 自动调度与推荐调试日志",
        subtitle: "配置自动同步周期、开启推荐过滤全链路调试日志",
        keywords: "schedule cron debug filter log 调度 定时 调试 过滤日志",
        icon: Activity,
        run: () => onJumpSettings("schedule"),
      },
      {
        id: "set-models",
        group: "设置直达",
        title: "设置 · AI 模型、免费兜底与翻译服务",
        subtitle: "配置外部/本地 LLM、语音转写、免费模型与翻译兜底",
        keywords: "llm api key model ollama lmstudio translate deeplx 模型 连接 翻译 兜底",
        icon: Cpu,
        run: () => onJumpSettings("models"),
      },
      {
        id: "set-profiles",
        group: "设置直达",
        title: "设置 · 内容分类 Profile 与兴趣画像版本",
        subtitle: "编辑内容分类规则、提示词模板及兴趣画像回滚",
        keywords: "profile horizon prompt persona 内容配置 分类 画像 版本 回滚",
        icon: Sliders,
        run: () => onJumpSettings("content_profiles"),
      },
      {
        id: "set-recommendation",
        group: "设置直达",
        title: "设置 · 推荐效果、评分权重与屏蔽规则",
        subtitle: "查看 7/30 天推荐指标、调整权重、管理已屏蔽来源与话题",
        keywords: "rank weight block effectiveness 推荐 效果 权重 屏蔽",
        icon: Sparkles,
        run: () => onJumpSettings("recommendation"),
      },
      {
        id: "set-corpus",
        group: "设置直达",
        title: "设置 · 数据目录、个人文档与扩展技能",
        subtitle: "切换数据主目录、添加本地写作目录与技能目录",
        keywords: "data dir storage corpus skills 目录 存储 文档 语料",
        icon: FolderOpen,
        run: () => onJumpSettings("corpus"),
      },
      {
        id: "set-appearance",
        group: "设置直达",
        title: "设置 · 主题外观、字体与桌面组件",
        subtitle: "切换 13 款配色主题、调整字号与桌面 RSS 悬浮组件",
        keywords: "appearance theme font widget tray 主题 字体 桌面组件 托盘",
        icon: Moon,
        run: () => onJumpSettings("appearance"),
      },
    ],
    [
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
          const haystack = `${entry.title} ${entry.subtitle ?? ""} ${entry.keywords ?? ""} ${entry.group}`.toLowerCase();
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
      group: "知识库",
      title: hit.title,
      subtitle: cleanSnippet(hit.snippet, hit.path),
      icon: BookOpen,
      run: () => onJumpWikiPage(hit.id),
    }));

    const dynamicFeed: PaletteEntry[] = feedHits.map((item) => ({
      id: `feed-${item.id}`,
      group: "阅读流",
      title: item.translated_title || item.title,
      subtitle: item.source_title || item.platform,
      icon: Rss,
      run: () => onJumpFeedItem(item),
    }));

    return [...filteredStatic, ...dynamicWiki, ...dynamicFeed];
  }, [query, staticEntries, wikiHits, feedHits, onJumpWikiPage, onJumpFeedItem]);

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
          全局命令面板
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
            placeholder="跳转工作区、搜索设置项、执行同步或检索知识库与文章…"
            aria-label="全局命令与检索"
            spellCheck={false}
            autoComplete="off"
            className="w-full bg-transparent text-[13.5px] outline-none"
            style={{ color: "var(--ink)" }}
          />
          {searching && (
            <span className="shrink-0 text-[11px]" style={{ color: "var(--ink-muted)" }}>
              检索中…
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
          aria-label="命令结果"
          className="scroll-region max-h-[358px] px-1.5 pb-2.5 pt-1"
        >
          {entries.length === 0 ? (
            <div
              className="px-4 py-8 text-center text-[12.5px]"
              style={{ color: "var(--ink-muted)" }}
            >
              未找到与「{query}」匹配的命令、设置或内容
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
                      {entry.group}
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
                        <span className="block truncate text-[13px] font-medium">
                          {entry.title}
                        </span>
                        {entry.subtitle && (
                          <span
                            className="block truncate text-[11.5px]"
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
          className="flex items-center justify-between border-t px-3.5 py-1.5 text-[11px]"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
            color: "var(--ink-muted)",
          }}
        >
          <span>↑↓ 选择 · Enter 执行 · Esc 关闭</span>
          <span>输入 2 字以上自动联合检索知识库与当日文章</span>
        </div>
      </div>
    </Modal>
  );
}
