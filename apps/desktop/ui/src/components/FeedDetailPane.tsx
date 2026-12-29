import { lazy, Suspense, useEffect, useMemo, useRef, useState, type RefObject } from "react";
import {
  Ban,
  Bookmark,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  FileSearch,
  FileText,
  Languages,
  Maximize2,
  MessageSquarePlus,
  Minimize2,
  MoreHorizontal,
  PenTool,
  Sparkles,
  ThumbsDown,
  ThumbsUp,
  XCircle,
} from "lucide-react";
import { defaultZhTranslator, useI18n, type TranslateFn, type TranslationKey } from "../i18n";
import { useContentProfileNames } from "../lib/contentProfiles";
import type { VoteStateDto } from "../lib/bindings";
import type { FeedComment, FeedItem } from "../lib/types";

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

export function formatAge(iso: string | null, t: TranslateFn = defaultZhTranslator): string {
  if (!iso) return t("reader.age.recent");
  const trimmed = iso.trim();
  const ts = /^\d{9,11}(?:\.\d+)?$/.test(trimmed)
    ? Number(trimmed) * 1000
    : /^\d{12,14}$/.test(trimmed)
      ? Number(trimmed)
      : Date.parse(trimmed);
  if (Number.isNaN(ts)) return trimmed;
  const hours = Math.max(0, Math.round((Date.now() - ts) / 3600000));
  if (hours < 1) return t("reader.age.justNow");
  if (hours < 24) return t("reader.age.hoursAgo", { count: hours });
  return t("reader.age.daysAgo", { count: Math.round(hours / 24) });
}

export function deriveConciseHeadline(rawTitle: string): string {
  const trimmed = rawTitle.trim();
  if (!trimmed) return "";
  if (!trimmed.includes("\n") && trimmed.length <= 120) {
    return trimmed;
  }
  const firstLine =
    trimmed
      .split(/\r?\n/)
      .map((line) =>
        line
          .trim()
          .replace(/!\[[^\]]*\]\([^)]+\)/g, "")
          .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
          .replace(/^[>#*\s]+/, "")
          .replace(/\*\*|__/g, "")
          .trim()
      )
      .find((line) => line.length > 0 && line !== "---" && line !== "***") ?? trimmed;
  return firstLine.length > 88 ? `${firstLine.slice(0, 88)}…` : firstLine;
}

const EPISTEMIC_TAG_LABELS: Record<string, { labelKey: TranslationKey; color: string; bg: string }> = {
  FACT: { labelKey: "reader.epistemic.fact", color: "var(--layer-fact)", bg: "var(--layer-fact-bg)" },
  EXT_VIEW: { labelKey: "reader.epistemic.ext", color: "var(--layer-ext)", bg: "var(--layer-ext-bg)" },
  MY_STANCE: { labelKey: "reader.epistemic.stance", color: "var(--layer-stance)", bg: "var(--layer-stance-bg)" },
  AI_INFERENCE: { labelKey: "reader.epistemic.infer", color: "var(--layer-infer)", bg: "var(--layer-infer-bg)" },
};

function parseMethodologyInsight(raw: string): Array<{ tag?: string; text: string }> {
  const cleaned = raw.trim();
  if (!cleaned) return [];
  const parts: Array<{ tag?: string; text: string }> = [];
  const re = /\[(FACT|EXT_VIEW|MY_STANCE|AI_INFERENCE)\]\s*/g;
  let lastIndex = 0;
  let pendingTag: string | undefined;
  let match: RegExpExecArray | null;
  while ((match = re.exec(cleaned)) !== null) {
    const chunk = cleaned.slice(lastIndex, match.index).trim();
    if (chunk) parts.push({ tag: pendingTag, text: chunk });
    pendingTag = match[1];
    lastIndex = re.lastIndex;
  }
  const tail = cleaned.slice(lastIndex).trim();
  if (tail) parts.push({ tag: pendingTag, text: tail });
  return parts;
}

function formatEnrichmentMarkdown(raw: string): string {
  // Split dense inline circled-number sequences (①...②...③...) into scannable bullet lines
  const circledCount = (raw.match(/[①②③④⑤⑥⑦⑧⑨⑩]/g) ?? []).length;
  if (circledCount < 2 || raw.includes("\n- ")) return raw;
  return raw
    .replace(/\s*([①②③④⑤⑥⑦⑧⑨⑩])\s*/g, "\n- **$1** ")
    .replace(/^\n+/, "");
}

