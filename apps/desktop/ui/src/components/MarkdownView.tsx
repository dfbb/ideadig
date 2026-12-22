import { memo } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { openExternalPath } from "../lib/ipc";

interface MarkdownViewProps {
  markdown: string;
  epistemicLayers?: boolean;
  onSelectWikiId?: (wikiId: string) => void;
  className?: string;
}

type LayerKind = "plain" | "fact" | "ext" | "stance" | "infer" | "history";

interface MarkdownSection {
  layer: LayerKind;
  label: string | null;
  heading: string | null;
  body: string;
}

function classifyHeading(heading: string): { layer: LayerKind; label: string | null } {
  const upper = heading.toUpperCase();
  if (upper.includes("[FACT]") || heading.includes("客观事实")) {
    return { layer: "fact", label: "客观事实 [FACT]" };
  }
  if (upper.includes("[EXT_VIEW]") || heading.includes("外部观点")) {
    return { layer: "ext", label: "外部观点 [EXT_VIEW]" };
  }
  if (upper.includes("[MY_STANCE]") || heading.includes("个人立场")) {
    return { layer: "stance", label: "个人立场 [MY_STANCE]" };
  }
  if (upper.includes("[AI_INFERENCE]") || heading.includes("方法论推论") || heading.includes("AI 推论")) {
    return { layer: "infer", label: "AI 推论 [AI_INFERENCE]" };
  }
  if (heading.includes("观点演化记录")) {
    return { layer: "history", label: "观点演化记录" };
  }
  return { layer: "plain", label: null };
}

function splitIntoEpistemicSections(md: string): MarkdownSection[] {
  const lines = md.split(/\r?\n/);
  const sections: MarkdownSection[] = [];
  let current: MarkdownSection = { layer: "plain", label: null, heading: null, body: "" };

  for (const line of lines) {
    if (line.startsWith("## ")) {
      if (current.heading !== null || current.body.trim().length > 0) {
        sections.push(current);
      }
      const title = line.slice(3).trim();
      const { layer, label } = classifyHeading(title);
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

// Convert [[wiki/path]] and [W:wiki/path] references into markdown links with ideadig-wiki: scheme
function preprocessCitations(md: string): string {
  return md
    .replace(/\[\[([^\]]+)\]\]/g, (_, target: string) => `[${target}](ideadig-wiki:${encodeURIComponent(target.trim())})`)
    .replace(/\[W:([^\]]+)\]/g, (_, target: string) => `[W:${target}](ideadig-wiki:${encodeURIComponent(target.trim())})`);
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
  className = "",
}: MarkdownViewProps) {
  const components = {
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
            onClick={() => onSelectWikiId?.(target)}
            className="inline-flex items-center rounded px-1 py-0 text-[12px] font-medium"
            style={{
              backgroundColor: "var(--accent-soft)",
              color: "var(--accent)",
              fontFamily: "var(--font-mono)",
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
  };

  if (!epistemicLayers) {
    return (
      <div className={`prose-editorial selectable ${className}`}>
        <ReactMarkdown
          remarkPlugins={[remarkGfm]}
          urlTransform={IDENTITY_URL_TRANSFORM}
          components={components}
        >
          {preprocessCitations(markdown)}
        </ReactMarkdown>
      </div>
    );
  }

  const sections = splitIntoEpistemicSections(markdown);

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
                {preprocessCitations(combined)}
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
              {preprocessCitations(sec.body)}
            </ReactMarkdown>
          </section>
        );
      })}
    </div>
  );
});
