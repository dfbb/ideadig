import { memo, useMemo } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { useI18n, type TranslateFn } from "../i18n";
import { openExternalPath } from "../lib/ipc";

interface MarkdownViewProps {
  markdown: string;
  epistemicLayers?: boolean;
  onSelectWikiId?: (wikiId: string) => void;
  onSelectSourceId?: (sourceId: string) => void;
  resolveWikiLabel?: (target: string) => string;
  className?: string;
}

type LayerKind = "plain" | "fact" | "ext" | "stance" | "infer" | "history";

interface MarkdownSection {
  layer: LayerKind;
  label: string | null;
  heading: string | null;
  body: string;
}

// Match persisted Wiki/markdown epistemic heading protocol markers (language-agnostic).
function classifyHeading(
  heading: string,
  t: TranslateFn
): { layer: LayerKind; label: string | null } {
  const upper = heading.toUpperCase();
  if (upper.includes("[FACT]") || heading.includes("客观事实")) {
    return { layer: "fact", label: t("reader.epistemic.fact") };
  }
  if (upper.includes("[EXT_VIEW]") || heading.includes("外部观点")) {
    return { layer: "ext", label: t("reader.epistemic.ext") };
  }
  if (upper.includes("[MY_STANCE]") || heading.includes("个人立场")) {
    return { layer: "stance", label: t("reader.epistemic.stance") };
  }
  if (upper.includes("[AI_INFERENCE]") || heading.includes("方法论推论") || heading.includes("AI 推论")) {
    return { layer: "infer", label: t("reader.epistemic.infer") };
  }
  if (heading.includes("观点演化记录")) {
    return { layer: "history", label: t("reader.epistemic.history") };
  }
  return { layer: "plain", label: null };
}

function humanizeWikiSlug(raw: string): string {
  const cleaned = raw
    .trim()
    .replace(/^W:/i, "")
    .replace(/\.md$/i, "");
  const parts = cleaned.split("/");
  const leaf = parts[parts.length - 1] || cleaned;
  return leaf.replace(/[-_]+/g, " ");
}

function splitIntoEpistemicSections(md: string, t: TranslateFn): MarkdownSection[] {
  const lines = md.split(/\r?\n/);
  const sections: MarkdownSection[] = [];
  let current: MarkdownSection = { layer: "plain", label: null, heading: null, body: "" };

  for (const line of lines) {
    if (line.startsWith("## ")) {
      if (current.heading !== null || current.body.trim().length > 0) {
        sections.push(current);
      }
      const title = line.slice(3).trim();
      const { layer, label } = classifyHeading(title, t);
      current = { layer, label, heading: title, body: "" };
    } else {
      current.body += (current.body ? "\n" : "") + line;
    }
  }
  if (current.heading !== null || current.body.trim().length > 0) {
    sections.push(current);
  }
  return sections;
}

