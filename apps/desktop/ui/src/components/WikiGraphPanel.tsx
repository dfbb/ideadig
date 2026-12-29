import { useMemo, useState } from "react";
import { useI18n, type TranslationKey } from "../i18n";
import type { WikiEdgeRelation, WikiGraph, WikiPageSummary, WikiPageType } from "../lib/types";

interface WikiGraphPanelProps {
  graph: WikiGraph | null;
  pagesById: ReadonlyMap<string, WikiPageSummary>;
  activePageId: string | null;
  onSelectPage: (pageId: string) => void;
}

const NODE_COLORS: Record<WikiPageType, string> = {
  direction: "var(--accent)",
  concept: "var(--layer-fact)",
  claim: "var(--layer-stance)",
  digest: "var(--ink-secondary)",
  contradiction: "var(--danger)",
  opportunity: "var(--layer-infer)",
};

const NODE_LEGEND: Array<{ type: WikiPageType; labelKey: TranslationKey }> = [
  { type: "direction", labelKey: "reader.graph.node.direction" },
  { type: "claim", labelKey: "reader.graph.node.claim" },
  { type: "concept", labelKey: "reader.graph.node.concept" },
  { type: "contradiction", labelKey: "reader.graph.node.contradiction" },
  { type: "opportunity", labelKey: "reader.graph.node.opportunity" },
  { type: "digest", labelKey: "reader.graph.node.digest" },
];

const RELATION_LABEL_KEYS: Partial<Record<WikiEdgeRelation, TranslationKey>> = {
  builds_on: "reader.graph.relation.builds_on",
  supports: "reader.graph.relation.supports",
  contradicts: "reader.graph.relation.contradicts",
  inspires: "reader.graph.relation.inspires",
};

