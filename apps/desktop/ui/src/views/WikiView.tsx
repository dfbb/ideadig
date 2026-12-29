import { Modal } from "../components/Modal";
import { useEffect, useMemo, useRef, useState } from "react";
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
import { localizeBackendMessage, useI18n, type TranslationKey } from "../i18n";
import { formatShortcut } from "../lib/desktopShell";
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

const SOURCE_KIND_KEYS: Record<string, TranslationKey> = {
  personal: "wiki.sourceKind.personal",
  corpus: "wiki.sourceKind.corpus",
  upload: "wiki.sourceKind.upload",
  feed: "wiki.sourceKind.feed",
  bookmark: "wiki.sourceKind.bookmark",
  chat: "shell.menu.navChat",
  web: "wiki.sourceKind.web",
};

const PAGE_TYPE_META: Array<{ type: WikiPageType; labelKey: TranslationKey }> = [
  { type: "direction", labelKey: "wiki.pageType.direction" },
  { type: "claim", labelKey: "wiki.pageType.claim" },
  { type: "concept", labelKey: "wiki.pageType.concept" },
  { type: "contradiction", labelKey: "wiki.pageType.contradiction" },
  { type: "opportunity", labelKey: "wiki.pageType.opportunity" },
  { type: "digest", labelKey: "wiki.pageType.digest" },
];

const PAGE_TYPE_LABEL_KEYS: Record<WikiPageType, TranslationKey> = {
  direction: "wiki.pageType.direction",
  claim: "wiki.pageType.claim",
  concept: "wiki.pageType.concept",
  contradiction: "wiki.pageType.contradiction",
  opportunity: "wiki.pageType.opportunity",
  digest: "wiki.pageType.digest",
};

