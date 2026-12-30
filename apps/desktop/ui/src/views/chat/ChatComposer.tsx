import type { RefObject } from "react";
import { AtSign, BookOpen, Send, Square, Terminal, X } from "lucide-react";
import type { TranslateFn } from "../../i18n";
import type { PiReferenceContext, PiSkillSummary } from "../../lib/types";
import type { ChatMessage } from "./ChatMessageItem";

export type ChatPickerOption =
  | { title: string; hint: string; skill: PiSkillSummary }
  | { id: string; title: string; kind: "wiki" | "corpus"; hint: string };

interface ChatComposerProps {
  composerRef: RefObject<HTMLTextAreaElement | null>;
  input: string;
  references: PiReferenceContext[];
  skills: PiSkillSummary[];
  streaming: boolean;
  waitingInitialSession: boolean;
  needsHistory: boolean;
  newSessionFeedRef: PiReferenceContext | null;
  currentMessages: ChatMessage[];
  pickerOpen: boolean;
  slashOpen: boolean;
  atQuery: string;
  searching: boolean;
  options: ChatPickerOption[];
  optionIndex: number;
  onOptionIndexChange: (updater: (prev: number) => number) => void;
  onSelectOption: (index: number) => void;
  onInputChange: (val: string) => void;
  onSetInput: (val: string) => void;
  onClosePickers: () => void;
  onRemoveReference: (ref: PiReferenceContext) => void;
  onSend: () => void;
  onAbort: () => void;
  t: TranslateFn;
}