export function WikiGraphPanel({
  graph,
  pagesById,
  activePageId,
  onSelectPage,
}: WikiGraphPanelProps) {
  const { t } = useI18n();
  const [hoveredId, setHoveredId] = useState<string | null>(null);

  const layout = useMemo(() => {
    if (!graph || graph.nodes.length === 0) return { nodes: [], edges: [] };
    const width = 320;
    const height = 280;
    const cx = width / 2;
    const cy = height / 2;

    // 小图只展现当前页及最近的八个节点，完整节点仍可在下方选择。
    const neighbors = new Set<string>();
    for (const edge of graph.edges) {
      if (edge.source === activePageId) neighbors.add(edge.target);
      if (edge.target === activePageId) neighbors.add(edge.source);
    }
    const priority = (id: string) => id === activePageId ? 0 : neighbors.has(id) ? 1 : 2;
    const ordered = [...graph.nodes].sort((a, b) =>
      priority(a.id) - priority(b.id) || a.id.localeCompare(b.id)
    ).slice(0, 9);

    const positioned = ordered.map((node, index) => {
      if (index === 0) {
        return { ...node, x: cx, y: cy };
      }
      const ringCount = Math.max(1, ordered.length - 1);
      const angle = ((index - 1) / ringCount) * Math.PI * 2 - Math.PI / 2;
      const rx = 108;
      const ry = 94;
      return {
        ...node,
        x: cx + Math.cos(angle) * rx,
        y: cy + Math.sin(angle) * ry,
      };
    });

    const byId = new Map(positioned.map((n) => [n.id, n]));
    const edges = graph.edges
      .map((edge) => {
        const src = byId.get(edge.source);
        const dst = byId.get(edge.target);
        if (!src || !dst) return null;
        return { ...edge, x1: src.x, y1: src.y, x2: dst.x, y2: dst.y };
      })
      .filter((e): e is NonNullable<typeof e> => e !== null);

    return { nodes: positioned, edges };
  }, [graph, activePageId]);

  if (!graph || graph.nodes.length === 0) {
    return (
      <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
        {t("reader.graph.empty")}
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-2 p-3">
      <div
        className="overflow-hidden rounded-[6px] border"
        style={{
          backgroundColor: "var(--bg-canvas)",
          borderColor: "var(--border)",
        }}
      >
        <svg viewBox="0 0 320 280" className="block w-full">
          {layout.edges.map((edge, idx) => {
            const highlighted =
              hoveredId === edge.source ||
              hoveredId === edge.target ||
              activePageId === edge.source ||
              activePageId === edge.target;
            const isContra = edge.relation === "contradicts";
            const mx = (edge.x1 + edge.x2) / 2;
            const my = (edge.y1 + edge.y2) / 2;
            return (
              <g key={`${edge.source}-${edge.target}-${idx}`}>
                <line
                  x1={edge.x1}
                  y1={edge.y1}
                  x2={edge.x2}
                  y2={edge.y2}
                  stroke={isContra ? "var(--danger)" : "var(--border-strong)"}
                  strokeWidth={highlighted ? 1.8 : 1.1}
                  strokeDasharray={isContra ? "4 3" : undefined}
                  opacity={highlighted ? 0.95 : 0.55}
                />
                {RELATION_LABEL_KEYS[edge.relation] && (
                  <text
                    x={mx}
                    y={my - 3}
                    textAnchor="middle"
                    fontSize="9"
                    fill={isContra ? "var(--danger)" : "var(--ink-muted)"}
                  >
                    {t(RELATION_LABEL_KEYS[edge.relation]!)}
                  </text>
                )}
              </g>
            );
          })}

          {layout.nodes.map((node) => {
            const isActive = node.id === activePageId;
            const isHover = node.id === hoveredId;
            const stroke = NODE_COLORS[node.page_type] ?? "var(--accent)";
            const chars = Array.from(node.title);
            const max = isActive ? 12 : layout.nodes.length > 6 ? 8 : 10;
            const shortTitle = chars.length > max ? `${chars.slice(0, max).join("")}…` : node.title;
            return (
              <g
                key={node.id}
                onClick={() => onSelectPage(node.id)}
                onMouseEnter={() => setHoveredId(node.id)}
                onMouseLeave={() => setHoveredId(null)}
                role="button"
                aria-label={node.title}
                onFocus={() => setHoveredId(node.id)}
                onBlur={() => setHoveredId(null)}
                tabIndex={0}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    onSelectPage(node.id);
                  }
                }}
              >
                <title>{node.title}</title>
                <circle
                  cx={node.x}
                  cy={node.y}
                  r={isActive ? 11 : isHover ? 9.5 : 8}
                  fill={isActive ? stroke : "var(--bg-surface)"}
                  stroke={stroke}
                  strokeWidth={isActive ? 2.5 : 1.8}
                />
                <text
                  x={node.x}
                  y={node.y + 21}
                  textAnchor="middle"
                  fontSize="10"
                  fontWeight={isActive ? 600 : 400}
                  fill="var(--ink)"
                >
                  {shortTitle}
                </text>
              </g>
            );
          })}
        </svg>
      </div>

      {/* Compact node-type color legend */}
      <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
        {NODE_LEGEND.map((item) => (
          <span key={item.type} className="inline-flex items-center gap-1">
            <span
              className="inline-block h-1.5 w-1.5 rounded-full"
              style={{ backgroundColor: NODE_COLORS[item.type] }}
            />
            <span>{t(item.labelKey)}</span>
          </span>
        ))}
      </div>

      {/* Node list for reliable keyboard access */}
      <div className="space-y-1">
        <div className="text-[11px] font-medium" style={{ color: "var(--ink-muted)" }}>
          {t("reader.graph.summaryNodes", { count: graph.nodes.length })} · {t("reader.graph.summaryEdges", { count: graph.edges.length })}
          {graph.nodes.length > layout.nodes.length && ` · ${t("reader.graph.summaryShown", { count: layout.nodes.length })}`}
        </div>
        {graph.nodes.map((node) => {
          const confidence = pagesById.get(node.id)?.confidence ?? node.confidence;
          return (
          <button
            key={node.id}
            type="button"
            aria-selected={node.id === activePageId}
            onClick={() => onSelectPage(node.id)}
            className="list-row flex w-full items-center justify-between rounded-[4px] px-2 py-1 text-left text-[12px]"
          >
            <span className="flex min-w-0 items-center gap-1.5">
              <span
                className="inline-block h-2 w-2 shrink-0 rounded-full"
                style={{ backgroundColor: NODE_COLORS[node.page_type] }}
              />
              <span className="truncate" title={node.title}>{node.title}</span>
            </span>
            {confidence != null && (
              <span
                className="shrink-0 pl-1.5 text-[10.5px] tabular-nums"
                style={{ color: "var(--ink-muted)" }}
                title={t("reader.graph.confidenceTitle")}
              >
                {t("reader.graph.confidenceLabel", { pct: Math.round(confidence * 100) })}
              </span>
            )}
          </button>
          );
        })}
      </div>
    </div>
  );
}
