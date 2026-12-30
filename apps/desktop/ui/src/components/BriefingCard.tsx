import { ChevronDown, ChevronRight, Sparkles } from "lucide-react";
import type { TranslateFn, TranslationKey } from "../i18n";
import type { FeedItem } from "../lib/types";
import { formatEnrichmentMarkdown, parseMethodologyInsight } from "./feedMarkdownFormat";
import { MarkdownView } from "./MarkdownView";

const EPISTEMIC_TAG_LABELS: Record<string, { labelKey: TranslationKey; color: string; bg: string }> = {
  FACT: { labelKey: "reader.epistemic.fact", color: "var(--layer-fact)", bg: "var(--layer-fact-bg)" },
  EXT_VIEW: { labelKey: "reader.epistemic.ext", color: "var(--layer-ext)", bg: "var(--layer-ext-bg)" },
  MY_STANCE: { labelKey: "reader.epistemic.stance", color: "var(--layer-stance)", bg: "var(--layer-stance-bg)" },
  AI_INFERENCE: { labelKey: "reader.epistemic.infer", color: "var(--layer-infer)", bg: "var(--layer-infer-bg)" },
};

interface BriefingCardProps {
  item: FeedItem;
  digestExpanded: boolean;
  onToggleDigest: () => void;
  actionsDisabled: boolean;
  onOpenExternal: (url: string) => void;
  t: TranslateFn;
}

