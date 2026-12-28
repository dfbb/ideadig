import { Modal } from "../components/Modal";
import { useEffect, useMemo, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  ExternalLink,
  FolderOpen,
  GitCommitHorizontal,
  MessageSquarePlus,
  Network,
  PanelRightClose,
  PanelRightOpen,
  PenTool,
  Settings,
  Upload,
} from "lucide-react";
import type { NotifyFn } from "../App";
import { useListNavigation } from "../lib/useListNavigation";
import { SearchField } from "../components/SearchField";
import {
  getInterests,
  openExternalPath,
  uploadPersonalDoc,
  wikiGraph,
  wikiHistory,
  wikiList,
  wikiRead,
  wikiSearch,
} from "../lib/ipc";
import type {
  WikiCommitEntry,
  WikiGraph,
  WikiPageDetail,
  WikiPageSummary,
  WikiPageType,
  WikiSearchHit,
} from "../lib/types";
import type { SettingsSection } from "./settings/settingsState";
import { MarkdownView } from "../components/MarkdownView";
import { SplitHandle, useResizableWidth } from "../components/SplitHandle";
import { WikiGraphPanel } from "../components/WikiGraphPanel";

interface WikiViewProps {
  onDirtyChange: (dirty: boolean) => void;
  initialPageId?: string | null;
  onAskPiWithWiki: (page: WikiPageDetail) => void;
  onTransferWikiToStudio?: (page: WikiPageDetail) => void;
  onJumpSettings?: (section: SettingsSection) => void;
  onNotify: NotifyFn;
  refreshToken: number;
}

const SOURCE_KIND_LABELS: Record<string, string> = {
  personal: "个人写作",
  corpus: "个人语料",
  upload: "上传文档",
  feed: "阅读流文章",
  bookmark: "外部收藏",
  chat: "知识对话",
  web: "外部网页",
};

const PAGE_TYPE_META: Array<{ type: WikiPageType; label: string }> = [
  { type: "direction", label: "关注方向" },
  { type: "claim", label: "核心主张" },
  { type: "concept", label: "关键概念" },
  { type: "contradiction", label: "矛盾与证伪" },
  { type: "opportunity", label: "机会与洞察" },
  { type: "digest", label: "资料摘要" },
];

const PAGE_TYPE_LABEL_BY_TYPE: Record<WikiPageType, string> = {
  direction: "关注方向",
  claim: "核心主张",
  concept: "关键概念",
  contradiction: "矛盾与证伪",
  opportunity: "机会与洞察",
  digest: "资料摘要",
};

type WikiSortMode = "default" | "confidence" | "updated";
type DrawerTab = "graph" | "sources" | "history";