// Convert [[wiki/path]], [W:wiki/path], bare W:dir/slug, and [S1] footnotes into interactive markdown links
function preprocessCitations(
  md: string,
  enableSourceLinks: boolean,
  t: TranslateFn,
  resolveWikiLabel?: (target: string) => string
): string {
  const labelFor = (target: string) =>
    resolveWikiLabel ? resolveWikiLabel(target) : humanizeWikiSlug(target);
  let out = md
    .replace(/`?wiki_propose_evolution`?/g, `**${t("reader.markdown.proposeEvolution")}**`)
    .replace(/\[\[([^\]]+)\]\]/g, (_, target: string) => {
      const clean = target.trim();
      return `[${labelFor(clean)}](ideadig-wiki:${encodeURIComponent(clean)})`;
    })
    .replace(/\[W:([^\]]+)\]/g, (_, target: string) => {
      const clean = target.trim();
      return `[${labelFor(clean)}](ideadig-wiki:${encodeURIComponent(clean)})`;
    })
    .replace(
      /(^|[\s(（，、：:])W:([a-zA-Z0-9_-]+(?:\/[a-zA-Z0-9_.-]+)+)/g,
      (_, prefix: string, target: string) => {
        const clean = target.trim();
        return `${prefix}[${labelFor(clean)}](ideadig-wiki:${encodeURIComponent(clean)})`;
      }
    );
  if (enableSourceLinks) {
    out = out.replace(
      /\[(S\d+)\](?!\()/g,
      (_, sid: string) => `[${sid}](ideadig-source:${encodeURIComponent(sid)})`
    );
  }
  return out;
}

function resolveMediaImageSrc(src?: string): string | undefined {
  if (!src) return undefined;
  const trimmed = src.trim();
  if (!trimmed) return undefined;
  if (
    trimmed.startsWith("http://") ||
    trimmed.startsWith("https://") ||
    trimmed.startsWith("data:")
  ) {
    return trimmed;
  }

  let filename: string | null = null;
  if (trimmed.startsWith("media/")) {
    filename = trimmed.slice("media/".length).replace(/^\/+/, "");
  } else if (trimmed.startsWith("./media/")) {
    filename = trimmed.slice("./media/".length).replace(/^\/+/, "");
  } else if (trimmed.startsWith("ideadig-media://")) {
    const rest = trimmed
      .slice("ideadig-media://".length)
      .replace(/^localhost\//i, "")
      .replace(/^\/+/, "");
    try {
      filename = decodeURIComponent(rest);
    } catch {
      filename = rest;
    }
  }

  if (filename !== null) {
    if (!filename) return undefined;
    const isTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
    if (isTauri) {
      const isWindows =
        typeof navigator !== "undefined" && navigator.userAgent.includes("Windows");
      return isWindows
        ? `http://ideadig-media.localhost/${encodeURIComponent(filename)}`
        : `ideadig-media://localhost/${encodeURIComponent(filename)}`;
    }
    return trimmed;
  }

  return trimmed;
}

const IDENTITY_URL_TRANSFORM = (url: string) => url;

const LAYER_STYLES: Record<Exclude<LayerKind, "plain">, { blockClass: string; colorVar: string }> = {
  fact: { blockClass: "epistemic-block epistemic-fact", colorVar: "var(--layer-fact)" },
  ext: { blockClass: "epistemic-block epistemic-ext", colorVar: "var(--layer-ext)" },
  stance: { blockClass: "epistemic-block epistemic-stance", colorVar: "var(--layer-stance)" },
  infer: { blockClass: "epistemic-block epistemic-infer", colorVar: "var(--layer-infer)" },
  history: { blockClass: "epistemic-block epistemic-history", colorVar: "var(--ink-secondary)" },
};

export const MarkdownView = memo(function MarkdownView({
  markdown,
  epistemicLayers = false,
  onSelectWikiId,
  onSelectSourceId,
  resolveWikiLabel,
  className = "",
}: MarkdownViewProps) {
  const { t } = useI18n();
  const components = useMemo(
    () => ({
      a: ({ href, children }: { href?: string; children?: React.ReactNode }) => {
        if (href && href.startsWith("ideadig-wiki:")) {
          if (!onSelectWikiId) return <span>{children}</span>;
          let target: string;
          try {
            target = decodeURIComponent(href.slice("ideadig-wiki:".length));
          } catch {
            return <span>{children}</span>;
          }
          return (
            <button
              type="button"
              onClick={() => onSelectWikiId(target)}
              title={t("reader.markdown.jumpToWikiTitle", { target })}
              className="mx-0.5 inline-flex items-center rounded px-1.5 py-[0.5px] text-[12px] font-medium transition-opacity hover:opacity-85"
              style={{
                backgroundColor: "var(--accent-soft)",
                color: "var(--accent)",
              }}
            >
              {children}
            </button>
          );
        }
        if (href && href.startsWith("ideadig-source:")) {
          let sid: string;
          try {
            sid = decodeURIComponent(href.slice("ideadig-source:".length));
          } catch {
            return <span>{children}</span>;
          }
          return (
            <button
              type="button"
              onClick={() => onSelectSourceId?.(sid)}
              title={t("reader.markdown.viewSourceTitle", { sid })}
              className="mx-0.5 inline-flex items-center rounded px-1 py-0 align-super font-mono text-[10.5px] font-semibold transition-opacity hover:opacity-85"
              style={{
                backgroundColor: "var(--bg-subtle)",
                color: "var(--accent)",
              }}
            >
              {children}
            </button>
          );
        }
        if (href && (href.startsWith("http://") || href.startsWith("https://"))) {
          return (
            <a
              href={href}
              onClick={(e) => {
                e.preventDefault();
                void openExternalPath({ target: href });
              }}
            >
              {children}
            </a>
          );
        }
        return <span>{children}</span>;
      },
      img: ({ src, alt }: { src?: string; alt?: string }) => {
        const resolvedSrc = resolveMediaImageSrc(src);
        if (!resolvedSrc) return null;
        return (
          <img
            src={resolvedSrc}
            alt={alt ?? ""}
            loading="lazy"
            draggable={false}
            className="my-2.5 block max-h-[460px] max-w-full rounded-[6px] border object-contain"
            style={{
              borderColor: "var(--border)",
              backgroundColor: "var(--bg-canvas)",
            }}
          />
        );
      },
    }),
    [onSelectWikiId, onSelectSourceId, t]
  );

  if (!epistemicLayers) {
    return (
      <div className={`prose-editorial selectable ${className}`}>
        <ReactMarkdown
          remarkPlugins={[remarkGfm]}
          urlTransform={IDENTITY_URL_TRANSFORM}
          components={components}
        >
          {preprocessCitations(markdown, Boolean(onSelectSourceId), t, resolveWikiLabel)}
        </ReactMarkdown>
      </div>
    );
  }

  const sections = splitIntoEpistemicSections(markdown, t);

  return (
    <div className={`prose-editorial selectable ${className}`}>
      {sections.map((sec, idx) => {
        if (sec.layer === "plain") {
          const combined = sec.heading ? `## ${sec.heading}\n\n${sec.body}` : sec.body;
          return (
            <div key={idx}>
              <ReactMarkdown
                remarkPlugins={[remarkGfm]}
                urlTransform={IDENTITY_URL_TRANSFORM}
                components={components}
              >
                {preprocessCitations(combined, Boolean(onSelectSourceId), t, resolveWikiLabel)}
              </ReactMarkdown>
            </div>
          );
        }

        const styleInfo = LAYER_STYLES[sec.layer];
        return (
          <section key={idx} className={styleInfo.blockClass}>
            <div
              className="mb-1.5 flex items-center justify-between text-[12px] font-semibold"
              style={{ color: styleInfo.colorVar }}
            >
              <span>{sec.label}</span>
            </div>
            <ReactMarkdown
              remarkPlugins={[remarkGfm]}
              urlTransform={IDENTITY_URL_TRANSFORM}
              components={components}
            >
              {preprocessCitations(sec.body, Boolean(onSelectSourceId), t, resolveWikiLabel)}
            </ReactMarkdown>
          </section>
        );
      })}
    </div>
  );
});