export function BriefingCard({
  item,
  digestExpanded,
  onToggleDigest,
  actionsDisabled,
  onOpenExternal,
  t,
}: BriefingCardProps) {
  const enrichmentBlocks = item.enrichment?.blocks ?? [];
  const enrichmentSources = item.enrichment?.sources ?? [];
  const hasEnrichmentBlocks = enrichmentBlocks.length > 0;
  const showRecommendReason = item.recommend_reason.trim().length > 0;
  const showSummary = !hasEnrichmentBlocks && item.summary_md.trim().length > 0;
  const showMethodology = item.methodology_notes.length > 0;

  if (!showRecommendReason && !hasEnrichmentBlocks && !showSummary && !showMethodology) {
    return null;
  }

  return (
    <section
      aria-label={t("reader.detail.digest.aria")}
      className="mb-5 overflow-hidden rounded-[6px] border"
      style={{
        borderColor: "color-mix(in srgb, var(--accent) 30%, var(--border))",
        backgroundColor: "var(--bg-canvas)",
      }}
    >
      <div
        className="flex items-center justify-between gap-2 px-3.5 py-2"
        style={{
          borderBottom: digestExpanded ? "1px solid var(--border)" : undefined,
        }}
      >
        <button
          type="button"
          onClick={onToggleDigest}
          aria-expanded={digestExpanded}
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left text-[12.5px] font-semibold"
          style={{ color: "var(--ink)" }}
        >
          <Sparkles size={13} style={{ color: "var(--accent)", flexShrink: 0 }} />
          <span>{t("reader.detail.digest.title")}</span>
          {!digestExpanded && showRecommendReason && (
            <span
              className="ml-1 truncate font-normal"
              title={item.recommend_reason}
              style={{ color: "var(--ink-muted)" }}
            >
              — {item.recommend_reason}
            </span>
          )}
        </button>
        <button
          type="button"
          onClick={onToggleDigest}
          className="btn-base btn-ghost btn-sm text-[11.5px]"
        >
          {digestExpanded ? (
            <>
              <ChevronDown size={12} />
              <span>{t("reader.detail.digest.collapse")}</span>
            </>
          ) : (
            <>
              <ChevronRight size={12} />
              <span>{t("reader.detail.digest.expand")}</span>
            </>
          )}
        </button>
      </div>

      {digestExpanded && (
        <div className="space-y-3.5 px-3.5 py-3">
          {showRecommendReason && (
            <div
              className="selectable rounded-[5px] border-l-[3px] px-3 py-2 text-[12.5px] leading-relaxed"
              style={{
                borderLeftColor: "var(--accent)",
                backgroundColor: "var(--accent-soft)",
                color: "var(--ink)",
              }}
            >
              <span className="font-semibold" style={{ color: "var(--accent)" }}>
                {t("reader.detail.digest.recommendReason")}
              </span>
              {item.recommend_reason}
            </div>
          )}

          {hasEnrichmentBlocks ? (
            <div className="space-y-3">
              {enrichmentBlocks.map((block) => (
                <div key={block.id}>
                  <h3 className="mb-1 text-[12.5px] font-semibold">{block.title}</h3>
                  <MarkdownView
                    markdown={formatEnrichmentMarkdown(block.content)}
                    className="prose-article"
                  />
                </div>
              ))}
              {enrichmentSources.length > 0 && (
                <details
                  className="group rounded-[5px] border"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-surface)",
                  }}
                >
                  <summary
                    className="flex items-center gap-1.5 px-2.5 py-1 text-[11.5px] font-medium"
                    style={{ color: "var(--ink-secondary)" }}
                  >
                    <ChevronRight
                      size={12}
                      className="shrink-0 transition-transform group-open:rotate-90"
                    />
                    <span>
                      {t("reader.detail.digest.references", { count: enrichmentSources.length })}
                    </span>
                  </summary>
                  <ul
                    className="selectable m-0 list-none space-y-1 border-t px-2.5 py-2 text-[11.5px]"
                    style={{ borderColor: "var(--border)" }}
                  >
                    {enrichmentSources.map((src) => {
                      const isHttpUrl =
                        src.url.startsWith("http://") || src.url.startsWith("https://");
                      const label = `[${src.id}] ${src.title || src.url}`;
                      return (
                        <li key={src.id} className="leading-snug">
                          {isHttpUrl ? (
                            <a
                              href={src.url}
                              title={src.url}
                              onClick={(e) => {
                                e.preventDefault();
                                if (!actionsDisabled) {
                                  onOpenExternal(src.url);
                                }
                              }}
                              className="underline-offset-2 hover:underline"
                              style={{ color: "var(--accent)" }}
                            >
                              {label}
                            </a>
                          ) : (
                            <span style={{ color: "var(--ink-secondary)" }}>{label}</span>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                </details>
              )}
            </div>
          ) : (
            showSummary && (
              <div>
                <h3 className="mb-1 text-[12.5px] font-semibold">
                  {t("reader.detail.digest.summaryTitle")}
                </h3>
                <MarkdownView markdown={item.summary_md} className="prose-article" />
              </div>
            )
          )}

          {showMethodology && (
            <div>
              <h3 className="mb-1.5 flex items-center gap-1.5 text-[12.5px] font-semibold">
                <Sparkles size={12} style={{ color: "var(--layer-infer)" }} />
                <span>{t("reader.detail.digest.methodologyTitle")}</span>
              </h3>
              <div className="space-y-1.5">
                {item.methodology_notes.map((note, idx) => {
                  const segments = parseMethodologyInsight(note.insight);
                  return (
                    <div
                      key={idx}
                      className="selectable rounded-r-[5px] border-l-[3px] px-3 py-1.5 text-[12.5px] leading-relaxed"
                      style={{
                        borderLeftColor: "var(--layer-infer)",
                        backgroundColor: "var(--layer-infer-bg)",
                      }}
                    >
                      <span className="font-semibold" style={{ color: "var(--layer-infer)" }}>
                        {t("reader.detail.digest.methodLabel", { method: note.method })}
                      </span>
                      {segments.map((seg, sIdx) => {
                        const badge = seg.tag ? EPISTEMIC_TAG_LABELS[seg.tag] : null;
                        return (
                          <span key={sIdx} className={sIdx > 0 ? "ml-1.5" : undefined}>
                            {badge && (
                              <span
                                className="mr-1 inline-block rounded-[3px] px-1.5 py-[0.5px] align-baseline text-[10.5px] font-medium"
                                style={{
                                  color: badge.color,
                                  backgroundColor: "var(--bg-surface)",
                                  border: `1px solid color-mix(in srgb, ${badge.color} 35%, transparent)`,
                                }}
                              >
                                {t(badge.labelKey)}
                              </span>
                            )}
                            <span>{seg.text}</span>
                          </span>
                        );
                      })}
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