export function ChatComposer({
  composerRef,
  input,
  references,
  skills,
  streaming,
  waitingInitialSession,
  needsHistory,
  newSessionFeedRef,
  currentMessages,
  pickerOpen,
  slashOpen,
  atQuery,
  searching,
  options,
  optionIndex,
  onOptionIndexChange,
  onSelectOption,
  onInputChange,
  onSetInput,
  onClosePickers,
  onRemoveReference,
  onSend,
  onAbort,
  t,
}: ChatComposerProps) {
  return (
    <div
      className="relative shrink-0 border-t px-5 py-3"
      style={{
        borderColor: "var(--border)",
        backgroundColor: "var(--bg-canvas)",
      }}
    >
      {pickerOpen && (
        <div
          id="chat-options"
          role="listbox"
          aria-label={slashOpen ? t("chat.picker.skillsLabel") : t("chat.picker.referencesLabel")}
          className="absolute bottom-full left-5 right-5 z-20 mb-1 max-h-[220px] overflow-auto rounded-[6px] border p-1 shadow-md"
          style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
        >
          {options.length === 0 && (
            <p role="status" className="px-2 py-1.5 text-[12px] text-[var(--ink-muted)]">
              {slashOpen
                ? t("chat.picker.noMatchingSkills")
                : searching
                  ? t("chat.picker.searching")
                  : atQuery
                    ? t("chat.picker.noMatchingRefs")
                    : t("chat.picker.refHint")}
              <span className="float-right">{t("chat.picker.escClose")}</span>
            </p>
          )}
          {options.map((opt, i) => (
            <button
              key={"skill" in opt ? opt.skill.name : `${opt.kind}-${opt.id}`}
              id={`chat-option-${i}`}
              type="button"
              role="option"
              tabIndex={-1}
              aria-selected={i === optionIndex}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => onSelectOption(i)}
              className="list-row flex w-full items-center justify-between gap-3 rounded-[4px] px-2.5 py-1.5 text-left text-[12px]"
            >
              <span
                className={
                  slashOpen
                    ? "max-w-[65%] shrink-0 truncate font-mono font-semibold text-[var(--accent)]"
                    : "truncate"
                }
              >
                {opt.title}
              </span>
              <span className="truncate text-[var(--ink-secondary)]" title={opt.hint}>
                {opt.hint}
              </span>
            </button>
          ))}
        </div>
      )}

      {/* Attached references */}
      {references.length > 0 && (
        <div className="mb-2 flex flex-wrap items-center gap-1.5">
          {references.map((ref) => (
            <span
              key={`${ref.kind}-${ref.id}`}
              className="inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11.5px]"
              style={{
                borderColor: ref.kind === "feed" ? "var(--accent)" : "var(--border-strong)",
                backgroundColor: "var(--bg-surface)",
              }}
            >
              {ref.kind === "feed" ? (
                <BookOpen size={11} style={{ color: "var(--accent)" }} />
              ) : (
                <AtSign size={11} style={{ color: "var(--accent)" }} />
              )}
              {ref.kind === "feed" && (
                <span className="shrink-0 font-medium" style={{ color: "var(--accent)" }}>
                  {t("chat.article.currentLabel")}
                </span>
              )}
              <span className="max-w-[220px] truncate" title={ref.title}>
                {ref.title}
              </span>
              <button
                type="button"
                onClick={() => onRemoveReference(ref)}
                aria-label={t("chat.picker.removeRefAria")}
                className="btn-ghost rounded p-0.5"
              >
                <X size={11} />
              </button>
            </span>
          ))}
        </div>
      )}

      <div
        className="rounded-[7px] border p-2 transition-colors focus-within:border-[var(--accent)]"
        style={{
          borderColor: "var(--border-strong)",
          backgroundColor: "var(--bg-surface)",
        }}
      >
        <textarea
          ref={composerRef}
          aria-label={t("chat.composer.ariaLabel")}
          aria-autocomplete="list"
          aria-controls={pickerOpen ? "chat-options" : undefined}
          aria-activedescendant={options[optionIndex] ? `chat-option-${optionIndex}` : undefined}
          value={input}
          onBlur={onClosePickers}
          onChange={(e) => {
            onInputChange(e.target.value);
            e.currentTarget.style.height = "auto";
            e.currentTarget.style.height = `${Math.min(180, Math.max(44, e.currentTarget.scrollHeight))}px`;
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
            if (e.key === "Escape" && !pickerOpen && streaming) {
              e.preventDefault();
              onAbort();
              return;
            }
            if (e.shiftKey || e.metaKey || e.ctrlKey || e.altKey) return;
            if (pickerOpen) {
              if (e.key === "Escape") {
                e.preventDefault();
                onClosePickers();
              } else if (e.key === "Enter" || (e.key === "Tab" && options.length)) {
                e.preventDefault();
                onSelectOption(optionIndex);
              } else if (options.length && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
                e.preventDefault();
                const step = e.key === "ArrowDown" ? 1 : -1;
                onOptionIndexChange((i) => (i + step + options.length) % options.length);
              }
              return;
            }
            if (e.key === "ArrowUp" && !input.trim()) {
              const lastUser = [...currentMessages].reverse().find((m) => m.role === "user");
              if (lastUser?.content) {
                e.preventDefault();
                onSetInput(lastUser.content);
              }
              return;
            }
            if (e.key === "Enter" && !e.repeat) {
              e.preventDefault();
              onSend();
            }
          }}
          rows={2}
          placeholder={
            newSessionFeedRef
              ? t("chat.composer.placeholderArticle", { title: newSessionFeedRef.title })
              : t("chat.composer.placeholderDefault")
          }
          className="w-full resize-none bg-transparent text-[13px] leading-relaxed outline-none"
          style={{ color: "var(--ink)", minHeight: "44px", maxHeight: "180px" }}
        />

        <div className="mt-1.5 flex items-center justify-between gap-2 border-t pt-1.5" style={{ borderColor: "var(--border)" }}>
          <div className="flex items-center gap-1">
            <button
              type="button"
              onClick={() => {
                onInputChange(`${input}${input && !input.endsWith(" ") ? " " : ""}@`);
                composerRef.current?.focus();
              }}
              className="btn-base btn-ghost btn-sm px-1.5 text-[11.5px]"
              title={t("chat.composer.refTooltip")}
            >
              <AtSign size={12} />
              <span>{t("chat.composer.refButton")}</span>
            </button>
            {skills.length > 0 && (
              <button
                type="button"
                onClick={() => {
                  onInputChange("/");
                  composerRef.current?.focus();
                }}
                className="btn-base btn-ghost btn-sm px-1.5 text-[11.5px]"
                title={t("chat.composer.skillTooltip")}
              >
                <Terminal size={12} />
                <span>{t("chat.composer.skillButton")}</span>
              </button>
            )}
          </div>

          {streaming ? (
            <button
              type="button"
              onClick={onAbort}
              className="btn-base btn-secondary btn-sm"
              title={t("chat.composer.stopTooltip")}
            >
              <Square size={11} />
              <span>{t("chat.composer.stop")}</span>
            </button>
          ) : (
            <button
              type="button"
              disabled={!input.trim() || waitingInitialSession || needsHistory}
              onClick={onSend}
              className="btn-base btn-primary btn-sm"
            >
              <Send size={12} />
              <span>{t("chat.composer.send")}</span>
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
