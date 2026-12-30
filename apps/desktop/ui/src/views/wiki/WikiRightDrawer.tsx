import { ExternalLink, FolderOpen, GitCommitHorizontal, Network } from "lucide-react";
import { WikiGraphPanel } from "../../components/WikiGraphPanel";
import type { TranslateFn, TranslationKey } from "../../i18n";
import { openExternalPath } from "../../lib/ipc";
import type {
  WikiCommitEntry,
  WikiGraph,
  WikiPageDetail,
  WikiPageSummary,
} from "../../lib/types";

export type DrawerTab = "graph" | "sources" | "history";

export const WIKI_DATETIME_OPTIONS: Intl.DateTimeFormatOptions = {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
};

const SOURCE_KIND_KEYS: Record<string, TranslationKey> = {
  personal: "wiki.sourceKind.personal",
  corpus: "wiki.sourceKind.corpus",
  upload: "wiki.sourceKind.upload",
  feed: "wiki.sourceKind.feed",
  bookmark: "wiki.sourceKind.bookmark",
  chat: "shell.menu.navChat",
  web: "wiki.sourceKind.web",
};

interface WikiRightDrawerProps {
  drawerTab: DrawerTab;
  onDrawerTabChange: (tab: DrawerTab) => void;
  pageDetail: WikiPageDetail | null;
  selectedId: string | null;
  pagesById: Map<string, WikiPageSummary>;
  graph: WikiGraph | null;
  loadingGraph: boolean;
  commits: WikiCommitEntry[];
  loadingHistory: boolean;
  expandedCommit: string | null;
  onExpandedCommitChange: (oid: string | null) => void;
  highlightedSourceId: string | null;
  onSelectPage: (id: string) => void;
  t: TranslateFn;
  formatDateTime: (value: string | number | Date, options?: Intl.DateTimeFormatOptions) => string;
  formatNumber: (value: number) => string;
}

export function WikiRightDrawer({
  drawerTab,
  onDrawerTabChange,
  pageDetail,
  selectedId,
  pagesById,
  graph,
  loadingGraph,
  commits,
  loadingHistory,
  expandedCommit,
  onExpandedCommitChange,
  highlightedSourceId,
  onSelectPage,
  t,
  formatDateTime,
  formatNumber,
}: WikiRightDrawerProps) {
  return (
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
            onClick={() => onDrawerTabChange("graph")}
            className="segmented-item flex-1 justify-center"
          >
            <Network size={12} />
            <span>{t("wiki.drawer.graph")}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={drawerTab === "sources"}
            onClick={() => onDrawerTabChange("sources")}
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
            onClick={() => onDrawerTabChange("history")}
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
              onSelectPage={onSelectPage}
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
                      onClick={() => onExpandedCommitChange(expanded ? null : c.oid)}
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
  );
}
