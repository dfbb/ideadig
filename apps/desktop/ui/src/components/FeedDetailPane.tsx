import { lazy, Suspense, useEffect, useMemo, useState } from "react";
import {
  ExternalLink,
  FileText,
  Languages,
  MessageSquarePlus,
  Sparkles,
  ThumbsDown,
  ThumbsUp,
  XCircle,
} from "lucide-react";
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
  onHydrate: (parseArxivPdf: boolean) => void;
  onTranslate: () => void;
  onLoadComments: () => void;
  onFeedback: (item: FeedItem, action: "agree" | "disagree" | "useless") => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onOpenExternal: (url: string) => void;
}

export function formatAge(iso: string | null): string {
  if (!iso) return "近期";
  const trimmed = iso.trim();
  const ts = /^\d{9,11}(?:\.\d+)?$/.test(trimmed)
    ? Number(trimmed) * 1000
    : /^\d{12,14}$/.test(trimmed)
      ? Number(trimmed)
      : Date.parse(trimmed);
  if (Number.isNaN(ts)) return trimmed;
  const hours = Math.max(0, Math.round((Date.now() - ts) / 3600000));
  if (hours < 1) return "刚刚";
  if (hours < 24) return `${hours}h`;
  return `${Math.round(hours / 24)}d`;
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
 * (Twitter / Weibo, both original English and LLM-translated Chinese) outside code fences & tables.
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
  onHydrate,
  onTranslate,
  onLoadComments: _onLoadComments,
  onFeedback,
  onAskPiWithFeed,
  onOpenExternal,
}: FeedDetailPaneProps) {
  const itemId = item?.id ?? null;
  const hasTranslation = Boolean(item?.translated_text);
  const [viewLang, setViewLang] = useState<"zh" | "orig">(hasTranslation ? "zh" : "orig");

  useEffect(() => {
    setViewLang(hasTranslation ? "zh" : "orig");
  }, [itemId, hasTranslation]);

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
          {loading ? "正在加载条目详情…" : emptyText}
        </div>
      </div>
    );
  }

  const hideScores =
    (item.is_bookmark || item.is_recommended === false) &&
    item.rank_score <= 0 &&
    item.jev_info_gain <= 0;
  const showRecommendReason = item.recommend_reason.trim().length > 0;
  const showSummary = item.summary_md.trim().length > 0;
  const showMethodology = item.methodology_notes.length > 0;
  const hasDigestSection = showRecommendReason || showSummary || showMethodology;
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
  const showTopActionBar =
    hasExternalUrl || hasTranslation || item.can_translate || item.is_arxiv || !item.full_text_fetched;

  return (
    <div
      className="flex min-w-0 flex-1 flex-col overflow-hidden"
      style={{ backgroundColor: "var(--bg-surface)" }}
    >
      <div key={item.id} className="scroll-region flex-1 px-6 py-5" style={{ opacity: loading ? 0.65 : 1 }}>
        <article className="mx-auto max-w-[720px] [overflow-wrap:anywhere]">
          <div
            className="mb-2 flex flex-wrap items-center gap-2 text-[12px] tabular-nums"
            style={{ color: "var(--ink-muted)" }}
          >
            <span className="font-medium uppercase" style={{ color: "var(--ink-secondary)" }}>
              {item.platform}
            </span>
            {item.author && <span>· {item.author}</span>}
            <span>· {formatAge(item.published_at)}</span>
            {!hideScores && (
              <>
                <span>· 综合分 {(item.rank_score * 100).toFixed(0)}</span>
                <span>· 信息增量 {(item.jev_info_gain * 100).toFixed(0)}%</span>
              </>
            )}
            {item.cluster_sources.length > 1 && (
              <span>· 同事件源：{item.cluster_sources.join(" / ")}</span>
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

          <Suspense fallback={<div role="status">正在排版正文…</div>}>
            {/* Original / translated content placed at the very top of the reading view */}
            <section className="mb-6">
              {showTopActionBar && (
                <div
                  className="mb-3.5 flex flex-wrap items-center justify-between gap-2 border-b pb-2.5"
                  style={{ borderColor: "var(--border)" }}
                >
                  <div className="flex flex-wrap items-center gap-2.5">
                    {hasExternalUrl && (
                      <a
                        href={item.canonical_url}
                        title={item.canonical_url}
                        onClick={(e) => {
                          e.preventDefault();
                          if (!actionsDisabled) {
                            onOpenExternal(item.canonical_url);
                          }
                        }}
                        className="inline-flex items-center gap-1 text-[12.5px] font-medium underline-offset-2 hover:underline"
                        style={{ color: "var(--accent)" }}
                      >
                        <span>阅读原文</span>
                        <ExternalLink size={12} />
                      </a>
                    )}

                    {hasTranslation ? (
                      <div className="segmented" role="tablist" aria-label="译文与原文切换">
                        <button
                          type="button"
                          role="tab"
                          aria-selected={showingZh}
                          onClick={() => setViewLang("zh")}
                          className="segmented-item"
                        >
                          中文译文
                        </button>
                        <button
                          type="button"
                          role="tab"
                          aria-selected={!showingZh}
                          onClick={() => setViewLang("orig")}
                          className="segmented-item"
                        >
                          英文原文
                        </button>
                      </div>
                    ) : (
                      item.can_translate && (
                        <button
                          type="button"
                          disabled={actionsDisabled || translating || hydrating}
                          onClick={onTranslate}
                          className="btn-base btn-secondary btn-sm"
                        >
                          <Languages size={12} />
                          <span>
                            {translating
                              ? needsTranscribe
                                ? "转写翻译中…"
                                : "翻译中…"
                              : needsTranscribe
                                ? "转写并翻译"
                                : "翻译全文"}
                          </span>
                        </button>
                      )
                    )}
                  </div>

                  {(item.is_arxiv || !item.full_text_fetched) && (
                    <div className="flex items-center gap-2">
                      {item.is_arxiv && (
                        <button
                          type="button"
                          disabled={actionsDisabled || hydrating || translating}
                          onClick={() => onHydrate(true)}
                          className="btn-base btn-secondary btn-sm"
                        >
                          <FileText size={12} />
                          <span>{hydrating ? "解析中…" : "深度解析 PDF"}</span>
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
                          <span>{hydrating ? "抓取中…" : "补抓全文"}</span>
                        </button>
                      )}
                    </div>
                  )}
                </div>
              )}

              {formattedRawText ? (
                <MarkdownView markdown={formattedRawText} className="prose-article" />
              ) : (
                <div className="text-[13px]" style={{ color: "var(--ink-muted)" }}>
                  暂无原文正文，可点击上方「阅读原文」在外部浏览器查看，或点击「补抓全文」。
                </div>
              )}
            </section>

            {/* AI Digest & Methodology below original content */}
            {hasDigestSection && (
              <div className="mb-5 border-t pt-4" style={{ borderColor: "var(--border)" }}>
                {showRecommendReason && (
                  <div
                    className="selectable mb-4 rounded-[6px] border px-3.5 py-2.5 text-[12.5px]"
                    style={{
                      backgroundColor: "var(--bg-canvas)",
                      borderColor: "var(--border)",
                      color: "var(--ink-secondary)",
                    }}
                  >
                    <span className="font-semibold" style={{ color: "var(--accent)" }}>
                      推荐理由：
                    </span>
                    {item.recommend_reason}
                  </div>
                )}

                {showSummary && (
                  <section className="mb-5">
                    <h3 className="mb-1.5 text-[13px] font-semibold">中文精炼摘要</h3>
                    <MarkdownView markdown={item.summary_md} className="prose-article" />
                  </section>
                )}

                {showMethodology && (
                  <section>
                    <h3 className="mb-2 flex items-center gap-1.5 text-[13px] font-semibold">
                      <Sparkles size={13} style={{ color: "var(--layer-infer)" }} />
                      <span>方法论初析</span>
                    </h3>
                    <div className="space-y-2">
                      {item.methodology_notes.map((note, idx) => (
                        <div
                          key={idx}
                          className="selectable rounded-r-[5px] border-l-[3px] px-3 py-2 text-[13px]"
                          style={{
                            borderLeftColor: "var(--layer-infer)",
                            backgroundColor: "var(--layer-infer-bg)",
                          }}
                        >
                          <span className="font-semibold" style={{ color: "var(--layer-infer)" }}>
                            {note.method}：
                          </span>
                          <span>{note.insight}</span>
                        </div>
                      ))}
                    </div>
                  </section>
                )}
              </div>
            )}

            {/* On-demand comments */}
            {comments && (
              <section className="mb-4 border-t pt-4" style={{ borderColor: "var(--border)" }}>
                <h3 className="mb-2 text-[13px] font-semibold">
                  社区讨论（{comments.length} 条）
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

      {/* Sticky bottom feedback bar */}
      <div
        role="toolbar"
        aria-label="阅读反馈操作栏"
        className="reader-actions chrome flex shrink-0 items-center justify-between gap-2 border-t px-4 py-2"
        style={{
          backgroundColor: "var(--bg-canvas)",
          borderColor: "var(--border)",
        }}
      >
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            aria-pressed={item.read_state === "agreed"}
            disabled={actionsDisabled || submitting}
            onClick={() => onFeedback(item, "agree")}
            className="btn-base btn-secondary"
            style={
              item.read_state === "agreed"
                ? {
                    backgroundColor: "var(--success)",
                    borderColor: "var(--success)",
                    color: "var(--accent-fg)",
                  }
                : undefined
            }
          >
            <ThumbsUp size={13} />
            <span>{item.read_state === "agreed" ? "已赞同" : "赞同"}</span>
            <kbd
              className="kbd-hint"
              style={
                item.read_state === "agreed"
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
            aria-pressed={item.read_state === "disagreed"}
            disabled={actionsDisabled || submitting}
            onClick={() => onFeedback(item, "disagree")}
            className="btn-base btn-secondary"
            style={
              item.read_state === "disagreed"
                ? {
                    backgroundColor: "var(--warning)",
                    borderColor: "var(--warning)",
                    color: "var(--accent-fg)",
                  }
                : undefined
            }
          >
            <ThumbsDown size={13} />
            <span>{item.read_state === "disagreed" ? "已反对" : "反对"}</span>
            <kbd
              className="kbd-hint"
              style={
                item.read_state === "disagreed"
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
            aria-pressed={item.read_state === "useless"}
            disabled={actionsDisabled || submitting}
            onClick={() => onFeedback(item, "useless")}
            className="btn-base btn-secondary"
            style={
              item.read_state === "useless"
                ? {
                    backgroundColor: "var(--ink-secondary)",
                    borderColor: "var(--ink-secondary)",
                    color: "var(--bg-surface)",
                  }
                : undefined
            }
          >
            <XCircle size={13} />
            <span>{item.read_state === "useless" ? "已没用" : "没用"}</span>
            <kbd
              className="kbd-hint"
              style={
                item.read_state === "useless"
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
        </div>

        <div className="flex items-center gap-1.5">
          <button
            type="button"
            disabled={actionsDisabled || !hasExternalUrl}
            onClick={() => onOpenExternal(item.canonical_url)}
            className="btn-base btn-secondary"
          >
            <ExternalLink size={13} />
            <span>阅读原文</span>
            <kbd className="kbd-hint">O</kbd>
          </button>
          <button
            type="button"
            disabled={actionsDisabled}
            onClick={() => onAskPiWithFeed(item)}
            className="btn-base btn-primary"
          >
            <MessageSquarePlus size={13} />
            <span>用 Pi 追问</span>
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
