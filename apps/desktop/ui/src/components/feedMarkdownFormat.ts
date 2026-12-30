import { defaultZhTranslator, type TranslateFn } from "../i18n/core";
import type { FeedItem } from "../lib/types";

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

export function parseMethodologyInsight(raw: string): Array<{ tag?: string; text: string }> {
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

export function formatEnrichmentMarkdown(raw: string): string {
  // Split dense inline circled-number sequences (1..10) into scannable bullet lines
  const circledCount = (raw.match(/[①②③④⑤⑥⑦⑧⑨⑩]/g) ?? []).length;
  if (circledCount < 2 || raw.includes("\n- ")) return raw;
  return raw
    .replace(/\s*([①②③④⑤⑥⑦⑧⑨⑩])\s*/g, "\n- **$1** ")
    .replace(/^\n+/, "");
}

export function splitLongSingleLineProse(block: string): string {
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

export function preserveSocialHardBreaks(md: string): string {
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
 * (Twitter / Weibo, both original text and translated body) outside code fences & tables.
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

export function isYoutubeItem(item: Pick<FeedItem, "platform" | "canonical_url">): boolean {
  if (item.platform.toLowerCase() === "youtube") return true;
  try {
    const host = new URL(item.canonical_url).hostname.toLowerCase();
    return host === "youtu.be" || host === "youtube.com" || host.endsWith(".youtube.com");
  } catch {
    return false;
  }
}
