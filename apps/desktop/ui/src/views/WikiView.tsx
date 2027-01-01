import { useEffect, useMemo, useRef, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  FolderOpen,
  GitMerge,
  MessageSquarePlus,
  PanelRightClose,
  PanelRightOpen,
  PenTool,
  Settings,
  Upload,
} from "lucide-react";
import type { NotifyFn } from "../App";
import { formatBackendError, useI18n, type TranslationKey } from "../i18n";
import { useListNavigation } from "../lib/useListNavigation";
import { SearchField } from "../components/SearchField";
import {
  getInterests,
  uploadPersonalDoc,
  wikiApplyConsolidation,
  wikiGraph,
  wikiHistory,
  wikiList,
  wikiRead,
  wikiScanConsolidation,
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
import {
  WIKI_DATETIME_OPTIONS,
  WikiRightDrawer,
  type DrawerTab,
} from "./wiki/WikiRightDrawer";
import { WikiConsolidateModal } from "./wiki/WikiConsolidateModal";
import {
  createWikiConsolidationController,
  selectedPlan,
  slugRewrites,
  type WikiConsolidationController,
} from "./wiki/wikiConsolidationController";
import { WikiUploadModal } from "./wiki/WikiUploadModal";

interface WikiViewProps {
  onDirtyChange: (dirty: boolean) => void;
  initialPageId?: string | null;
  onAskPiWithWiki: (page: WikiPageDetail) => void;
  onTransferWikiToStudio?: (page: WikiPageDetail) => void;
  onJumpSettings?: (section: SettingsSection) => void;
  onNotify: NotifyFn;
  refreshToken: number;
}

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

type WikiSortMode = "default" | "confidence" | "updated";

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
  const [consolidateOpen, setConsolidateOpen] = useState(false);
  const consolidateRef = useRef<WikiConsolidationController | null>(null);
  if (!consolidateRef.current) {
    consolidateRef.current = createWikiConsolidationController({
      scan: wikiScanConsolidation,
      apply: wikiApplyConsolidation,
    });
  }
  const consolidateController = consolidateRef.current;
  const hasDraft = !!uploadFileName || !!uploadContent;
  useEffect(() => { onDirtyChange(hasDraft); }, [hasDraft, onDirtyChange]);
  useEffect(() => () => consolidateController.reset(), [consolidateController]);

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
              error: formatBackendError(err, tRef.current),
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
            error: formatBackendError(err, tRef.current),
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
              error: formatBackendError(err, tRef.current),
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
              error: formatBackendError(err, tRef.current),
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
              error: formatBackendError(err, tRef.current),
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

  const handleOpenConsolidate = () => {
    setConsolidateOpen(true);
    void consolidateController.scan();
  };

  const handleCloseConsolidate = () => {
    if (consolidateController.getSnapshot().phase === "applying") return;
    consolidateController.reset();
    setConsolidateOpen(false);
  };

  const handleApplyConsolidate = async () => {
    const pending = selectedPlan(consolidateController.getSnapshot());
    const rewrites = pending ? slugRewrites(pending) : new Map<string, string>();
    const prevSelectedId = selectedId;
    const nextSelectedId = prevSelectedId ? rewrites.get(prevSelectedId) : undefined;
    if (nextSelectedId) {
      setSelectedId(null);
    }
    const ok = await consolidateController.apply();
    if (nextSelectedId) {
      setSelectedId(ok ? nextSelectedId : prevSelectedId);
    }
    if (ok) {
      setConsolidateOpen(false);
    }
  };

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
          error: formatBackendError(err, t),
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
              onClick={handleOpenConsolidate}
              className="btn-base btn-secondary btn-sm"
            >
              <GitMerge size={12} />
              <span>{t("wiki.consolidate.button")}</span>
            </button>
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
        <WikiRightDrawer
          drawerTab={drawerTab}
          onDrawerTabChange={setDrawerTab}
          pageDetail={pageDetail}
          selectedId={selectedId}
          pagesById={pagesById}
          graph={graph}
          loadingGraph={loadingGraph}
          commits={commits}
          loadingHistory={loadingHistory}
          expandedCommit={expandedCommit}
          onExpandedCommitChange={setExpandedCommit}
          highlightedSourceId={highlightedSourceId}
          onSelectPage={setSelectedId}
          t={t}
          formatDateTime={formatDateTime}
          formatNumber={formatNumber}
        />
      )}

      {/* Upload new personal writing modal */}
      {uploadModalOpen && (
        <WikiUploadModal
          uploading={uploading}
          uploadFileName={uploadFileName}
          uploadContent={uploadContent}
          hasDraft={hasDraft}
          onFileNameChange={setUploadFileName}
          onContentChange={setUploadContent}
          onUploadingChange={setUploading}
          onClearDraft={() => {
            setUploadFileName("");
            setUploadContent("");
          }}
          onClose={() => setUploadModalOpen(false)}
          onSubmit={() => void handleUploadSubmit()}
          onNotify={onNotify}
          t={t}
        />
      )}

      {/* Two-stage duplicate consolidation modal */}
      {consolidateOpen && (
        <WikiConsolidateModal
          controller={consolidateController}
          pagesById={pagesById}
          onClose={handleCloseConsolidate}
          onApply={() => void handleApplyConsolidate()}
          t={t}
        />
      )}
    </div>
  );
}
