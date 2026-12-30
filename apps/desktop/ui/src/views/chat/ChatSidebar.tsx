import { BookOpen, Plus, Search, Sparkles } from "lucide-react";
import type { NotifyFn } from "../../App";
import type { TranslateFn } from "../../i18n";
import type { PiReferenceContext, PiSessionSummary, PiSkillSummary } from "../../lib/types";
import { getSkillDisplay, getSkillTitle } from "../chatSessionState";

export interface UniqueChatCitation {
  code: string;
  kind: string;
  target_id: string;
  title: string;
}

interface ChatSessionSidebarProps {
  sessions: PiSessionSummary[];
  filteredSessions: PiSessionSummary[];
  sessionFilter: string;
  onSessionFilterChange: (value: string) => void;
  loadingSessions: boolean;
  activeSessionId: string | null;
  streaming: boolean;
  streamingSessionId: string | null;
  onNewSession: () => void;
  onSelectSession: (sessionId: string) => void;
  t: TranslateFn;
}

export function ChatSessionSidebar({
  sessions,
  filteredSessions,
  sessionFilter,
  onSessionFilterChange,
  loadingSessions,
  activeSessionId,
  streaming,
  streamingSessionId,
  onNewSession,
  onSelectSession,
  t,
}: ChatSessionSidebarProps) {
  return (
    <div
      className="flex w-[clamp(184px,16vw,220px)] shrink-0 flex-col border-r"
      style={{
        borderColor: "var(--border)",
        backgroundColor: "var(--bg-canvas)",
      }}
    >
      <div className="space-y-2 border-b p-2.5" style={{ borderColor: "var(--border)" }}>
        <button
          type="button"
          onClick={onNewSession}
          className="btn-base btn-secondary w-full justify-start"
          title={t("chat.sessions.newTooltip")}
        >
          <Plus size={13} />
          <span>{t("chat.sessions.newButton")}</span>
        </button>
        {sessions.length > 3 && (
          <div className="search-field relative flex items-center">
            <Search
              size={12}
              className="pointer-events-none absolute left-2.5"
              style={{ color: "var(--ink-muted)" }}
            />
            <input
              type="text"
              value={sessionFilter}
              onChange={(e) => onSessionFilterChange(e.target.value)}
              placeholder={t("chat.sessions.filterPlaceholder")}
              aria-label={t("chat.sessions.filterAria")}
              className="input-desktop w-full text-[12px]"
              style={{ height: "25px" }}
            />
          </div>
        )}
      </div>
      <div className="scroll-region flex-1 space-y-0.5 p-2">
        {loadingSessions && sessions.length === 0 ? (
          <div className="px-2 py-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {t("chat.sessions.loading")}
          </div>
        ) : filteredSessions.length === 0 ? (
          <div className="px-2 py-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {sessionFilter ? t("chat.sessions.emptyFiltered") : t("chat.sessions.empty")}
          </div>
        ) : (
          filteredSessions.map((s) => (
            <button
              key={s.session_id}
              type="button"
              aria-selected={s.session_id === activeSessionId}
              onClick={() => onSelectSession(s.session_id)}
              title={s.title}
              className="list-row flex w-full min-w-0 flex-col rounded-[5px] px-2.5 py-2 text-left"
            >
              <span className="block w-full truncate text-[12.5px] font-medium" style={{ color: "var(--ink)" }}>
                {s.title}
              </span>
              <span className="mt-0.5 flex w-full items-center justify-between text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                <span className="truncate">
                  {s.active_skill
                    ? getSkillTitle(s.active_skill, t)
                    : t("shell.menu.navChat")}
                </span>
                <span className="shrink-0 pl-1">
                  {streaming && streamingSessionId === s.session_id
                    ? t("chat.sessions.streaming")
                    : t("common.itemCount", { count: s.message_count })}
                </span>
              </span>
            </button>
          ))
        )}
      </div>
    </div>
  );
}

interface ChatContextSidebarProps {
  activeSession: PiSessionSummary | null;
  currentMessagesCount: number;
  attachedFeedRef: PiReferenceContext | null;
  skills: PiSkillSummary[];
  onPickSkill: (skill: PiSkillSummary) => void;
  uniqueCitations: UniqueChatCitation[];
  wikiPageLabel: string;
  onJumpResolvedWiki: (target: string) => void;
  onNotify: NotifyFn;
  t: TranslateFn;
}