export function WikiView({
  onDirtyChange,
  initialPageId,
  onAskPiWithWiki,
  onTransferWikiToStudio,
  onJumpSettings,
  onNotify,
  refreshToken,
}: WikiViewProps) {
  const [treeWidth, adjustTreeWidth, resetTreeWidth] = useResizableWidth(
    "ideadig.wikiTreeWidth",
    224,
    180,
    360
  );
  const [sortMode, setSortMode] = useState<WikiSortMode>("default");
  const [highlightedSourceId, setHighlightedSourceId] = useState<string | null>(null);
  const [pages, setPages] = useState<WikiPageSummary[]>([]);
  const [interestDirNames, setInterestDirNames] = useState<Record<string, string>>({});
  const [loadingList, setLoadingList] = useState(true);
  const [listLimit, setListLimit] = useState(500);
  const [hasMore, setHasMore] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchHits, setSearchHits] = useState<WikiSearchHit[] | null>(null);
  const [collapsedTypes, setCollapsedTypes] = useState<Record<string, boolean>>({});
  const [selectedId, setSelectedId] = useState<string | null>(initialPageId ?? null);
  const [pageDetail, setPageDetail] = useState<WikiPageDetail | null>(null);
  const [loadingPage, setLoadingPage] = useState(false);

  const [drawerOpen, setDrawerOpen] = useState(() => window.matchMedia("(min-width: 1221px)").matches);
  const [drawerTab, setDrawerTab] = useState<DrawerTab>("graph");
  const [graph, setGraph] = useState<WikiGraph | null>(null);
  const [loadingGraph, setLoadingGraph] = useState(false);
  const [commits, setCommits] = useState<WikiCommitEntry[]>([]);
  const [loadingHistory, setLoadingHistory] = useState(false);
  const [expandedCommit, setExpandedCommit] = useState<string | null>(null);

  const [uploadModalOpen, setUploadModalOpen] = useState(false);
  const [uploadFileName, setUploadFileName] = useState("");
  const [uploadContent, setUploadContent] = useState("");
  const [uploading, setUploading] = useState(false);
  const hasDraft = !!uploadFileName || !!uploadContent;
  useEffect(() => { onDirtyChange(hasDraft); }, [hasDraft, onDirtyChange]);

  useEffect(() => {
    let cancelled = false;
    setLoadingList(true);
    wikiList({ preview_only: true, limit: listLimit + 1 })
      .then((list) => {
        if (cancelled) return;
        setPages(list.slice(0, listLimit));
        setHasMore(list.length > listLimit);
        setSelectedId((prev) => prev ?? list[0]?.id ?? null);
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载知识库目录失败：${String(err)}`);
      })
      .finally(() => { if (!cancelled) setLoadingList(false); });
    return () => { cancelled = true; };
  }, [onNotify, listLimit, refreshToken]);

  useEffect(() => {
    if (initialPageId) {
      setSelectedId(initialPageId);
    }
  }, [initialPageId]);

  // Tantivy instant search
  useEffect(() => {
    const q = searchQuery.trim();
    if (!q) {
      setSearchHits(null);
      return;
    }
    let cancelled = false;
    wikiSearch({ query: q, limit: 30 })
      .then((hits) => { if (!cancelled) setSearchHits(hits); })
      .catch((err) => {
        if (cancelled) return;
        setSearchHits([]);
        onNotify(`检索失败：${String(err)}`);
      });
    return () => { cancelled = true; };
  }, [searchQuery, onNotify, refreshToken]);

  // Load selected page Markdown immediately without waiting for graph or git2 history.
  useEffect(() => {
    if (!selectedId) {
      setPageDetail(null);
      setGraph(null);
      setCommits([]);
      setExpandedCommit(null);
      setLoadingPage(false);
      return;
    }
    let cancelled = false;
    setLoadingPage(true);
    setPageDetail((page) => page?.id === selectedId ? page : null);
    setGraph(null);
    setCommits([]);
    setExpandedCommit(null);

    wikiRead(selectedId)
      .then((detail) => {
        if (!cancelled) setPageDetail(detail);
      })
      .catch((err) => {
        if (!cancelled) onNotify(`读取 Wiki 页面失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingPage(false);
      });

    return () => {
      cancelled = true;
    };
  }, [selectedId, refreshToken, onNotify]);

  // Lazily load concept graph independently when the graph tab is visible.
  useEffect(() => {
    if (!selectedId || !drawerOpen || drawerTab !== "graph") return;
    let cancelled = false;
    setLoadingGraph(true);
    wikiGraph({ center_id: selectedId, depth: 2 })
      .then((g) => {
        if (!cancelled) setGraph(g);
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载概念图谱失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingGraph(false);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedId, drawerOpen, drawerTab, refreshToken, onNotify]);

  // Lazily load git2 history independently when the history tab is visible.
  useEffect(() => {
    if (!selectedId || !drawerOpen || drawerTab !== "history") return;
    let cancelled = false;
    setLoadingHistory(true);
    wikiHistory({ page_id: selectedId, limit: 15 })
      .then((hist) => {
        if (!cancelled) {
          setCommits(hist);
          setExpandedCommit(hist[0]?.oid ?? null);
        }
      })
      .catch((err) => {
        if (!cancelled) onNotify(`读取 Git 提交历史失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingHistory(false);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedId, drawerOpen, drawerTab, refreshToken, onNotify]);

  useEffect(() => {
    let cancelled = false;
    void getInterests()
      .then((cfg) => {
        if (cancelled) return;
        const map: Record<string, string> = {};
        for (const d of cfg.directions) {
          map[d.id] = d.name;
          map[d.id.replace(/^dir_/, "")] = d.name;
        }
        setInterestDirNames(map);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [refreshToken]);

  const pagesById = useMemo(() => new Map(pages.map((page) => [page.id, page])), [pages]);
  const directionLabels = useMemo(() => {
    const map = new Map<string, string>(Object.entries(interestDirNames));
    for (const p of pages) {
      if (p.page_type !== "direction") continue;
      map.set(p.id, p.title);
      const slug = p.path.replace(/^.*\//, "").replace(/\.md$/i, "");
      if (slug) {
        const underscored = slug.replace(/-/g, "_");
        map.set(slug, p.title);
        map.set(underscored, p.title);
        map.set(`dir_${slug}`, p.title);
        map.set(`dir_${underscored}`, p.title);
      }
    }
    return map;
  }, [pages, interestDirNames]);
  const resolveWikiLabel = useMemo(() => {
    const byPath = new Map<string, string>();
    for (const p of pages) {
      const noExt = p.path.replace(/\.md$/i, "");
      const noPages = noExt.replace(/^pages\//i, "");
      const leaf = noPages.split("/").pop() ?? noPages;
      byPath.set(p.id, p.title);
      byPath.set(p.path, p.title);
      byPath.set(noExt, p.title);
      byPath.set(noPages, p.title);
      if (!byPath.has(leaf)) byPath.set(leaf, p.title);
    }
    return (target: string) => {
      const clean = target.trim().replace(/^W:/i, "").replace(/\.md$/i, "");
      const noPages = clean.replace(/^pages\//i, "");
      return (
        byPath.get(clean) ??
        byPath.get(noPages) ??
        byPath.get(noPages.split("/").pop() ?? noPages) ??
        noPages.split("/").pop()?.replace(/[-_]+/g, " ") ??
        clean
      );
    };
  }, [pages]);

  const handleJumpWikiTarget = (target: string) => {
    const clean = target.trim().replace(/^W:/i, "").replace(/\.md$/i, "");
    const noPages = clean.replace(/^pages\//i, "");
    const match = pages.find((p) => {
      const pNoExt = p.path.replace(/\.md$/i, "");
      const pNoPages = pNoExt.replace(/^pages\//i, "");
      return p.id === clean || pNoExt === clean || pNoPages === noPages;
    });
    setSelectedId(match ? match.id : clean);
  };

  const handleJumpSource = (sourceId: string) => {
    setDrawerOpen(true);
    setDrawerTab("sources");
    setHighlightedSourceId(sourceId);
    window.setTimeout(() => {
      document.getElementById(`wiki-source-${sourceId}`)?.scrollIntoView({
        behavior: "smooth",
        block: "nearest",
      });
    }, 60);
  };

  const visiblePages = useMemo(() => {
    const base = searchHits?.map((hit) => pagesById.get(hit.id) ?? hit) ?? pages;
    if (sortMode === "default") return base;
    return [...base].sort((a, b) => {
      if (sortMode === "confidence") {
        const ca = "confidence" in a && a.confidence != null ? a.confidence : -1;
        const cb = "confidence" in b && b.confidence != null ? b.confidence : -1;
        return cb - ca;
      }
      const ua = "updated_at" in a && a.updated_at ? a.updated_at : "";
      const ub = "updated_at" in b && b.updated_at ? b.updated_at : "";
      return ub.localeCompare(ua);
    });
  }, [pages, pagesById, searchHits, sortMode]);

  const groups = useMemo(() => PAGE_TYPE_META.map(({ type, label }) => ({
    type, label, group: visiblePages.filter((p) => p.page_type === type),
    collapsed: !searchQuery && Boolean(collapsedTypes[type]),
  })), [visiblePages, collapsedTypes, searchQuery]);
  const expanded = useMemo(() => groups.flatMap((g) => g.collapsed ? [] : g.group), [groups]);
  const tabStop = expanded.some((p) => p.id === selectedId) ? selectedId : expanded[0]?.id;
  const listRef = useListNavigation(expanded, selectedId, setSelectedId);

  const handleUploadSubmit = async () => {
    if (!uploadFileName.trim() || !uploadContent.trim()) {
      onNotify("请填写文档名称与正文内容");
      return;
    }
    setUploading(true);
    try {
      const res = await uploadPersonalDoc({
        file_name: uploadFileName.trim().endsWith(".md")
          ? uploadFileName.trim()
          : `${uploadFileName.trim()}.md`,
        content_text: uploadContent,
      });
      onNotify(`已上传「${res.title}」并入队增量演化（${res.word_count} 字）`);
      setUploadModalOpen(false);
      setUploadFileName("");
      setUploadContent("");
    } catch (err) {
      onNotify(`上传失败：${String(err)}`, true);
    } finally {
      setUploading(false);
    }
  };

  return (
    <div
      className="flex h-full min-h-0 overflow-hidden"
      onDragOver={(e) => {
        if (e.dataTransfer.types.includes("Files")) e.preventDefault();
      }}
      onDrop={(e) => {
        const file = e.dataTransfer.files?.[0];
        if (!file || !/\.(md|markdown|txt)$/i.test(file.name)) return;
        e.preventDefault();
        void file.text().then((text) => {
          setUploadFileName(file.name);
          setUploadContent(text);
          setUploadModalOpen(true);
        });
      }}
    >
      {/* Left tree grouped by type + instant search */}
      <div
        className="flex shrink-0 flex-col"
        style={{
          width: `${treeWidth}px`,
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div className="space-y-1.5 border-b p-2.5" style={{ borderColor: "var(--border)" }}>
          <SearchField label="搜索知识库" onSearch={setSearchQuery} />
          <div className="flex items-center justify-between gap-1 text-[11px]" style={{ color: "var(--ink-muted)" }}>
            <span className="tabular-nums">共 {visiblePages.length} 页</span>
            <select
              aria-label="知识库排序方式"
              value={sortMode}
              onChange={(e) => setSortMode(e.target.value as WikiSortMode)}
              className="rounded border px-1.5 py-0.5 text-[11px]"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-surface)",
                color: "var(--ink-secondary)",
              }}
            >
              <option value="default">默认排序</option>
              <option value="updated">最近更新</option>
              <option value="confidence">按把握度</option>
            </select>
          </div>
        </div>

        <div ref={listRef} className="scroll-region flex-1 px-2 py-2">
          {groups.map(({ type, label, group, collapsed }) => {
            if (group.length === 0) return null;
            return (
              <div key={type} className="mb-2">
                <button
                  type="button"
                  aria-expanded={!collapsed}
                  disabled={!!searchQuery}
                  onClick={() =>
                    setCollapsedTypes((prev) => ({ ...prev, [type]: !prev[type] }))
                  }
                  className="flex w-full items-center justify-between px-1.5 py-1 text-[11px] font-semibold"
                  style={{ color: "var(--ink-muted)" }}
                >
                  <span className="flex items-center gap-1">
                    {collapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
                    <span>{label}</span>
                  </span>
                  <span className="tabular-nums">{group.length}</span>
                </button>

                {!collapsed && (
                  <div className="mt-0.5 space-y-0.5">
                    {group.map((p) => (
                      <button
                        key={p.id}
                        type="button"
                        aria-selected={p.id === selectedId}
                        tabIndex={p.id === tabStop ? 0 : -1}
                        onClick={() => setSelectedId(p.id)}
                        className="list-row flex w-full items-center justify-between rounded-[4px] px-2 py-1 text-left text-[12.5px]"
                      >
                        <span className="truncate" title={p.title}>{p.title}</span>
                        {"confidence" in p && p.confidence != null && (
                          <span className="ml-1.5 shrink-0 tabular-nums text-[11px]" style={{ color: "var(--ink-muted)" }}>
                            {Math.round(p.confidence * 100)}%
                          </span>
                        )}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            );
          })}
          {hasMore && !searchQuery && (
            <button type="button" disabled={loadingList} className="btn-base btn-ghost w-full"
              onClick={() => setListLimit((n) => n + 500)}>
              {loadingList ? "正在加载…" : "加载更多页面"}
            </button>
          )}
          {loadingList && pages.length === 0 ? (
            <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              正在加载知识库目录…
            </div>
          ) : visiblePages.length === 0 ? (
            <div className="space-y-2 p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              <div>{searchQuery ? "未找到匹配的页面。" : "知识库还没有页面。"}</div>
              {!searchQuery && (
                <div className="flex flex-wrap gap-1.5">
                  <button
                    type="button"
                    onClick={() => setUploadModalOpen(true)}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <Upload size={11} />
                    <span>上传写作</span>
                  </button>
                  {onJumpSettings && (
                    <button
                      type="button"
                      onClick={() => onJumpSettings("corpus")}
                      className="btn-base btn-ghost btn-sm"
                    >
                      <Settings size={11} />
                      <span>导入目录</span>
                    </button>
                  )}
                </div>
              )}
            </div>
          ) : null}
        </div>
      </div>
      <SplitHandle
        onDragDelta={adjustTreeWidth}
        onReset={resetTreeWidth}
        ariaLabel="拖动调整知识目录宽度，双击恢复默认"
      />

      {/* Center read-only 4-layer Markdown workbench */}
      <div
        className="flex min-w-0 flex-1 flex-col overflow-hidden"
        style={{ backgroundColor: "var(--bg-surface)" }}
      >
        <div
          className="chrome flex shrink-0 items-center justify-between gap-2 border-b px-3 py-2"
          style={{ borderColor: "var(--border)" }}
        >
          <div className="flex min-w-0 items-center gap-1.5 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {pageDetail ? (
              <>
                <span
                  className="shrink-0 rounded-[3px] px-1.5 py-[1px] text-[11px] font-medium"
                  style={{ backgroundColor: "var(--bg-subtle)", color: "var(--ink-secondary)" }}
                >
                  {PAGE_TYPE_LABEL_BY_TYPE[pageDetail.page_type] ?? pageDetail.page_type}
                </span>
                <span aria-hidden="true">›</span>
                <span
                  className="truncate font-medium"
                  style={{ color: "var(--ink)" }}
                  title={`文件路径：${pageDetail.path}`}
                >
                  {pageDetail.title}
                </span>
              </>
            ) : (
              <span>AI 维护只读知识库</span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => setUploadModalOpen(true)}
              className="btn-base btn-secondary btn-sm"
            >
              <Upload size={12} />
              <span>{hasDraft ? "继续编辑写作" : "上传新写作"}</span>
            </button>
            {pageDetail && onTransferWikiToStudio && (
              <button
                type="button"
                onClick={() => onTransferWikiToStudio(pageDetail)}
                title="以此知识页作为核心证据直接转入创作台"
                className="btn-base btn-secondary btn-sm"
              >
                <PenTool size={12} />
                <span>转创作台</span>
              </button>
            )}
            {pageDetail && (
              <button
                type="button"
                onClick={() => onAskPiWithWiki(pageDetail)}
                title="围绕本知识页展开深度追问与证伪检验"
                className="btn-base btn-primary btn-sm"
              >
                <MessageSquarePlus size={12} />
                <span>AI 追问</span>
              </button>
            )}
            <button
              type="button"
              onClick={() => setDrawerOpen((v) => !v)}
              className="btn-base btn-ghost btn-sm px-1.5"
              title={drawerOpen ? "收起右侧抽屉" : "展开图谱与修订历史"}
              aria-label={drawerOpen ? "收起图谱与修订历史" : "展开图谱与修订历史"}
              aria-expanded={drawerOpen}
            >
              {drawerOpen ? <PanelRightClose size={14} /> : <PanelRightOpen size={14} />}
            </button>
          </div>
        </div>

        <div key={selectedId} className="scroll-region flex-1 px-5 py-5 xl:px-7">
          {loadingPage && !pageDetail ? (
            <div className="text-[13px]" style={{ color: "var(--ink-muted)" }}>
              正在读取知识页…
            </div>
          ) : !pageDetail ? (
            <div className="flex h-full flex-col items-center justify-center gap-3 text-center">
              <div className="text-[13px]" style={{ color: "var(--ink-muted)" }}>
                {pages.length > 0
                  ? "从左侧目录选择一篇 AI 维护的个人知识页（支持 ↑ / ↓ 快速切换）。"
                  : "个人知识库由 AI 自动从你的写作、收藏与阅读反馈中提炼维护。"}
              </div>
              {pages.length === 0 && (
                <div className="flex flex-wrap justify-center gap-2">
                  <button
                    type="button"
                    onClick={() => setUploadModalOpen(true)}
                    className="btn-base btn-primary btn-sm"
                  >
                    <Upload size={12} />
                    <span>上传第一篇个人写作</span>
                  </button>
                  {onJumpSettings && (
                    <button
                      type="button"
                      onClick={() => onJumpSettings("corpus")}
                      className="btn-base btn-secondary btn-sm"
                    >
                      <FolderOpen size={12} />
                      <span>关联本地写作目录</span>
                    </button>
                  )}
                </div>
              )}
            </div>
          ) : (
            <div className="mx-auto max-w-[720px]">
              <h1 className="selectable mb-2 text-[19px] font-semibold [overflow-wrap:anywhere]">{pageDetail.title}</h1>
              <div className="selectable mb-4 flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px] tabular-nums [overflow-wrap:anywhere]" style={{ color: "var(--ink-muted)" }}>
                <span title="基于已有个人语料、阅读反馈与正反证据综合评估的把握度">
                  把握度 {Math.round((pageDetail.confidence ?? 0) * 100)}%
                </span>
                <span aria-hidden="true">·</span>
                <span>
                  方向：
                  {pageDetail.directions
                    .map((d) => directionLabels.get(d) ?? d.replace(/^dir_/, "").replace(/[_-]+/g, " "))
                    .join(" / ") || "未分组"}
                </span>
                <span aria-hidden="true">·</span>
                <span>方法论：{pageDetail.methodologies_applied.join("、") || "基础归档"}</span>
                <span aria-hidden="true">·</span>
                <span>更新：{pageDetail.updated_at.slice(0, 16).replace("T", " ")}</span>
              </div>

              <MarkdownView
                markdown={pageDetail.markdown}
                epistemicLayers
                onSelectWikiId={handleJumpWikiTarget}
                onSelectSourceId={handleJumpSource}
                resolveWikiLabel={resolveWikiLabel}
              />
            </div>
          )}
        </div>
      </div>

      {/* Right collapsible drawer: Concept Graph / Sources / Git2 History & Diff */}
      {drawerOpen && (
        <div
          className="flex w-[clamp(282px,24vw,330px)] shrink-0 flex-col border-l"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-surface)",
          }}
        >
          <div className="chrome border-b p-2" style={{ borderColor: "var(--border)" }}>
            <div className="segmented w-full" role="tablist" aria-label="知识页详情">
              <button
                type="button"
                role="tab"
                aria-selected={drawerTab === "graph"}
                onClick={() => setDrawerTab("graph")}
                className="segmented-item flex-1 justify-center"
              >
                <Network size={12} />
                <span>概念图谱</span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={drawerTab === "sources"}
                onClick={() => setDrawerTab("sources")}
                className="segmented-item flex-1 justify-center"
              >
                <span>
                  出处{pageDetail && pageDetail.sources.length > 0 ? ` (${pageDetail.sources.length})` : ""}
                </span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={drawerTab === "history"}
                onClick={() => setDrawerTab("history")}
                className="segmented-item flex-1 justify-center"
              >
                <GitCommitHorizontal size={12} />
                <span>修订历史{commits.length > 0 ? ` (${commits.length})` : ""}</span>
              </button>
            </div>
          </div>

          <div className="scroll-region flex-1">
            {drawerTab === "graph" &&
              (loadingGraph && !graph ? (
                <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
                  正在加载概念图谱…
                </div>
              ) : (
                <WikiGraphPanel
                  graph={graph}
                  activePageId={selectedId}
                  pagesById={pagesById}
                  onSelectPage={setSelectedId}
                />
              ))}

            {drawerTab === "sources" && (
              <div className="space-y-2 p-3">
                {!pageDetail || pageDetail.sources.length === 0 ? (
                  <div className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
                    该页面暂无原始出处记录。
                  </div>
                ) : (
                  pageDetail.sources.map((src) => {
                    const isHighlighted = highlightedSourceId === src.id;
                    return (
                    <div
                      key={src.id}
                      id={`wiki-source-${src.id}`}
                      className="rounded-[5px] border p-2.5 text-[12px] transition-colors"
                      style={{
                        borderColor: isHighlighted ? "var(--accent)" : "var(--border)",
                        backgroundColor: isHighlighted ? "var(--accent-soft)" : "var(--bg-canvas)",
                      }}
                    >
                      <div className="mb-1 flex items-center justify-between">
                        <span className="font-mono font-semibold" style={{ color: "var(--accent)" }}>
                          [{src.id}]
                        </span>
                        <span style={{ color: "var(--ink-muted)" }}>
                          {SOURCE_KIND_LABELS[src.kind.toLowerCase()] ?? src.kind}
                        </span>
                      </div>
                      <div className="selectable mb-1 font-medium" style={{ color: "var(--ink)" }}>
                        {src.title}
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="selectable truncate font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                          {src.locator}
                        </span>
                        {src.locator.startsWith("http") ? (
                          <button
                            type="button"
                            onClick={() => void openExternalPath({ target: src.locator })}
                            className="btn-base btn-ghost btn-sm px-1"
                            title="在系统浏览器打开"
                          >
                            <ExternalLink size={12} />
                          </button>
                        ) : src.locator.startsWith("/") ? (
                          <button
                            type="button"
                            onClick={() => void openExternalPath({ target: src.locator, reveal_in_folder: true })}
                            className="btn-base btn-ghost btn-sm px-1"
                            title="在访达中定位源文件"
                          >
                            <FolderOpen size={12} />
                          </button>
                        ) : null}
                      </div>
                    </div>
                  );
                  })
                )}
              </div>
            )}

            {drawerTab === "history" && (
              <div className="space-y-2 p-3">
                {loadingHistory && commits.length === 0 ? (
                  <div className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
                    正在读取修订历史…
                  </div>
                ) : commits.length === 0 ? (
                  <div className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
                    暂无修订记录。
                  </div>
                ) : (
                  commits.map((c) => {
                    const expanded = expandedCommit === c.oid;
                    return (
                      <div
                        key={c.oid}
                        className="overflow-hidden rounded-[5px] border"
                        style={{ borderColor: "var(--border)" }}
                      >
                        <button
                          type="button"
                          onClick={() => setExpandedCommit(expanded ? null : c.oid)}
                          className="list-row flex w-full flex-col gap-0.5 px-2.5 py-2 text-left"
                        >
                          <div className="flex items-center justify-between text-[11px] tabular-nums">
                            <span className="font-mono font-semibold" style={{ color: "var(--accent)" }}>
                              {c.short_oid}
                            </span>
                            <span style={{ color: "var(--ink-muted)" }}>
                              {c.timestamp.slice(0, 16).replace("T", " ")}
                            </span>
                          </div>
                          <div className="text-[12px] font-medium" style={{ color: "var(--ink)" }}>
                            {c.summary}
                          </div>
                        </button>
                        {expanded && (
                          <pre
                            className="selectable m-0 max-h-[260px] overflow-auto border-t p-2 text-[11px] leading-relaxed"
                            style={{
                              borderColor: "var(--border)",
                              backgroundColor: "var(--bg-canvas)",
                              fontFamily: "var(--font-mono)",
                            }}
                          >
                            {c.diff.split("\n").map((line, i) => {
                              const cls = line.startsWith("+")
                                ? "diff-line-add"
                                : line.startsWith("-")
                                  ? "diff-line-del"
                                  : line.startsWith("@@")
                                    ? "diff-line-hunk"
                                    : "";
                              return (
                                <div key={i} className={`px-1 ${cls}`}>
                                  {line || " "}
                                </div>
                              );
                            })}
                          </pre>
                        )}
                      </div>
                    );
                  })
                )}
              </div>
            )}
          </div>
        </div>
      )}

      {/* Upload new personal writing modal */}
      {uploadModalOpen && (
        <Modal
          labelledBy="upload-doc-title"
          dismissOnBackdrop={!uploading}
          onDismiss={() => { if (!uploading) setUploadModalOpen(false); }}
        >
          <div
            className="w-full max-w-[540px] rounded-[8px] border p-4 shadow-lg"
            style={{
              backgroundColor: "var(--bg-surface)",
              borderColor: "var(--border-strong)",
            }}
            onDragOver={(e) => e.preventDefault()}
            onDrop={async (e) => {
              e.preventDefault();
              if (uploading) return;
              const file = e.dataTransfer.files?.[0];
              if (!file) return;
              try {
                const text = await file.text();
                setUploadFileName(file.name);
                setUploadContent(text);
              } catch (err) {
                onNotify(`读取拖入文件失败：${String(err)}`, true);
              }
            }}
          >
            <h2 id="upload-doc-title" className="mb-1 text-[14px] font-semibold">
              上传个人新写作
            </h2>
            <p className="mb-3 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              支持拖入 .md / .txt 文件或直接粘贴正文；保存后将自动提炼更新到个人知识库，不会覆盖你的手动设置。
            </p>

            <div className="mb-2.5 flex items-center gap-2">
              <input
                type="text"
                aria-label="文档文件名"
                disabled={uploading}
                value={uploadFileName}
                onChange={(e) => setUploadFileName(e.target.value)}
                placeholder="文件名，例如：2026-认知系统复盘.md"
                spellCheck={false}
                autoComplete="off"
                className="input-desktop flex-1"
              />
              <label className="btn-base btn-secondary focus-within:outline-2 focus-within:outline-[var(--accent)]">
                <span>选择文件</span>
                <input
                  type="file"
                  disabled={uploading}
                  accept=".md,.txt"
                  className="sr-only"
                  onChange={async (e) => {
                    const file = e.target.files?.[0];
                    if (!file) return;
                    setUploading(true);
                    try {
                      const text = await file.text();
                      setUploadFileName(file.name);
                      setUploadContent(text);
                    } catch (err) {
                      onNotify(`读取文件失败：${String(err)}`, true);
                    } finally {
                      setUploading(false);
                    }
                  }}
                />
              </label>
            </div>

            <textarea
              aria-label="文档正文"
              disabled={uploading}
              value={uploadContent}
              onChange={(e) => setUploadContent(e.target.value)}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter" && !uploading) {
                  e.preventDefault();
                  void handleUploadSubmit();
                }
              }}
              rows={8}
              placeholder="粘贴或拖入 Markdown / 纯文本内容…（⌘Enter 快捷提交）"
              className="textarea-desktop mb-3 w-full resize-y"
            />

            <div className="flex items-center justify-between gap-2">
              <div>
                {hasDraft && (
                  <button
                    type="button"
                    disabled={uploading}
                    onClick={() => {
                      setUploadFileName("");
                      setUploadContent("");
                    }}
                    className="btn-base btn-ghost btn-sm"
                    style={{ color: "var(--danger)" }}
                  >
                    清空草稿
                  </button>
                )}
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={uploading}
                  onClick={() => setUploadModalOpen(false)}
                  className="btn-base btn-secondary"
                >
                  {hasDraft ? "稍后继续" : "取消"}
                </button>
                <button
                  type="button"
                  disabled={uploading || !uploadFileName.trim() || !uploadContent.trim()}
                  onClick={() => void handleUploadSubmit()}
                  className="btn-base btn-primary"
                >
                  {uploading ? "提炼入库中…" : "上传并更新知识库"}
                </button>
              </div>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