function splitLongSingleLineProse(block: string): string {
  const t = block.trim();
  if (
    t.length <= 320 ||
    t.includes("\n") ||
    t.startsWith("#") ||
    t.startsWith(">") ||
    t.startsWith("|") ||
    t.startsWith("![") ||
    t.startsWith("```") ||
    t.startsWith("~~~") ||
    /^[-*+]\s/.test(t) ||
    /^\d+[.)]\s/.test(t)
  ) {
    return block;
  }

  const paraRestored = block.replace(/([。！？!?])\s+(?=[^\s])/g, "$1\n\n");
  const subBlocks = paraRestored.split("\n\n");
  const refined: string[] = [];

  for (const sub of subBlocks) {
    if (sub.length <= 260) {
      refined.push(sub);
      continue;
    }
    let buf = "";
    for (let i = 0; i < sub.length; i += 1) {
      const ch = sub[i];
      buf += ch;
      const isCjkEnd =
        (ch === "。" || ch === "！" || ch === "？") &&
        sub[i + 1] !== "”" &&
        sub[i + 1] !== "」" &&
        sub[i + 1] !== "』" &&
        sub[i + 1] !== ")";
      const isLatinEnd =
        (ch === "." || ch === "!" || ch === "?") &&
        sub[i + 1] === " " &&
        i + 2 < sub.length &&
        /[A-Z"“‘(]/.test(sub[i + 2]);

      if (buf.length >= 170 && (isCjkEnd || isLatinEnd)) {
        refined.push(buf.trim());
        buf = "";
      }
    }
    if (buf.trim()) {
      refined.push(buf.trim());
    }
  }

  return refined.join("\n\n");
}

function isSocialHardBreakPlatform(platform?: string): boolean {
  const p = (platform ?? "").trim().toLowerCase();
  return p === "twitter" || p === "x" || p === "weibo";
}

function shouldSkipHardBreakBetween(curr: string, next: string): boolean {
  const c = curr.trim();
  const n = next.trim();
  if (!c || !n) return true;
  const cu = c.replace(/^>+\s*/, "");
  const nu = n.replace(/^>+\s*/, "");
  if (!cu || !nu) return true;
  if (cu.startsWith("#") || nu.startsWith("#")) return true;
  if (cu.startsWith("|") || nu.startsWith("|")) return true;
  if (/^(?:-\s*){3,}$|^(?:\*\s*){3,}$|^(?:_\s*){3,}$/.test(cu)) return true;
  if (/^(?:-\s*){3,}$|^(?:\*\s*){3,}$|^(?:_\s*){3,}$/.test(nu)) return true;
  if (/^(?:```|~~~)/.test(nu)) return true;
  if (/^(?:[-*+]|\d+[.)])\s/.test(nu)) return true;
  return false;
}

function preserveSocialHardBreaks(md: string): string {
  const lines = md.split("\n");
  let fenceChar = "";
  let fenceLen = 0;
  const tagged: Array<{ text: string; inFence: boolean }> = [];

  for (const rawLine of lines) {
    const unquoted = rawLine.trim().replace(/^>+\s*/, "");
    if (fenceLen > 0) {
      tagged.push({ text: rawLine, inFence: true });
      const closeRe = new RegExp(`^\\${fenceChar}{${fenceLen},}\\s*$`);
      if (closeRe.test(unquoted)) {
        fenceChar = "";
        fenceLen = 0;
      }
      continue;
    }
    const openMatch = /^(`{3,}|~{3,})/.exec(unquoted);
    if (openMatch) {
      fenceChar = openMatch[1][0];
      fenceLen = openMatch[1].length;
      tagged.push({ text: rawLine, inFence: true });
      continue;
    }
    tagged.push({ text: rawLine.replace(/[ \t]+$/, ""), inFence: false });
  }

  const out: string[] = [];
  for (let i = 0; i < tagged.length; i += 1) {
    const curr = tagged[i];
    const next = tagged[i + 1];
    if (
      !curr.inFence &&
      next &&
      !next.inFence &&
      !shouldSkipHardBreakBetween(curr.text, next.text)
    ) {
      out.push(`${curr.text}  `);
    } else {
      out.push(curr.text);
    }
  }
  return out.join("\n");
}