export function ChatContextSidebar({
  activeSession,
  currentMessagesCount,
  attachedFeedRef,
  skills,
  onPickSkill,
  uniqueCitations,
  wikiPageLabel,
  onJumpResolvedWiki,
  onNotify,
  t,
}: ChatContextSidebarProps) {
  return (
    <div
      className="scroll-region w-[clamp(214px,18vw,248px)] shrink-0 border-l p-3"
      style={{
        borderColor: "var(--border)",
        backgroundColor: "var(--bg-canvas)",
      }}
    >
      <h3 className="mb-2 text-[12px] font-semibold" style={{ color: "var(--ink)" }}>
        {t("chat.right.title")}
      </h3>

      <div className="mb-4 space-y-1.5 text-[12px]">
        <div className="flex items-center justify-between">
          <span style={{ color: "var(--ink-muted)" }}>{t("chat.right.modeLabel")}</span>
          <span>{t("chat.right.modeValue")}</span>
        </div>
        <div className="flex items-center justify-between">
          <span style={{ color: "var(--ink-muted)" }}>{t("chat.right.skillLabel")}</span>
          <span style={{ color: "var(--accent)" }}>
            {activeSession?.active_skill
              ? getSkillTitle(activeSession.active_skill, t)
              : t("chat.right.generalChat")}
          </span>
        </div>
        <div className="flex items-center justify-between tabular-nums">
          <span style={{ color: "var(--ink-muted)" }}>{t("chat.right.messageCountLabel")}</span>
          <span>{currentMessagesCount}</span>
        </div>
        {attachedFeedRef && (
          <div
            className="mt-2 rounded-[5px] border p-2"
            style={{
              borderColor: "var(--border-strong)",
              backgroundColor: "var(--bg-surface)",
            }}
          >
            <div className="mb-0.5 flex items-center gap-1 text-[11px] font-medium" style={{ color: "var(--accent)" }}>
              <BookOpen size={11} />
              <span>{t("chat.right.articleContext")}</span>
            </div>
            <div
              className="line-clamp-2 text-[11.5px] leading-snug"
              style={{ color: "var(--ink)" }}
              title={attachedFeedRef.title}
            >
              {attachedFeedRef.title}
            </div>
          </div>
        )}
      </div>

      <h4 className="mb-1.5 flex items-center gap-1 text-[12px] font-semibold">
        <Sparkles size={12} style={{ color: "var(--accent)" }} />
        <span>{t("chat.right.skillsHeading", { count: skills.length })}</span>
      </h4>
      <div className="mb-4 space-y-1">
        {skills.map((sk) => {
          const disp = getSkillDisplay(sk, t);
          return (
            <button
              key={sk.name}
              type="button"
              onClick={() => onPickSkill(sk)}
              title={`/${sk.name} — ${disp.summary}`}
              className="list-row block w-full rounded-[4px] px-2 py-1.5 text-left text-[12px]"
            >
              <div className="flex items-baseline justify-between gap-1.5">
                <span className="truncate font-medium" style={{ color: "var(--ink)" }}>
                  {disp.title}
                </span>
              </div>
              <div className="mt-0.5 line-clamp-2 text-[11px] leading-snug" style={{ color: "var(--ink-muted)" }}>
                {disp.summary}
              </div>
            </button>
          );
        })}
      </div>

      <h4 className="mb-1.5 text-[12px] font-semibold">{t("chat.right.citationsHeading")}</h4>
      {uniqueCitations.length === 0 ? (
        <div className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
          {t("chat.right.citationsEmpty")}
        </div>
      ) : (
        <div className="space-y-1">
          {uniqueCitations.map((c, idx) => (
            <button
              key={`${c.target_id}-${idx}`}
              type="button"
              onClick={() => {
                if (c.kind === "wiki") onJumpResolvedWiki(c.target_id);
                else onNotify(t("chat.citation.sourceToast", { source: c.title || c.target_id }));
              }}
              title={c.title}
              className="list-row block w-full rounded-[4px] px-2 py-1 text-left text-[12px]"
            >
              <div className="truncate font-medium" style={{ color: "var(--ink)" }}>
                {c.title}
              </div>
              {c.code !== wikiPageLabel && c.code !== c.title && (
                <div className="font-mono text-[10.5px]" style={{ color: "var(--accent)" }}>
                  [{c.code}]
                </div>
              )}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
