import { lazy, Suspense, useEffect, useMemo, useRef, useState, type RefObject } from "react";
import {
  Check,
  Copy,
  ExternalLink,
  FileText,
  Languages,
  Maximize2,
  Minimize2,
} from "lucide-react";
import { useI18n } from "../i18n";
import { useContentProfileNames } from "../lib/contentProfiles";
import type { FeedComment, FeedItem, VoteStateDto } from "../lib/types";
import { ArticleFeedbackBar } from "./ArticleFeedbackBar";
import { BriefingCard } from "./BriefingCard";
import {
  deriveConciseHeadline,
  formatAge,
  formatRawArticleMarkdown,
  isYoutubeItem,
} from "./feedMarkdownFormat";
import { ScoringDetailsAccordion } from "./ScoringDetailsAccordion";

export { deriveConciseHeadline, formatAge, formatRawArticleMarkdown };

const MarkdownView = lazy(() => import("./MarkdownView").then((m) => ({ default: m.MarkdownView })));

export interface FeedDetailPaneProps {
  item: FeedItem | null;
  loading?: boolean;
  emptyText: string;
  actionsDisabled?: boolean;
  hydrating: boolean;
  translating: boolean;
  loadingComments: boolean;
  submitting: boolean;
  comments?: FeedComment[];
  scrollContainerRef?: RefObject<HTMLDivElement | null>;
  onHydrate: (parseArxivPdf: boolean) => void;
  onTranslate: () => void;
  onLoadComments: () => void;
  onFeedback: (item: FeedItem, action: VoteStateDto, note?: string) => void;
  onToggleBookmark?: (item: FeedItem) => void;
  onBlockSource?: (item: FeedItem) => void;
  onBlockTopic?: (item: FeedItem, topic: string) => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferToStudio?: (item: FeedItem) => void;
  onOpenFilterLog?: (item: FeedItem) => void;
  onOpenExternal: (url: string) => void;
  onCopyLink?: (url: string) => void;
  zenMode?: boolean;
  onToggleZenMode?: () => void;
  langToggleSeq?: number;
}