const WIKI_DATETIME_OPTIONS: Intl.DateTimeFormatOptions = {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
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
  const { t, formatDateTime, formatNumber } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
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
        if (!cancelled) {
          onNotify(
            tRef.current("wiki.notify.loadListFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
            })
          );
        }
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
        onNotify(
          tRef.current("wiki.notify.searchFailed", {
            error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
          })
        );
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
        if (!cancelled) {
          onNotify(
            tRef.current("wiki.notify.readFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
            })
          );
        }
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
        if (!cancelled) {
          onNotify(
            tRef.current("wiki.notify.graphFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
            })
          );
        }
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
        if (!cancelled) {
          onNotify(
            tRef.current("wiki.notify.historyFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
            })
          );
        }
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

  const groups = useMemo(() => PAGE_TYPE_META.map(({ type, labelKey }) => ({
    type, label: t(labelKey), group: visiblePages.filter((p) => p.page_type === type),
    collapsed: !searchQuery && Boolean(collapsedTypes[type]),
  })), [visiblePages, collapsedTypes, searchQuery, t]);
  const expanded = useMemo(() => groups.flatMap((g) => g.collapsed ? [] : g.group), [groups]);
  const tabStop = expanded.some((p) => p.id === selectedId) ? selectedId : expanded[0]?.id;
  const listRef = useListNavigation(expanded, selectedId, setSelectedId);

  const handleUploadSubmit = async () => {
    if (!uploadFileName.trim() || !uploadContent.trim()) {
      onNotify(t("wiki.notify.uploadMissingFields"));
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
      onNotify(t("wiki.notify.uploadSuccess", { title: res.title, count: res.word_count }));
      setUploadModalOpen(false);
      setUploadFileName("");
      setUploadContent("");
    } catch (err) {
      onNotify(
        t("wiki.notify.uploadFailed", {
          error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
        }),
        true
      );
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
          <SearchField label={t("wiki.search.label")} onSearch={setSearchQuery} />
          <div className="flex items-center justify-between gap-1 text-[11px]" style={{ color: "var(--ink-muted)" }}>
            <span className="tabular-nums">{t("wiki.list.totalPages", { count: visiblePages.length })}</span>
            <select
              aria-label={t("wiki.sort.ariaLabel")}
              value={sortMode}
              onChange={(e) => setSortMode(e.target.value as WikiSortMode)}
              className="rounded border px-1.5 py-0.5 text-[11px]"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-surface)",
                color: "var(--ink-secondary)",
              }}
            >
              <option value="default">{t("wiki.sort.default")}</option>
              <option value="updated">{t("wiki.sort.updated")}</option>
              <option value="confidence">{t("wiki.sort.confidence")}</option>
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
              {loadingList ? t("common.loading") : t("wiki.list.loadMore")}
            </button>
          )}
          {loadingList && pages.length === 0 ? (
            <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              {t("wiki.list.loading")}
            </div>
          ) : visiblePages.length === 0 ? (
            <div className="space-y-2 p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              <div>{searchQuery ? t("wiki.list.emptySearch") : t("wiki.list.empty")}</div>
              {!searchQuery && (
                <div className="flex flex-wrap gap-1.5">
                  <button
                    type="button"
                    onClick={() => setUploadModalOpen(true)}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <Upload size={11} />
                    <span>{t("wiki.list.uploadWriting")}</span>
                  </button>
                  {onJumpSettings && (
                    <button
                      type="button"
                      onClick={() => onJumpSettings("corpus")}
                      className="btn-base btn-ghost btn-sm"
                    >
                      <Settings size={11} />
                      <span>{t("wiki.list.importDirectory")}</span>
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
        ariaLabel={t("wiki.splitHandleAria")}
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
                  {PAGE_TYPE_LABEL_KEYS[pageDetail.page_type]
                    ? t(PAGE_TYPE_LABEL_KEYS[pageDetail.page_type])
                    : pageDetail.page_type}
                </span>
                <span aria-hidden="true">›</span>
                <span
                  className="truncate font-medium"
                  style={{ color: "var(--ink)" }}
                  title={t("wiki.header.filePathTitle", { path: pageDetail.path })}
                >
                  {pageDetail.title}
                </span>
              </>
            ) : (
              <span>{t("wiki.header.readonlyLabel")}</span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => setUploadModalOpen(true)}
              className="btn-base btn-secondary btn-sm"
            >
              <Upload size={12} />
              <span>{hasDraft ? t("wiki.header.continueDraft") : t("wiki.header.uploadNew")}</span>
            </button>
            {pageDetail && onTransferWikiToStudio && (
              <button
                type="button"
                onClick={() => onTransferWikiToStudio(pageDetail)}
                title={t("wiki.header.sendToStudioTitle")}
                className="btn-base btn-secondary btn-sm"
              >
                <PenTool size={12} />
                <span>{t("wiki.header.sendToStudio")}</span>
              </button>
            )}
            {pageDetail && (
              <button
                type="button"
                onClick={() => onAskPiWithWiki(pageDetail)}
                title={t("wiki.header.askAiTitle")}
                className="btn-base btn-primary btn-sm"
              >
                <MessageSquarePlus size={12} />
                <span>{t("wiki.header.askAi")}</span>
              </button>
            )}
            <button
              type="button"
              onClick={() => setDrawerOpen((v) => !v)}
              className="btn-base btn-ghost btn-sm px-1.5"
              title={drawerOpen ? t("wiki.header.collapseDrawer") : t("wiki.header.expandDrawer")}
              aria-label={drawerOpen ? t("wiki.header.collapseDrawerAria") : t("wiki.header.expandDrawer")}
              aria-expanded={drawerOpen}
            >
              {drawerOpen ? <PanelRightClose size={14} /> : <PanelRightOpen size={14} />}
            </button>
          </div>
        </div>

        <div key={selectedId} className="scroll-region flex-1 px-5 py-5 xl:px-7">
          {loadingPage && !pageDetail ? (
            <div className="text-[13px]" style={{ color: "var(--ink-muted)" }}>
              {t("wiki.page.loading")}
            </div>
          ) : !pageDetail ? (
            <div className="flex h-full flex-col items-center justify-center gap-3 text-center">
              <div className="text-[13px]" style={{ color: "var(--ink-muted)" }}>
                {pages.length > 0
                  ? t("wiki.page.selectPrompt")
                  : t("wiki.page.emptyPrompt")}
              </div>
              {pages.length === 0 && (
                <div className="flex flex-wrap justify-center gap-2">
                  <button
                    type="button"
                    onClick={() => setUploadModalOpen(true)}
                    className="btn-base btn-primary btn-sm"
                  >
                    <Upload size={12} />
                    <span>{t("wiki.page.uploadFirst")}</span>
                  </button>
                  {onJumpSettings && (
                    <button
                      type="button"
                      onClick={() => onJumpSettings("corpus")}
                      className="btn-base btn-secondary btn-sm"
                    >
                      <FolderOpen size={12} />
                      <span>{t("wiki.page.connectLocalDir")}</span>
                    </button>
                  )}
                </div>
              )}
            </div>
          ) : (
            <div className="mx-auto max-w-[720px]">
              <h1 className="selectable mb-2 text-[19px] font-semibold [overflow-wrap:anywhere]">{pageDetail.title}</h1>
              <div className="selectable mb-4 flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px] tabular-nums [overflow-wrap:anywhere]" style={{ color: "var(--ink-muted)" }}>
                <span title={t("wiki.meta.confidenceTitle")}>
                  {t("wiki.meta.confidence", {
                    pct: formatNumber(Math.round((pageDetail.confidence ?? 0) * 100)),
                  })}
                </span>
                <span aria-hidden="true">·</span>
                <span>
                  {t("wiki.meta.direction", {
                    directions:
                      pageDetail.directions
                        .map((d) => directionLabels.get(d) ?? d.replace(/^dir_/, "").replace(/[_-]+/g, " "))
                        .join(" / ") || t("wiki.meta.ungrouped"),
                  })}
                </span>
                <span aria-hidden="true">·</span>
                <span>
                  {t("wiki.meta.methodologies", {
                    methods:
                      pageDetail.methodologies_applied.join(t("wiki.meta.listSeparator")) ||
                      t("wiki.meta.baseArchive"),
                  })}
                </span>
                <span aria-hidden="true">·</span>
                <span>
                  {t("wiki.meta.updated", {
                    time: pageDetail.updated_at
                      ? formatDateTime(pageDetail.updated_at, WIKI_DATETIME_OPTIONS)
                      : "",
                  })}
                </span>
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
            <div className="segmented w-full" role="tablist" aria-label={t("wiki.drawer.tablistAria")}>
              <button
                type="button"
                role="tab"
                aria-selected={drawerTab === "graph"}
                onClick={() => setDrawerTab("graph")}
                className="segmented-item flex-1 justify-center"
              >
                <Network size={12} />
                <span>{t("wiki.drawer.graph")}</span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={drawerTab === "sources"}
                onClick={() => setDrawerTab("sources")}
                className="segmented-item flex-1 justify-center"
              >
                <span>
                  {t("wiki.drawer.sources")}
                  {pageDetail && pageDetail.sources.length > 0 ? ` (${formatNumber(pageDetail.sources.length)})` : ""}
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
                <span>
                  {t("wiki.drawer.history")}
                  {commits.length > 0 ? ` (${formatNumber(commits.length)})` : ""}
                </span>
              </button>
            </div>
          </div>

          <div className="scroll-region flex-1">
            {drawerTab === "graph" &&
              (loadingGraph && !graph ? (
                <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
                  {t("wiki.drawer.loadingGraph")}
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
                    {t("wiki.drawer.noSources")}
                  </div>
                ) : (
                  pageDetail.sources.map((src) => {
                    const isHighlighted = highlightedSourceId === src.id;
                    const sourceKindKey = SOURCE_KIND_KEYS[src.kind.toLowerCase()];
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
                          {sourceKindKey ? t(sourceKindKey) : src.kind}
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
                            title={t("wiki.drawer.openInBrowserTitle")}
                          >
                            <ExternalLink size={12} />
                          </button>
                        ) : src.locator.startsWith("/") ? (
                          <button
                            type="button"
                            onClick={() => void openExternalPath({ target: src.locator, reveal_in_folder: true })}
                            className="btn-base btn-ghost btn-sm px-1"
                            title={t("wiki.drawer.revealInFinderTitle")}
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
                    {t("wiki.drawer.loadingHistory")}
                  </div>
                ) : commits.length === 0 ? (
                  <div className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
                    {t("wiki.drawer.noHistory")}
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
                              {c.timestamp ? formatDateTime(c.timestamp, WIKI_DATETIME_OPTIONS) : ""}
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
                onNotify(
                  t("wiki.notify.readDropFileFailed", {
                    error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
                  }),
                  true
                );
              }
            }}
          >
            <h2 id="upload-doc-title" className="mb-1 text-[14px] font-semibold">
              {t("wiki.upload.title")}
            </h2>
            <p className="mb-3 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              {t("wiki.upload.desc")}
            </p>

            <div className="mb-2.5 flex items-center gap-2">
              <input
                type="text"
                aria-label={t("wiki.upload.fileNameAria")}
                disabled={uploading}
                value={uploadFileName}
                onChange={(e) => setUploadFileName(e.target.value)}
                placeholder={t("wiki.upload.fileNamePlaceholder")}
                spellCheck={false}
                autoComplete="off"
                className="input-desktop flex-1"
              />
              <label className="btn-base btn-secondary focus-within:outline-2 focus-within:outline-[var(--accent)]">
                <span>{t("wiki.upload.chooseFile")}</span>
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
                      onNotify(
                        t("wiki.notify.readFileFailed", {
                          error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
                        }),
                        true
                      );
                    } finally {
                      setUploading(false);
                    }
                  }}
                />
              </label>
            </div>

            <textarea
              aria-label={t("wiki.upload.contentAria")}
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
              placeholder={t("wiki.upload.contentPlaceholder", { shortcut: formatShortcut("Mod+Enter") })}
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
                    {t("wiki.upload.clearDraft")}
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
                  {hasDraft ? t("wiki.upload.continueLater") : t("common.cancel")}
                </button>
                <button
                  type="button"
                  disabled={uploading || !uploadFileName.trim() || !uploadContent.trim()}
                  onClick={() => void handleUploadSubmit()}
                  className="btn-base btn-primary"
                >
                  {uploading ? t("wiki.upload.submitting") : t("wiki.upload.submit")}
                </button>
              </div>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}