/**
 * Normalizes malformed inline `< img ...>` tags, restores readable paragraph breaks for
 * dense single-line prose blocks, and preserves single-line hard breaks on social posts
 * (Twitter / Weibo, both original text and translated Chinese) outside code fences & tables.
 */
export function formatRawArticleMarkdown(rawText: string, platform?: string): string {
  const normalized = rawText
    .replace(/\r\n?/g, "\n")
    .replace(
      /<\s*img\b[^>]*\bsrc=["']([^"']+)["'][^>]*>/gi,
      (_match, src: string) => `\n\n![](${src.trim()})\n\n`
    )
    .trim();

  if (!normalized) return "";

  // Split dense single-line blocks outside fenced code blocks even when images/headings follow.
  const segments: string[] = [];
  let inFence = false;
  let fenceCh = "";
  let fenceCount = 0;
  let paraBuf: string[] = [];

  const flushPara = () => {
    if (paraBuf.length === 0) return;
    const joined = paraBuf.join("\n");
    segments.push(inFence ? joined : splitLongSingleLineProse(joined));
    paraBuf = [];
  };

  for (const line of normalized.split("\n")) {
    const trimmed = line.trim();
    if (inFence) {
      paraBuf.push(line);
      const closeRe = new RegExp(`^\\${fenceCh}{${fenceCount},}\\s*$`);
      if (closeRe.test(trimmed)) {
        flushPara();
        inFence = false;
        fenceCh = "";
        fenceCount = 0;
      }
      continue;
    }
    const open = /^(`{3,}|~{3,})/.exec(trimmed);
    if (open) {
      flushPara();
      inFence = true;
      fenceCh = open[1][0];
      fenceCount = open[1].length;
      paraBuf.push(line);
      continue;
    }
    if (trimmed === "") {
      flushPara();
    } else {
      paraBuf.push(line);
    }
  }
  flushPara();

  const rebuilt = segments.join("\n\n");
  return isSocialHardBreakPlatform(platform) ? preserveSocialHardBreaks(rebuilt) : rebuilt;
}

function isYoutubeItem(item: FeedItem): boolean {
  if (item.platform.toLowerCase() === "youtube") return true;
  try {
    const host = new URL(item.canonical_url).hostname.toLowerCase();
    return host === "youtu.be" || host === "youtube.com" || host.endsWith(".youtube.com");
  } catch {
    return false;
  }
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
  const [disagreeOpen, setDisagreeOpen] = useState(false);
  const [disagreeNote, setDisagreeNote] = useState("");
  const [blockMenuOpen, setBlockMenuOpen] = useState(false);
  const blockMenuRef = useRef<HTMLDivElement>(null);
  const disagreeBoxRef = useRef<HTMLDivElement>(null);
  const lastLangToggleSeqRef = useRef(langToggleSeq);

  useEffect(() => {
    setViewLang(hasTranslation ? "zh" : "orig");
    setDisagreeOpen(false);
    setDisagreeNote("");
    setBlockMenuOpen(false);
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

  useEffect(() => {
    if (!blockMenuOpen && !disagreeOpen) return;
    const onMouseDown = (e: MouseEvent) => {
      if (blockMenuOpen && blockMenuRef.current && !blockMenuRef.current.contains(e.target as Node)) {
        setBlockMenuOpen(false);
      }
      if (disagreeOpen && disagreeBoxRef.current && !disagreeBoxRef.current.contains(e.target as Node)) {
        setDisagreeOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setBlockMenuOpen(false);
        setDisagreeOpen(false);
      }
    };
    window.addEventListener("mousedown", onMouseDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("mousedown", onMouseDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [blockMenuOpen, disagreeOpen]);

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
  const activeVote: VoteStateDto | null =
    item.vote_state ??
    (item.read_state === "like" ||
    item.read_state === "dislike" ||
    item.read_state === "not_interested" ||
    item.read_state === "disagree"
      ? item.read_state
      : null);
  const canBlockSource = Boolean(onBlockSource && item.source_id.trim().length > 0);
  const canBlockTopics = Boolean(onBlockTopic && topics.length > 0);
  const canBlock = canBlockSource || canBlockTopics;
  const sourceBlockLabel = item.source_title || item.author || item.source_id;
  const enrichmentBlocks = item.enrichment?.blocks ?? [];
  const enrichmentSources = item.enrichment?.sources ?? [];
  const hasEnrichmentBlocks = enrichmentBlocks.length > 0;
  const showRecommendReason = item.recommend_reason.trim().length > 0;
  const showSummary = !hasEnrichmentBlocks && item.summary_md.trim().length > 0;
  const showMethodology = item.methodology_notes.length > 0;
  const hasDigestSection =
    showRecommendReason || hasEnrichmentBlocks || showSummary || showMethodology;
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
            {hasDigestSection && (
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
                    onClick={toggleDigest}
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
                    onClick={toggleDigest}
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
            )}

            {/* Collapsible scoring & related coverage right below AI Briefing */}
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
                            {entry.label} <strong className="font-medium" style={{ color: "var(--ink-secondary)" }}>{entry.value}</strong>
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
      <div
        role="toolbar"
        aria-label={t("reader.detail.bar.aria")}
        className="reader-actions chrome relative flex shrink-0 items-center justify-between gap-2 border-t px-4 py-1.5"
        style={{
          backgroundColor: "var(--bg-canvas)",
          borderColor: "var(--border)",
        }}
      >
        <div className="flex min-w-0 items-center gap-1">
          <button
            type="button"
            aria-pressed={activeVote === "like"}
            disabled={actionsDisabled || submitting}
            onClick={() => onFeedback(item, "like")}
            title={t("reader.detail.bar.likeTitle")}
            className="btn-base btn-secondary btn-sm"
            style={
              activeVote === "like"
                ? {
                    backgroundColor: "var(--success)",
                    borderColor: "var(--success)",
                    color: "var(--accent-fg)",
                  }
                : undefined
            }
          >
            <ThumbsUp size={12} />
            <span>
              {activeVote === "like" ? t("reader.detail.bar.liked") : t("reader.detail.bar.like")}
            </span>
            <kbd
              className="kbd-hint"
              style={
                activeVote === "like"
                  ? {
                      backgroundColor: "rgba(255,255,255,0.2)",
                      borderColor: "transparent",
                      color: "inherit",
                    }
                  : undefined
              }
            >
              1
            </kbd>
          </button>

          <button
            type="button"
            aria-pressed={activeVote === "dislike"}
            disabled={actionsDisabled || submitting}
            onClick={() => onFeedback(item, "dislike")}
            title={t("reader.detail.bar.dislikeTitle")}
            className="btn-base btn-secondary btn-sm"
            style={
              activeVote === "dislike"
                ? {
                    backgroundColor: "var(--ink-secondary)",
                    borderColor: "var(--ink-secondary)",
                    color: "var(--bg-surface)",
                  }
                : undefined
            }
          >
            <ThumbsDown size={12} />
            <span>
              {activeVote === "dislike"
                ? t("reader.detail.bar.disliked")
                : t("reader.detail.bar.dislike")}
            </span>
            <kbd
              className="kbd-hint"
              style={
                activeVote === "dislike"
                  ? {
                      backgroundColor: "rgba(255,255,255,0.2)",
                      borderColor: "transparent",
                      color: "inherit",
                    }
                  : undefined
              }
            >
              2
            </kbd>
          </button>

          <button
            type="button"
            aria-pressed={activeVote === "not_interested"}
            disabled={actionsDisabled || submitting}
            onClick={() => onFeedback(item, "not_interested")}
            title={t("reader.detail.bar.notInterestedTitle")}
            className="btn-base btn-secondary btn-sm"
            style={
              activeVote === "not_interested"
                ? {
                    backgroundColor: "var(--danger)",
                    borderColor: "var(--danger)",
                    color: "var(--accent-fg)",
                  }
                : undefined
            }
          >
            <XCircle size={12} />
            <span>
              {activeVote === "not_interested"
                ? t("reader.detail.bar.notInterestedActive")
                : t("reader.detail.bar.notInterested")}
            </span>
            <kbd
              className="kbd-hint"
              style={
                activeVote === "not_interested"
                  ? {
                      backgroundColor: "rgba(255,255,255,0.2)",
                      borderColor: "transparent",
                      color: "inherit",
                    }
                  : undefined
              }
            >
              3
            </kbd>
          </button>

          <span
            className="mx-0.5 h-4 w-px shrink-0"
            style={{ backgroundColor: "var(--border-strong)" }}
            aria-hidden="true"
          />

          <div ref={disagreeBoxRef} className="relative">
            <button
              type="button"
              aria-pressed={activeVote === "disagree"}
              aria-expanded={disagreeOpen}
              disabled={actionsDisabled || submitting}
              title={t("reader.detail.bar.disagreeTitle")}
              onClick={() => {
                if (activeVote === "disagree") {
                  onFeedback(item, "disagree");
                } else {
                  setBlockMenuOpen(false);
                  setDisagreeOpen((prev) => !prev);
                }
              }}
              className="btn-base btn-secondary btn-sm"
              style={
                activeVote === "disagree"
                  ? {
                      backgroundColor: "var(--warning)",
                      borderColor: "var(--warning)",
                      color: "var(--accent-fg)",
                    }
                  : undefined
              }
            >
              <span>
                {activeVote === "disagree"
                  ? t("reader.detail.bar.disagreed")
                  : t("reader.detail.bar.disagree")}
              </span>
              <kbd
                className="kbd-hint"
                style={
                  activeVote === "disagree"
                    ? {
                        backgroundColor: "rgba(255,255,255,0.2)",
                        borderColor: "transparent",
                        color: "inherit",
                      }
                    : undefined
                }
              >
                4
              </kbd>
            </button>

            {disagreeOpen && (
              <div
                className="absolute bottom-full left-0 z-30 mb-2 w-[300px] rounded-[6px] border p-2.5 shadow-lg"
                style={{
                  backgroundColor: "var(--bg-surface)",
                  borderColor: "var(--border-strong)",
                }}
              >
                <div className="mb-1.5 text-[11.5px] font-medium" style={{ color: "var(--ink)" }}>
                  {t("reader.detail.bar.disagreeHeading")}
                </div>
                <textarea
                  value={disagreeNote}
                  onChange={(e) => setDisagreeNote(e.target.value)}
                  onKeyDown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      const trimmed = disagreeNote.trim();
                      setDisagreeOpen(false);
                      setDisagreeNote("");
                      onFeedback(item, "disagree", trimmed || undefined);
                    }
                  }}
                  autoFocus
                  rows={2}
                  placeholder={t("reader.detail.bar.disagreePlaceholder")}
                  className="mb-2 w-full rounded-[4px] border px-2 py-1.5 text-[12px]"
                  style={{
                    borderColor: "var(--border-strong)",
                    backgroundColor: "var(--bg-canvas)",
                    color: "var(--ink)",
                  }}
                />
                <div className="flex justify-end gap-1.5">
                  <button
                    type="button"
                    className="btn-base btn-secondary btn-sm"
                    onClick={() => setDisagreeOpen(false)}
                  >
                    {t("common.cancel")}
                  </button>
                  <button
                    type="button"
                    className="btn-base btn-primary btn-sm"
                    onClick={() => {
                      const trimmed = disagreeNote.trim();
                      setDisagreeOpen(false);
                      setDisagreeNote("");
                      onFeedback(item, "disagree", trimmed || undefined);
                    }}
                  >
                    {t("reader.detail.bar.submitDisagree")}
                  </button>
                </div>
              </div>
            )}
          </div>

          {onToggleBookmark && (
            <button
              type="button"
              aria-pressed={item.bookmarked_in_app}
              disabled={actionsDisabled || submitting}
              onClick={() => onToggleBookmark(item)}
              title={t("reader.detail.bar.bookmarkTitle")}
              className="btn-base btn-secondary btn-sm"
              style={
                item.bookmarked_in_app
                  ? {
                      backgroundColor: "var(--accent)",
                      borderColor: "var(--accent)",
                      color: "var(--accent-fg)",
                    }
                  : undefined
              }
            >
              <Bookmark size={12} />
              <span>
                {item.bookmarked_in_app
                  ? t("reader.detail.bar.bookmarked")
                  : t("reader.detail.bar.bookmark")}
              </span>
              <kbd
                className="kbd-hint"
                style={
                  item.bookmarked_in_app
                    ? {
                        backgroundColor: "rgba(255,255,255,0.2)",
                        borderColor: "transparent",
                        color: "inherit",
                      }
                    : undefined
                }
              >
                S
              </kbd>
            </button>
          )}

          {(canBlock || onOpenFilterLog) && (
            <div ref={blockMenuRef} className="relative">
              <button
                type="button"
                aria-expanded={blockMenuOpen}
                aria-haspopup="menu"
                aria-label={t("reader.detail.bar.moreAria")}
                title={t("reader.detail.bar.moreTitle")}
                disabled={actionsDisabled || submitting}
                onClick={() => {
                  setDisagreeOpen(false);
                  setBlockMenuOpen((prev) => !prev);
                }}
                className="btn-base btn-secondary btn-sm px-2"
              >
                <MoreHorizontal size={13} />
              </button>

              {blockMenuOpen && (
                <div
                  role="menu"
                  aria-label={t("reader.detail.bar.moreMenuAria")}
                  className="absolute bottom-full left-0 z-30 mb-2 min-w-[210px] max-w-[290px] rounded-[6px] border p-1 shadow-lg"
                  style={{
                    backgroundColor: "var(--bg-surface)",
                    borderColor: "var(--border-strong)",
                  }}
                >
                  {onOpenFilterLog && (
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setBlockMenuOpen(false);
                        onOpenFilterLog(item);
                      }}
                      className="flex w-full items-center justify-between gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] transition-colors hover:bg-[var(--bg-hover)]"
                      style={{ color: "var(--ink)" }}
                    >
                      <span className="flex items-center gap-2">
                        <FileSearch size={12} className="shrink-0" style={{ color: "var(--ink-secondary)" }} />
                        <span>{t("reader.detail.bar.viewFilterLog")}</span>
                      </span>
                      <kbd className="kbd-hint">I</kbd>
                    </button>
                  )}
                  {onOpenFilterLog && canBlock && (
                    <div className="my-1 border-t" style={{ borderColor: "var(--border)" }} />
                  )}
                  {canBlockSource && (
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setBlockMenuOpen(false);
                        onBlockSource?.(item);
                      }}
                      className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] transition-colors hover:bg-[var(--bg-hover)]"
                      style={{ color: "var(--ink)" }}
                    >
                      <Ban size={12} className="shrink-0" style={{ color: "var(--danger)" }} />
                      <span
                        className="truncate"
                        title={t("reader.detail.bar.blockSource", { label: sourceBlockLabel })}
                      >
                        {t("reader.detail.bar.blockSource", { label: sourceBlockLabel })}
                      </span>
                    </button>
                  )}
                  {canBlockTopics && (
                    <>
                      {canBlockSource && (
                        <div className="my-1 border-t" style={{ borderColor: "var(--border)" }} />
                      )}
                      <div className="px-2.5 py-1 text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                        {t("reader.detail.bar.blockTopic")}
                      </div>
                      {topics.map((topic) => (
                        <button
                          key={topic}
                          type="button"
                          role="menuitem"
                          onClick={() => {
                            setBlockMenuOpen(false);
                            onBlockTopic?.(item, topic);
                          }}
                          className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] transition-colors hover:bg-[var(--bg-hover)]"
                          style={{ color: "var(--ink)" }}
                        >
                          <span className="truncate" title={`#${topic}`}>#{topic}</span>
                        </button>
                      ))}
                    </>
                  )}
                </div>
              )}
            </div>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          {onTransferToStudio && (
            <button
              type="button"
              disabled={actionsDisabled}
              onClick={() => onTransferToStudio(item)}
              title={t("reader.detail.bar.studioTitle")}
              className="btn-base btn-secondary btn-sm"
            >
              <PenTool size={12} />
              <span>{t("reader.detail.bar.studio")}</span>
              <kbd className="kbd-hint">W</kbd>
            </button>
          )}
          <button
            type="button"
            disabled={actionsDisabled}
            onClick={() => onAskPiWithFeed(item)}
            title={t("reader.detail.bar.askAiTitle")}
            className="btn-base btn-primary btn-sm"
          >
            <MessageSquarePlus size={12} />
            <span>{t("reader.detail.bar.askAi")}</span>
            <kbd
              className="kbd-hint"
              style={{
                backgroundColor: "rgba(255,255,255,0.2)",
                borderColor: "transparent",
                color: "inherit",
              }}
            >
              A
            </kbd>
          </button>
        </div>
      </div>
    </div>
  );
}
