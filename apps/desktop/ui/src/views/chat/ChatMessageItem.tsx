import {
  AlertTriangle,
  BookMarked,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  PenTool,
  RotateCcw,
  Settings,
  Terminal,
} from "lucide-react";
import type { NotifyFn } from "../../App";
import { MarkdownView } from "../../components/MarkdownView";
import { defaultZhTranslator, type TranslateFn, type TranslationKey } from "../../i18n";

export interface ChatToolCall {
  name: string;
  args: string;
  output?: string;
  done: boolean;
}

export interface ChatCitation {
  code: string;
  title: string;
  target_id: string;
  kind: "wiki" | "corpus" | "source";
}

export interface ChatMessage {
  id: string;
  role: "user" | "assistant";
  content: string;
  thinking?: string;
  streamingText?: string;
  aborted?: boolean;
  isError?: boolean;
  tools: ChatToolCall[];
  citations: ChatCitation[];
  proposalSummary?: string;
  evolvedCommit?: string;
}

const TOOL_LABEL_KEYS: Record<string, TranslationKey> = {
  wiki_search: "chat.tool.wiki_search",
  wiki_read: "chat.tool.wiki_read",
  wiki_list: "chat.tool.wiki_list",
  wiki_graph: "chat.tool.wiki_graph",
  corpus_search: "chat.tool.corpus_search",
  feed_query: "chat.tool.feed_query",
  feed_search: "chat.tool.feed_search",
  social_search: "chat.tool.social_search",
  web_search: "chat.tool.web_search",
  wiki_propose_evolution: "chat.tool.wiki_propose_evolution",
  studio_create_blueprint: "chat.tool.studio_create_blueprint",
};

interface ChatMessageItemProps {
  msg: ChatMessage;
  prevUserMsg: ChatMessage | null;
  streaming: boolean;
  copiedId: string | null;
  expandedTools: Record<string, boolean>;
  evolvingIds: Set<string>;
  evolvingNow: number;
  evolvingStartedAt: Record<string, number>;
  activeSessionTitle?: string;
  onEditResend: (content: string) => void;
  onRegenerate: (prompt: string) => void;
  onCopyMessage: (msg: ChatMessage) => void;
  onToggleTool: (key: string) => void;
  onJumpResolvedWiki: (target: string) => void;
  resolveWikiLabel: (target: string) => string;
  onJumpToWiki: (wikiId: string) => void;
  onConfirmEvolution: (msg: ChatMessage) => void;
  onTransferToStudio: (topic: string, wikiIds: string[]) => void;
  onJumpSettings?: (section: "models" | "sources" | "corpus") => void;
  onNotify: NotifyFn;
  t: TranslateFn;
}