export function FeedDetailPane({
  item,
  loading = false,
  emptyText,
  actionsDisabled = false,
  hydrating,
  translating,
  loadingComments: _loadingComments,
  submitting,
  comments,
  scrollContainerRef,
  onHydrate,
  onTranslate,
  onLoadComments: _onLoadComments,
  onFeedback,
  onToggleBookmark,
  onBlockSource,
  onBlockTopic,
  onAskPiWithFeed,
  onTransferToStudio,
  onOpenFilterLog,
  onOpenExternal,
  onCopyLink,
  zenMode = false,
  onToggleZenMode,
  langToggleSeq = 0,
}: FeedDetailPaneProps) {
  const { t, locale } = useI18n();
  const [copiedLink, setCopiedLink] = useState(false);
  const profileNames = useContentProfileNames(locale);
  const itemId = item?.id ?? null;
  const hasTranslation = Boolean(item?.translated_text);
  const [viewLang, setViewLang] = useState<"zh" | "orig">(hasTranslation ? "zh" : "orig");
  const [digestExpanded, setDigestExpanded] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem("ideadig-digest-collapsed") !== "1";
    } catch {
      return true;
    }
  });
  const lastLangToggleSeqRef = useRef(langToggleSeq);

  useEffect(() => {
    setViewLang(hasTranslation ? "zh" : "orig");
  }, [itemId, hasTranslation]);

  useEffect(() => {
    if (langToggleSeq === lastLangToggleSeqRef.current) return;
    lastLangToggleSeqRef.current = langToggleSeq;
    if (hasTranslation) {
      setViewLang((prev) => (prev === "zh" ? "orig" : "zh"));
    }
  }, [langToggleSeq, hasTranslation]);

  const toggleDigest = () => {
    setDigestExpanded((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem("ideadig-digest-collapsed", next ? "0" : "1");
      } catch {
        // non-fatal
      }
      return next;
    });
  };

  const showingZh = viewLang === "zh" && hasTranslation;
  const activeMarkdown = showingZh ? (item?.translated_text ?? "") : (item?.raw_text ?? "");
  const itemPlatform = item?.platform;
  const formattedRawText = useMemo(
    () => formatRawArticleMarkdown(activeMarkdown, itemPlatform),
    [activeMarkdown, itemPlatform]
  );
  if (!item) {
    return (
      <div
        className="flex min-w-0 flex-1 flex-col overflow-hidden"
        style={{ backgroundColor: "var(--bg-surface)" }}
      >
        <div
          className="flex flex-1 items-center justify-center text-[13px]"
          style={{ color: "var(--ink-muted)" }}
        >
          {loading ? t("reader.detail.loading") : emptyText}
        </div>
      </div>
    );
  }

  const rankScore = item.rank_score ?? 0;
  const infoGainScore =
    item.score_info_gain ?? (item.info_gain_score_10 !== null ? item.info_gain_score_10 / 10 : 0);
  const hideScores = (item.is_bookmark || !item.in_pool) && rankScore <= 0 && infoGainScore <= 0;
  const profileLabel = item.profile_id
    ? (profileNames[item.profile_id] ?? item.profile_id)
    : null;
  const qualityDisplay =
    typeof item.quality_10 === "number" && Number.isFinite(item.quality_10)
      ? item.quality_10
      : typeof item.profile_score === "number" && Number.isFinite(item.profile_score)
        ? item.profile_score
        : null;
  const hasExternalUrl =
    item.canonical_url.startsWith("http://") || item.canonical_url.startsWith("https://");
  const conciseOriginalTitle = deriveConciseHeadline(item.title);
  const displayTitle = showingZh
    ? deriveConciseHeadline(item.translated_title || conciseOriginalTitle)
    : conciseOriginalTitle;
  const showOriginalSubtitle =
    showingZh &&
    Boolean(item.translated_title) &&
    conciseOriginalTitle.length > 0 &&
    item.translated_title!.trim() !== conciseOriginalTitle.trim();
  const needsTranscribe = !item.full_text_fetched && isYoutubeItem(item);
  const qualityScore100 =
    item.score_quality !== null && Number.isFinite(item.score_quality)
      ? Math.round(item.score_quality * 100)
      : qualityDisplay !== null
        ? Math.round(qualityDisplay * 10)
        : null;
  const rankScore100 = Math.round(rankScore * 100);
  const infoGain100 = Math.round(infoGainScore * 100);
  const showTopActionBar =
    hasExternalUrl ||
    hasTranslation ||
    item.can_translate ||
    item.is_arxiv ||
    !item.full_text_fetched ||
    Boolean(onToggleZenMode);

  return (
    <div
      className="flex min-w-0 flex-1 flex-col overflow-hidden"
      style={{ backgroundColor: "var(--bg-surface)" }}
    >
      <div
        ref={scrollContainerRef}
        key={item.id}
        className="scroll-region flex-1 px-6 py-5"
        style={{ opacity: loading ? 0.65 : 1 }}
      >
        <article className={`mx-auto ${zenMode ? "max-w-[780px]" : "max-w-[720px]"} [overflow-wrap:anywhere]`}>
          <div
            className="mb-2 flex flex-wrap items-center gap-2 text-[12px] tabular-nums"
            style={{ color: "var(--ink-muted)" }}
          >
            <span className="font-medium uppercase" style={{ color: "var(--ink-secondary)" }}>
              {item.platform}
            </span>
            {item.author && <span>· {item.author}</span>}
            <span>· {formatAge(item.published_at, t)}</span>
            {!hideScores && (
              <>
                {profileLabel && (
                  <span
                    className="rounded-[3px] px-1.5 py-[1px] text-[11px] font-medium"
                    style={{
                      backgroundColor: "var(--accent-soft)",
                      color: "var(--accent)",
                    }}
                  >
                    {profileLabel}
                  </span>
                )}
                <span title={t("reader.detail.meta.rankScoreTitle")}>
                  {t("reader.detail.meta.rankScore", { score: rankScore100 })}
                </span>
                {qualityScore100 !== null && (
                  <span title={t("reader.detail.meta.qualityScoreTitle")}>
                    {t("reader.detail.meta.qualityScore", { score: qualityScore100 })}
                  </span>
                )}
                <span title={t("reader.detail.meta.infoGainTitle")}>
                  {t("reader.detail.meta.infoGain", { score: infoGain100 })}
                </span>
              </>
            )}
            {item.effective_read && (
              <span style={{ color: "var(--success)" }}>{t("reader.detail.meta.effectiveRead")}</span>
            )}
            {item.is_bookmark && (
              <span style={{ color: "var(--accent)" }}>{t("reader.detail.meta.externalBookmark")}</span>
            )}
            {item.cluster_sources.length > 1 && (
              <span>
                {t("reader.detail.meta.clusterSources", { sources: item.cluster_sources.join(" / ") })}
              </span>
            )}
          </div>

          <h2
            className="selectable text-[18px] font-semibold tracking-tight"
            style={{
              lineHeight: 1.38,
              color: "var(--ink)",
              marginBottom: showOriginalSubtitle ? "4px" : "14px",
            }}
          >
            {displayTitle}
          </h2>
          {showOriginalSubtitle && (
            <div
              className="selectable mb-3.5 text-[12px] leading-snug"
              style={{ color: "var(--ink-muted)" }}
            >
              {conciseOriginalTitle}
            </div>
          )}

          <Suspense fallback={<div role="status">{t("reader.detail.typesetting")}</div>}>
            {/* Top action bar */}
            {showTopActionBar && (
              <div
                className="mb-3.5 flex flex-wrap items-center justify-between gap-2 border-b pb-2.5"
                style={{ borderColor: "var(--border)" }}
              >
                <div className="flex flex-wrap items-center gap-2.5">
                  {hasExternalUrl && (
                    <>
                      <a
                        href={item.canonical_url}
                        title={t("reader.detail.action.openOriginalTitle", { url: item.canonical_url })}
                        onClick={(e) => {
                          e.preventDefault();
                          if (!actionsDisabled) {
                            onOpenExternal(item.canonical_url);
                          }
                        }}
                        className="inline-flex items-center gap-1 text-[12.5px] font-medium underline-offset-2 hover:underline"
                        style={{ color: "var(--accent)" }}
                      >
                        <span>{t("reader.detail.action.openOriginal")}</span>
                        <ExternalLink size={12} />
                      </a>
                      {onCopyLink && (
                        <button
                          type="button"
                          onClick={() => {
                            onCopyLink(item.canonical_url);
                            setCopiedLink(true);
                            window.setTimeout(() => setCopiedLink(false), 1600);
                          }}
                          title={t("reader.detail.action.copyLinkTitle")}
                          className="btn-base btn-ghost btn-sm px-1.5 text-[11.5px]"
                        >
                          {copiedLink ? <Check size={12} style={{ color: "var(--success)" }} /> : <Copy size={12} />}
                          <span>
                            {copiedLink
                              ? t("reader.detail.action.copied")
                              : t("reader.detail.action.copyLink")}
                          </span>
                        </button>
                      )}
                    </>
                  )}

                  {hasTranslation ? (
                    <div
                      className="segmented"
                      role="tablist"
                      aria-label={t("reader.detail.action.langSwitchAria")}
                      title={t("reader.detail.action.langSwitchTitle")}
                    >
                      <button
                        type="button"
                        role="tab"
                        aria-selected={showingZh}
                        onClick={() => setViewLang("zh")}
                        className="segmented-item"
                      >
                        {t("reader.detail.action.translatedView")}
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={!showingZh}
                        onClick={() => setViewLang("orig")}
                        className="segmented-item"
                      >
                        {t("reader.detail.action.originalView")}
                      </button>
                    </div>
                  ) : (
                    item.can_translate && (
                      <button
                        type="button"
                        disabled={actionsDisabled || translating || hydrating}
                        onClick={onTranslate}
                        title={t("reader.detail.action.translateTitle")}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <Languages size={12} />
                        <span>
                          {translating
                            ? needsTranscribe
                              ? t("reader.detail.action.transcribingAndTranslating")
                              : t("reader.detail.action.translating")
                            : needsTranscribe
                              ? t("reader.detail.action.transcribeAndTranslate")
                              : t("reader.detail.action.translateFullText")}
                        </span>
                        <kbd className="kbd-hint">T</kbd>
                      </button>
                    )
                  )}
                </div>

                {(item.is_arxiv || !item.full_text_fetched || onToggleZenMode) && (
                  <div className="flex items-center gap-2">
                    {item.is_arxiv && (
                      <button
                        type="button"
                        disabled={actionsDisabled || hydrating || translating}
                        onClick={() => onHydrate(true)}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <FileText size={12} />
                        <span>
                          {hydrating
                            ? t("reader.detail.action.parsingPdf")
                            : t("reader.detail.action.parsePdf")}
                        </span>
                      </button>
                    )}
                    {!item.full_text_fetched && !item.is_arxiv && (
                      <button
                        type="button"
                        disabled={actionsDisabled || hydrating || translating}
                        onClick={() => onHydrate(false)}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <FileText size={12} />
                        <span>
                          {hydrating
                            ? t("reader.detail.action.fetchingFullText")
                            : t("reader.detail.action.fetchFullText")}
                        </span>
                      </button>
                    )}
                    {onToggleZenMode && (
                      <button
                        type="button"
                        onClick={onToggleZenMode}
                        title={
                          zenMode
                            ? t("reader.detail.action.exitZenTitle")
                            : t("reader.detail.action.enterZenTitle")
                        }
                        className={`btn-base btn-sm ${zenMode ? "btn-primary" : "btn-ghost"}`}
                      >
                        {zenMode ? <Minimize2 size={12} /> : <Maximize2 size={12} />}
                        <span>
                          {zenMode
                            ? t("reader.detail.action.exitZen")
                            : t("reader.detail.action.enterZen")}
                        </span>
                      </button>
                    )}
                  </div>
                )}
              </div>
            )}

            {/* Executive AI Briefing Card placed ABOVE full text (0px scroll to value!) */}
            <BriefingCard
              item={item}
              digestExpanded={digestExpanded}
              onToggleDigest={toggleDigest}
              actionsDisabled={actionsDisabled}
              onOpenExternal={onOpenExternal}
              t={t}
            />

            {/* Collapsible scoring & related coverage right below AI Briefing */}
            <ScoringDetailsAccordion
              item={item}
              hideScores={hideScores}
              rankScore={rankScore}
              actionsDisabled={actionsDisabled}
              onOpenExternal={onOpenExternal}
              t={t}
            />

            {/* Full article content */}
            <section className="mb-8">
              {formattedRawText ? (
                <MarkdownView markdown={formattedRawText} className="prose-article" />
              ) : (
                <div className="text-[13px]" style={{ color: "var(--ink-muted)" }}>
                  {t("reader.detail.body.empty")}
                </div>
              )}
            </section>

            {/* On-demand comments */}
            {comments && (
              <section className="mb-4 border-t pt-4" style={{ borderColor: "var(--border)" }}>
                <h3 className="mb-2 text-[13px] font-semibold">
                  {t("reader.detail.comments.title", { count: comments.length })}
                </h3>
                <div className="space-y-2.5">
                  {comments.map((c) => (
                    <div
                      key={c.id}
                      className="selectable border-l-2 pl-3 text-[12.5px]"
                      style={{ borderColor: "var(--border-strong)" }}
                    >
                      <div
                        className="mb-0.5 flex items-center gap-2 text-[11.5px]"
                        style={{ color: "var(--ink-muted)" }}
                      >
                        <span className="font-medium" style={{ color: "var(--ink-secondary)" }}>
                          {c.author}
                        </span>
                        {c.score !== null && <span className="tabular-nums">+{c.score}</span>}
                      </div>
                      <div style={{ color: "var(--ink)" }}>{c.body}</div>
                    </div>
                  ))}
                </div>
              </section>
            )}
          </Suspense>
        </article>
      </div>

      {/* Sticky compact single-row bottom feedback bar */}
      <ArticleFeedbackBar
        item={item}
        actionsDisabled={actionsDisabled}
        submitting={submitting}
        onFeedback={onFeedback}
        onToggleBookmark={onToggleBookmark}
        onBlockSource={onBlockSource}
        onBlockTopic={onBlockTopic}
        onAskPiWithFeed={onAskPiWithFeed}
        onTransferToStudio={onTransferToStudio}
        onOpenFilterLog={onOpenFilterLog}
        t={t}
      />
    </div>
  );
}
