import { ChevronRight } from "lucide-react";
import type { TranslateFn } from "../i18n";
import type { FeedItem } from "../lib/types";
import { formatAge } from "./feedMarkdownFormat";

interface ScoringDetailsAccordionProps {
  item: FeedItem;
  hideScores: boolean;
  rankScore: number;
  actionsDisabled: boolean;
  onOpenExternal: (url: string) => void;
  t: TranslateFn;
}

export function ScoringDetailsAccordion({
  item,
  hideScores,
  rankScore,
  actionsDisabled,
  onOpenExternal,
  t,
}: ScoringDetailsAccordionProps) {
  const profileReason = item.profile_reason?.trim() ?? "";
  const profileTags = item.tags ?? [];
  const topics = item.topics ?? [];
  const keywords = item.keywords ?? [];
  const claims = item.claims ?? [];
  const innovation = item.innovation?.trim() ?? "";
  const clusterRelated = item.cluster_related ?? [];
  const hasStructuredFeatures =
    topics.length > 0 || keywords.length > 0 || claims.length > 0 || innovation.length > 0;
  const showScoreBasis =
    !hideScores || profileReason.length > 0 || profileTags.length > 0 || hasStructuredFeatures;

  const scoreBreakdown: Array<{ label: string; value: string }> = [
    ...(item.score_quality !== null ? [{ label: t("reader.detail.score.quality"), value: `${(item.score_quality * 100).toFixed(0)}` }] : []),
    ...(item.score_local_interest !== null ? [{ label: t("shell.score.local_interest"), value: `${(item.score_local_interest * 100).toFixed(0)}` }] : []),
    ...(item.score_llm_semantic !== null ? [{ label: t("shell.score.llm_semantic"), value: `${(item.score_llm_semantic * 100).toFixed(0)}` }] : []),
    ...(item.score_info_gain !== null ? [{ label: t("shell.score.info_gain"), value: `${(item.score_info_gain * 100).toFixed(0)}` }] : []),
    ...(item.score_explore !== null ? [{ label: t("reader.detail.score.explore"), value: `${(item.score_explore * 100).toFixed(0)}` }] : []),
    ...(item.score_freshness !== null ? [{ label: t("shell.score.time_decay"), value: item.score_freshness.toFixed(2) }] : []),
    ...(item.score_penalty !== null && item.score_penalty > 0
      ? [{ label: t("reader.detail.score.penalty"), value: `-${(item.score_penalty * 100).toFixed(0)}` }]
      : []),
    { label: t("reader.detail.score.composite"), value: `${(rankScore * 100).toFixed(0)}` },
  ];

  const rawSubScores: Array<{ label: string; value: string }> = [
    ...(item.quality_score_10 !== null ? [{ label: t("reader.detail.rawScore.quality10"), value: item.quality_score_10.toFixed(1) }] : []),
    ...(item.importance_score_10 !== null ? [{ label: t("reader.detail.rawScore.importance10"), value: item.importance_score_10.toFixed(1) }] : []),
    ...(item.originality_score_10 !== null ? [{ label: t("reader.detail.rawScore.originality10"), value: item.originality_score_10.toFixed(1) }] : []),
    ...(item.info_gain_score_10 !== null ? [{ label: t("reader.detail.rawScore.infoGain10"), value: item.info_gain_score_10.toFixed(1) }] : []),
  ];

  return (
    <>
      {showScoreBasis && (
        <details
          className="group mb-3 rounded-[6px] border"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
          }}
        >
          <summary
            className="flex items-center gap-1.5 px-3 py-1.5 text-[12px] font-medium"
            style={{ color: "var(--ink-secondary)" }}
          >
            <ChevronRight
              size={12}
              className="shrink-0 transition-transform group-open:rotate-90"
            />
            <span>{t("reader.detail.basis.title")}</span>
          </summary>
          <div
            className="selectable space-y-2 border-t px-3 py-2.5 text-[12px]"
            style={{ borderColor: "var(--border)", color: "var(--ink-secondary)" }}
          >
            {profileReason && (
              <div className="leading-relaxed" style={{ color: "var(--ink)" }}>
                {profileReason}
              </div>
            )}
            {topics.length > 0 && (
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("reader.detail.basis.topics")}
                </span>
                {topics.map((topic) => (
                  <span
                    key={topic}
                    className="rounded-[3px] px-1.5 py-[1px] text-[11px] font-medium"
                    style={{
                      backgroundColor: "var(--accent-soft)",
                      color: "var(--accent)",
                    }}
                  >
                    {topic}
                  </span>
                ))}
              </div>
            )}
            {keywords.length > 0 && (
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("reader.detail.basis.keywords")}
                </span>
                {keywords.map((kw) => (
                  <span
                    key={kw}
                    className="rounded-[3px] border px-1.5 py-[1px] text-[11px]"
                    style={{
                      borderColor: "var(--border-strong)",
                      backgroundColor: "var(--bg-surface)",
                      color: "var(--ink-secondary)",
                    }}
                  >
                    {kw}
                  </span>
                ))}
              </div>
            )}
            {profileTags.length > 0 && (
              <div className="flex flex-wrap gap-1.5">
                {profileTags.map((tag, idx) => (
                  <span
                    key={`${tag}-${idx}`}
                    className="rounded-[3px] border px-1.5 py-[1px] text-[11px]"
                    style={{
                      borderColor: "var(--border-strong)",
                      backgroundColor: "var(--bg-surface)",
                      color: "var(--ink-secondary)",
                    }}
                  >
                    {tag}
                  </span>
                ))}
              </div>
            )}
            {claims.length > 0 && (
              <div className="space-y-1">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("reader.detail.basis.claims")}
                </div>
                <ul className="m-0 list-disc space-y-0.5 pl-4 text-[11.5px]" style={{ color: "var(--ink)" }}>
                  {claims.map((claim, idx) => (
                    <li key={idx}>{claim}</li>
                  ))}
                </ul>
              </div>
            )}
            {innovation && (
              <div className="text-[11.5px] leading-relaxed" style={{ color: "var(--ink)" }}>
                <span style={{ color: "var(--ink-muted)" }}>
                  {t("reader.detail.basis.innovation")}
                </span>
                {innovation}
              </div>
            )}
            {!hideScores && (
              <div className="space-y-1 text-[11.5px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  {scoreBreakdown.map((entry) => (
                    <span key={entry.label}>
                      {entry.label}{" "}
                      <strong className="font-medium" style={{ color: "var(--ink-secondary)" }}>
                        {entry.value}
                      </strong>
                    </span>
                  ))}
                </div>
                {rawSubScores.length > 0 && (
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                    {rawSubScores.map((entry) => (
                      <span key={entry.label}>
                        {entry.label} {entry.value}
                      </span>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>
        </details>
      )}

      {clusterRelated.length > 0 && (
        <details
          className="group mb-4 rounded-[6px] border"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
          }}
        >
          <summary
            className="flex items-center gap-1.5 px-3 py-1.5 text-[12px] font-medium"
            style={{ color: "var(--ink-secondary)" }}
          >
            <ChevronRight
              size={12}
              className="shrink-0 transition-transform group-open:rotate-90"
            />
            <span>
              {t("reader.detail.cluster.otherCoverage", { count: clusterRelated.length })}
            </span>
          </summary>
          <ul
            className="selectable m-0 list-none space-y-1.5 border-t px-3 py-2 text-[12px]"
            style={{ borderColor: "var(--border)" }}
          >
            {clusterRelated.map((rel) => {
              const relTitle = rel.translated_title || rel.title;
              const relSource = rel.source_title || rel.platform;
              const isHttp =
                rel.canonical_url.startsWith("http://") ||
                rel.canonical_url.startsWith("https://");
              return (
                <li key={rel.id} className="flex items-baseline justify-between gap-2 leading-snug">
                  {isHttp ? (
                    <a
                      href={rel.canonical_url}
                      title={rel.canonical_url}
                      onClick={(e) => {
                        e.preventDefault();
                        if (!actionsDisabled) onOpenExternal(rel.canonical_url);
                      }}
                      className="min-w-0 flex-1 truncate underline-offset-2 hover:underline"
                      style={{ color: "var(--accent)" }}
                    >
                      {relTitle}
                    </a>
                  ) : (
                    <span className="min-w-0 flex-1 truncate" title={relTitle} style={{ color: "var(--ink)" }}>
                      {relTitle}
                    </span>
                  )}
                  <span className="shrink-0 text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                    {relSource} · {formatAge(rel.published_at, t)}
                  </span>
                </li>
              );
            })}
          </ul>
        </details>
      )}
    </>
  );
}