export function ChatMessageItem({
  msg,
  prevUserMsg,
  streaming,
  copiedId,
  expandedTools,
  evolvingIds,
  evolvingNow,
  evolvingStartedAt,
  activeSessionTitle,
  onEditResend,
  onRegenerate,
  onCopyMessage,
  onToggleTool,
  onJumpResolvedWiki,
  resolveWikiLabel,
  onJumpToWiki,
  onConfirmEvolution,
  onTransferToStudio,
  onJumpSettings,
  onNotify,
  t,
}: ChatMessageItemProps) {
  const errorLabel = t("chat.error.label");
  const zhErrorLabel = defaultZhTranslator("chat.error.label");
  const trimmedContent = msg.content.trim();
  const isErrorReply =
    msg.role === "assistant" &&
    (Boolean(msg.isError) ||
      trimmedContent.startsWith(`> ${errorLabel}`) ||
      trimmedContent.startsWith(errorLabel) ||
      trimmedContent.startsWith(`> ${zhErrorLabel}`) ||
      trimmedContent.startsWith(zhErrorLabel));

  return (
    <div
      className="rounded-[6px] border px-4 py-3"
      style={{
        borderColor: isErrorReply ? "var(--danger)" : "var(--border)",
        backgroundColor:
          msg.role === "user" ? "var(--bg-canvas)" : "var(--bg-surface)",
      }}
    >
      <div className="mb-1.5 flex items-center justify-between text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
        <span className="font-semibold" style={{ color: msg.role === "user" ? "var(--ink)" : "var(--accent)" }}>
          {msg.role === "user" ? t("chat.message.roleUser") : t("chat.message.roleAssistant")}
        </span>
        <div className="flex items-center gap-1">
          {msg.role === "user" && !streaming && msg.content && (
            <button
              type="button"
              onClick={() => onEditResend(msg.content)}
              className="btn-base btn-ghost btn-sm px-1.5 text-[11px]"
              title={t("chat.message.editResendTitle")}
            >
              <RotateCcw size={11} />
              <span>{t("chat.message.editResend")}</span>
            </button>
          )}
          {prevUserMsg && !streaming && (
            <button
              type="button"
              onClick={() => onRegenerate(prevUserMsg.content)}
              className="btn-base btn-ghost btn-sm px-1.5 text-[11px]"
              title={t("chat.message.regenerateTitle")}
            >
              <RotateCcw size={11} />
              <span>{t("chat.message.regenerate")}</span>
            </button>
          )}
          {msg.content && (
            <button
              type="button"
              onClick={() => onCopyMessage(msg)}
              className="btn-base btn-ghost btn-sm px-1.5 text-[11px]"
              title={t("chat.message.copyTitle")}
            >
              {copiedId === msg.id ? <Check size={11} /> : <Copy size={11} />}
              <span>{copiedId === msg.id ? t("chat.message.copied") : t("chat.message.copy")}</span>
            </button>
          )}
        </div>
      </div>

      {/* Collapsible reasoning block */}
      {msg.thinking && (
        <details
          className="group mb-2.5 rounded-[5px] border text-[12px]"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
          }}
        >
          <summary
            className="flex items-center gap-1.5 px-2.5 py-1 text-[11.5px] font-medium"
            style={{ color: "var(--ink-muted)" }}
          >
            <ChevronRight size={12} className="shrink-0 transition-transform group-open:rotate-90" />
            <span>{t("chat.thinking.summary", { count: msg.thinking.length })}</span>
          </summary>
          <div
            className="selectable max-h-[220px] overflow-auto whitespace-pre-wrap border-t px-2.5 py-2 text-[11.5px] leading-relaxed"
            style={{ borderColor: "var(--border)", color: "var(--ink-secondary)" }}
          >
            {msg.thinking}
          </div>
        </details>
      )}

      {/* Collapsible tool call pills */}
      {msg.tools.length > 0 && (
        <div className="mb-2.5 space-y-1">
          {msg.tools.map((tool, tIdx) => {
            const key = `${msg.id}-${tIdx}`;
            const open = Boolean(expandedTools[key]);
            return (
              <div
                key={key}
                className="rounded-[5px] border text-[12px]"
                style={{
                  borderColor: "var(--border)",
                  backgroundColor: "var(--bg-canvas)",
                }}
              >
                <button
                  type="button"
                  onClick={() => onToggleTool(key)}
                  className="flex w-full items-center justify-between px-2.5 py-1 text-left"
                >
                  <span className="flex items-center gap-1.5 text-[11.5px]">
                    {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                    <Terminal size={11} style={{ color: "var(--layer-fact)" }} />
                    <span className="font-medium">
                      {TOOL_LABEL_KEYS[tool.name] ? t(TOOL_LABEL_KEYS[tool.name]) : tool.name}
                    </span>
                  </span>
                  <span className="text-[11px]" style={{ color: tool.done ? "var(--success)" : "var(--ink-muted)" }}>
                    {tool.done ? t("chat.tool.done") : t("chat.tool.running")}
                  </span>
                </button>
                {open && (
                  <div
                    className="selectable max-h-[200px] overflow-auto border-t px-2.5 py-1.5 font-mono text-[11px]"
                    style={{ borderColor: "var(--border)", color: "var(--ink-secondary)" }}
                  >
                    <div>{t("chat.tool.args", { args: tool.args })}</div>
                    {tool.output && (
                      <div className="mt-1 whitespace-pre-wrap">
                        {t("chat.tool.output", { output: tool.output })}
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}

      {msg.content ? (
        isErrorReply ? (
          <div
            className="flex flex-col gap-2.5 rounded-[5px] border p-3 text-[12.5px]"
            style={{
              borderColor: "var(--danger)",
              backgroundColor: "var(--danger-soft)",
              color: "var(--danger)",
            }}
          >
            <div className="flex items-start gap-2">
              <AlertTriangle size={14} className="mt-0.5 shrink-0" />
              <span className="selectable leading-relaxed">
                {msg.content.replace(/^>\s*/, "")}
              </span>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {prevUserMsg && (
                <button
                  type="button"
                  disabled={streaming}
                  onClick={() => onRegenerate(prevUserMsg.content)}
                  className="btn-base btn-secondary btn-sm"
                >
                  <RotateCcw size={11} />
                  <span>{t("common.retry")}</span>
                </button>
              )}
              {onJumpSettings && (
                <button
                  type="button"
                  onClick={() => onJumpSettings("models")}
                  className="btn-base btn-primary btn-sm"
                >
                  <Settings size={11} />
                  <span>{t("chat.error.goModelConfig")}</span>
                </button>
              )}
            </div>
          </div>
        ) : (
          <MarkdownView
            markdown={msg.content}
            onSelectWikiId={onJumpResolvedWiki}
            resolveWikiLabel={resolveWikiLabel}
          />
        )
      ) : (
        <div className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
          {msg.aborted ? t("chat.message.abortedPlaceholder") : t("chat.message.thinkingPlaceholder")}
        </div>
      )}

      {/* Clickable citation links & evolution / studio handoff */}
      {msg.role === "assistant" && (msg.citations.length > 0 || msg.content.length > 0) && (
        <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t pt-2.5" style={{ borderColor: "var(--border)" }}>
          <div className="flex flex-wrap items-center gap-1.5">
            {msg.citations.map((c) => (
              <button
                key={c.code}
                type="button"
                onClick={() => {
                  if (c.kind === "wiki") {
                    onJumpToWiki(c.target_id);
                  } else {
                    onNotify(t("chat.citation.sourceToast", { source: c.title || c.target_id }));
                  }
                }}
                className="btn-base btn-secondary btn-sm font-mono text-[11px]"
                title={c.kind === "wiki" ? t("chat.citation.jumpWikiTitle", { title: c.title }) : c.title}
              >
                [{c.code}]
              </button>
            ))}
          </div>

          <div className="flex items-center gap-1.5">
            {msg.evolvedCommit ? (
              <span className="font-mono text-[11.5px]" style={{ color: "var(--success)" }}>
                {t("chat.evolution.committed", { commit: msg.evolvedCommit })}
              </span>
            ) : (
              <button
                type="button"
                disabled={evolvingIds.has(msg.id) || streaming}
                onClick={() => onConfirmEvolution(msg)}
                className="btn-base btn-secondary btn-sm"
              >
                <BookMarked size={12} />
                <span>
                  {evolvingIds.has(msg.id)
                    ? t("chat.evolution.inProgress", {
                        seconds: Math.max(
                          1,
                          Math.floor((evolvingNow - (evolvingStartedAt[msg.id] ?? evolvingNow)) / 1000)
                        ),
                      })
                    : t("chat.evolution.save")}
                </span>
              </button>
            )}
            <button
              type="button"
              onClick={() =>
                onTransferToStudio(
                  msg.proposalSummary || activeSessionTitle || t("chat.message.defaultStudioTopic"),
                  msg.citations.filter((c) => c.kind === "wiki").map((c) => c.target_id)
                )
              }
              className="btn-base btn-ghost btn-sm"
            >
              <PenTool size={12} />
              <span>{t("chat.message.transferToStudio")}</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
