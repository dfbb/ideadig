import { defaultZhTranslator, type TranslateFn, type TranslationKey } from "../i18n/core";
import type {
  PiChatEvent,
  PiReferenceContext,
  PiSessionMessageDto,
  PiSessionSummary,
  PiSkillSummary,
} from "../lib/types";
import type { ChatMessage } from "./chat/ChatMessageItem";

const SKILL_META_KEYS: Record<string, { titleKey: TranslationKey; summaryKey: TranslationKey }> = {
  "contradiction-audit": {
    titleKey: "chat.skill.contradiction-audit.title",
    summaryKey: "chat.skill.contradiction-audit.summary",
  },
  "methodology-deep-dive": {
    titleKey: "chat.skill.methodology-deep-dive.title",
    summaryKey: "chat.skill.methodology-deep-dive.summary",
  },
  pptx: {
    titleKey: "chat.skill.pptx.title",
    summaryKey: "chat.skill.pptx.summary",
  },
  "topic-research": {
    titleKey: "chat.skill.topic-research.title",
    summaryKey: "chat.skill.topic-research.summary",
  },
  "writing-coach": {
    titleKey: "chat.skill.writing-coach.title",
    summaryKey: "chat.skill.writing-coach.summary",
  },
};

export function getSkillDisplay(
  skill: PiSkillSummary,
  t: TranslateFn = defaultZhTranslator
): { title: string; summary: string } {
  const mapped = SKILL_META_KEYS[skill.name];
  if (mapped) return { title: t(mapped.titleKey), summary: t(mapped.summaryKey) };
  return { title: `/${skill.name}`, summary: skill.description };
}

export function getSkillTitle(
  skillName: string,
  t: TranslateFn = defaultZhTranslator
): string {
  const mapped = SKILL_META_KEYS[skillName];
  return mapped ? t(mapped.titleKey) : `/${skillName}`;
}

/**
 * Splits reasoning blocks (`<think>...</think>`, orphan `...</think>` from servers that
 * inject `<think>` in the prompt template, or unclosed `<think>...`) out of visible text.
 */
function splitThinkContent(raw: string): { thinking: string; content: string } {
  const thoughtParts: string[] = [];
  let text = raw;

  // 1. Matched <think>...</think> blocks
  let openIdx = text.indexOf("<think>");
  while (openIdx !== -1) {
    const closeIdx = text.indexOf("</think>", openIdx + 7);
    if (closeIdx !== -1) {
      thoughtParts.push(text.slice(openIdx + 7, closeIdx));
      text = text.slice(0, openIdx) + text.slice(closeIdx + 8);
      openIdx = text.indexOf("<think>");
    } else {
      // Unclosed <think>... still streaming
      thoughtParts.push(text.slice(openIdx + 7));
      text = text.slice(0, openIdx);
      break;
    }
  }

  // 2. Orphan ...</think> prefix (local SGLang/vLLM prompt-template <think>)
  let orphanClose = text.indexOf("</think>");
  while (orphanClose !== -1) {
    thoughtParts.push(text.slice(0, orphanClose));
    text = text.slice(orphanClose + 8);
    orphanClose = text.indexOf("</think>");
  }

  return {
    thinking: thoughtParts.join("\n").trim(),
    content: text.replace(/^\s+/, ""),
  };
}

export interface ChatDraftState {
  input: string;
  references: PiReferenceContext[];
}

export interface ArticleStarterPrompt {
  title: string;
  summary: string;
  prompt: string;
}

/**
 * Frontend safety timeout for `piConfirmEvolution` (slightly above the 90s backend deadline)
 * so the UI button can never remain permanently stuck in "沉淀中…".
 */
export const PI_CONFIRM_EVOLUTION_TIMEOUT_MS = 105_000;

export interface ConfirmEvolutionPayload {
  summary_note: string;
  source_refs: string[];
}

/**
 * Builds the `piConfirmEvolution` request payload with full follow-up context (instead of
 * truncating at 200 chars) and attaches the active reading article ID when present.
 */
export function buildConfirmEvolutionPayload(
  msg: { content: string; proposalSummary?: string; citations: ReadonlyArray<{ target_id: string }> },
  attachedFeedRef: PiReferenceContext | null
): ConfirmEvolutionPayload {
  const trimmedProposal = msg.proposalSummary?.trim() ?? "";
  const trimmedContent = msg.content.trim().slice(0, 4_000);
  const summaryNote =
    trimmedProposal && trimmedContent && !trimmedContent.includes(trimmedProposal)
      ? `${trimmedProposal}\n\n${trimmedContent}`.slice(0, 4_000)
      : trimmedProposal || trimmedContent;

  const refs: string[] = [];
  if (attachedFeedRef?.kind === "feed" && attachedFeedRef.id.trim()) {
    refs.push(attachedFeedRef.id.trim());
  }
  for (const c of msg.citations) {
    const id = c.target_id.trim();
    if (id && !refs.includes(id)) {
      refs.push(id);
    }
  }
  return {
    summary_note: summaryNote,
    source_refs: refs,
  };
}

/**
 * Races an async evolution call against a hard deadline, always cleaning up its timer
 * when settled so a hung IPC call can never leave a message permanently in "沉淀中…".
 */
export async function withEvolutionTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number = PI_CONFIRM_EVOLUTION_TIMEOUT_MS,
  t: TranslateFn = defaultZhTranslator
): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeoutPromise = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      reject(new Error(t("chat.evolution.timeout", { seconds: Math.round(timeoutMs / 1000) })));
    }, timeoutMs);
  });
  try {
    return await Promise.race([promise, timeoutPromise]);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

/**
 * Builds focused starter prompts for discussing the currently attached reading article.
 */
export function buildArticleStarterPrompts(
  articleTitle: string,
  t: TranslateFn = defaultZhTranslator
): ArticleStarterPrompt[] {
  const title = articleTitle.trim() || t("chat.article.currentLabel");
  return [
    {
      title: t("chat.articleStarter.methodology.title"),
      summary: t("chat.articleStarter.methodology.summary"),
      prompt: t("chat.articleStarter.methodology.prompt", { title }),
    },
    {
      title: t("chat.articleStarter.arguments.title"),
      summary: t("chat.articleStarter.arguments.summary"),
      prompt: t("chat.articleStarter.arguments.prompt", { title }),
    },
    {
      title: t("chat.articleStarter.wikiCompare.title"),
      summary: t("chat.articleStarter.wikiCompare.summary"),
      prompt: t("chat.articleStarter.wikiCompare.prompt", { title }),
    },
    {
      title: t("chat.articleStarter.counterview.title"),
      summary: t("chat.articleStarter.counterview.summary"),
      prompt: t("chat.articleStarter.counterview.prompt", { title }),
    },
  ];
}

export const NEW_SESSION_DRAFT_KEY = "__new__";

export interface EvolvingTurnState {
  sessionId: string;
  startedAtMs: number;
}

export interface ChatSessionState {
  sessions: PiSessionSummary[];
  loadingSessions: boolean;
  activeSessionId: string | null;
  explicitNewSession: boolean;
  messagesBySession: Record<string, ChatMessage[]>;
  sessionRefsBySession: Record<string, PiReferenceContext[]>;
  draftsBySession: Record<string, ChatDraftState>;
  sending: boolean;
  streamingSessionId: string | null;
  settledTurnIds: Record<string, true>;
  evolvingByTurnId: Record<string, EvolvingTurnState>;
}

export type ChatSessionAction =
  | { type: "sessions_loaded"; sessions: PiSessionSummary[] }
  | { type: "select_session"; sessionId: string }
  | { type: "history_loaded"; sessionId: string; messages: PiSessionMessageDto[] }
  | { type: "start_new_session" }
  | { type: "apply_cross_view_seed"; reference: PiReferenceContext | null; prompt: string }
  | { type: "set_draft_input"; input: string }
  | { type: "add_draft_reference"; reference: PiReferenceContext }
  | { type: "remove_draft_reference"; kind: PiReferenceContext["kind"]; id: string }
  | { type: "send_preparing" }
  | {
      type: "send_started";
      sessionId: string;
      turnId: string;
      userText: string;
      references: PiReferenceContext[];
    }
  | { type: "send_failed"; draftKey: string; restoredText?: string }
  | { type: "pi_event"; event: PiChatEvent; formatError: (error: string) => string }
  | { type: "abort_succeeded"; sessionId: string }
  | { type: "evolution_started"; sessionId: string; turnId: string; startedAtMs: number }
  | { type: "evolution_succeeded"; sessionId: string; turnId: string; commitOid: string }
  | { type: "evolution_failed"; turnId: string }
  | { type: "evolution_timeout_tick"; nowMs: number; timeoutMs?: number };

export function createInitialChatSessionState(hasInitialSeed: boolean): ChatSessionState {
  return {
    sessions: [],
    loadingSessions: true,
    activeSessionId: null,
    explicitNewSession: hasInitialSeed,
    messagesBySession: {},
    sessionRefsBySession: {},
    draftsBySession: {},
    sending: false,
    streamingSessionId: null,
    settledTurnIds: {},
    evolvingByTurnId: {},
  };
}

function getDraftKey(state: ChatSessionState): string {
  return state.activeSessionId ?? NEW_SESSION_DRAFT_KEY;
}

function mergeReferences(
  existing: ReadonlyArray<PiReferenceContext>,
  incoming: ReadonlyArray<PiReferenceContext>
): PiReferenceContext[] {
  const merged = [...existing];
  for (const ref of incoming) {
    if (!merged.some((item) => item.id === ref.id && item.kind === ref.kind)) {
      merged.push(ref);
    }
  }
  return merged;
}

function reducePiEvent(
  state: ChatSessionState,
  event: PiChatEvent,
  formatError: (error: string) => string
): ChatSessionState {
  if (event.kind === "thinking") return state;

  const list = [...(state.messagesBySession[event.session_id] ?? [])];
  let idx = list.findIndex((m) => m.id === event.turn_id);
  if (idx === -1) {
    list.push({
      id: event.turn_id,
      role: "assistant",
      content: "",
      tools: [],
      citations: [],
    });
    idx = list.length - 1;
  }
  const msg: ChatMessage = {
    ...list[idx],
    tools: [...list[idx].tools],
    citations: [...list[idx].citations],
  };

  let settledTurnIds = state.settledTurnIds;
  let streamingSessionId = state.streamingSessionId;

  if (event.kind === "delta" && event.text) {
    msg.streamingText = (msg.streamingText ?? msg.content) + event.text;
    const parsed = splitThinkContent(msg.streamingText);
    msg.content = parsed.content;
    if (parsed.thinking) msg.thinking = parsed.thinking;
  } else if (event.kind === "tool_start" && event.tool_name) {
    msg.tools.push({ name: event.tool_name, args: event.tool_args ?? "{}", done: false });
  } else if (event.kind === "tool_end" && event.tool_name) {
    const revIdx = [...msg.tools].reverse().findIndex((t) => t.name === event.tool_name && !t.done);
    if (revIdx >= 0) {
      const realIdx = msg.tools.length - 1 - revIdx;
      msg.tools[realIdx] = { ...msg.tools[realIdx], output: event.tool_output, done: true };
    }
  } else if (event.kind === "citation" && event.citation) {
    if (!msg.citations.some((c) => c.code === event.citation!.code)) {
      msg.citations.push(event.citation);
    }
  } else if (event.kind === "evolution_proposal" && event.proposal_summary) {
    msg.proposalSummary = event.proposal_summary;
  } else if (event.kind === "error") {
    if (event.error) {
      msg.isError = true;
      msg.content += `\n\n> ${formatError(event.error)}`;
    }
    delete msg.streamingText;
    settledTurnIds = { ...state.settledTurnIds, [event.turn_id]: true };
    if (streamingSessionId === event.session_id) streamingSessionId = null;
  } else if (event.kind === "done") {
    if (event.text?.trim()) {
      const parsed = splitThinkContent(event.text);
      msg.content = parsed.content;
      if (parsed.thinking) msg.thinking = parsed.thinking;
    }
    delete msg.streamingText;
    settledTurnIds = { ...state.settledTurnIds, [event.turn_id]: true };
    if (streamingSessionId === event.session_id) streamingSessionId = null;
  }

  list[idx] = msg;
  return {
    ...state,
    streamingSessionId,
    settledTurnIds,
    messagesBySession: { ...state.messagesBySession, [event.session_id]: list },
  };
}

export function reduceChatSession(
  state: ChatSessionState,
  action: ChatSessionAction
): ChatSessionState {
  switch (action.type) {
    case "sessions_loaded": {
      const nextActiveSessionId =
        state.activeSessionId ??
        (state.explicitNewSession ? null : action.sessions[0]?.session_id ?? null);
      return {
        ...state,
        sessions: action.sessions,
        loadingSessions: false,
        activeSessionId: nextActiveSessionId,
      };
    }
    case "select_session":
      return {
        ...state,
        explicitNewSession: false,
        activeSessionId: action.sessionId,
      };
    case "history_loaded": {
      if (state.messagesBySession[action.sessionId]) return state;
      const history: ChatMessage[] = action.messages.map((m) => {
        const parsed =
          m.role === "user" ? { thinking: "", content: m.content } : splitThinkContent(m.content);
        return {
          id: m.id,
          role: m.role === "user" ? "user" : "assistant",
          content: parsed.content,
          thinking: parsed.thinking || undefined,
          tools: [],
          citations: [],
        };
      });
      return {
        ...state,
        messagesBySession: { ...state.messagesBySession, [action.sessionId]: history },
      };
    }
    case "start_new_session":
      return {
        ...state,
        explicitNewSession: true,
        activeSessionId: null,
      };
    case "apply_cross_view_seed":
      return {
        ...state,
        explicitNewSession: true,
        activeSessionId: null,
        draftsBySession: {
          ...state.draftsBySession,
          [NEW_SESSION_DRAFT_KEY]: {
            input: action.prompt,
            references: action.reference ? [action.reference] : [],
          },
        },
      };
    case "set_draft_input": {
      const key = getDraftKey(state);
      const cur = state.draftsBySession[key] ?? { input: "", references: [] };
      if (cur.input === action.input) return state;
      return {
        ...state,
        draftsBySession: { ...state.draftsBySession, [key]: { ...cur, input: action.input } },
      };
    }
    case "add_draft_reference": {
      const key = getDraftKey(state);
      const cur = state.draftsBySession[key] ?? { input: "", references: [] };
      if (cur.references.some((r) => r.id === action.reference.id && r.kind === action.reference.kind)) {
        return state;
      }
      return {
        ...state,
        draftsBySession: {
          ...state.draftsBySession,
          [key]: { ...cur, references: [...cur.references, action.reference] },
        },
      };
    }
    case "remove_draft_reference": {
      const key = getDraftKey(state);
      const cur = state.draftsBySession[key];
      if (!cur) return state;
      const nextRefs = cur.references.filter(
        (r) => !(r.kind === action.kind && r.id === action.id)
      );
      if (nextRefs.length === cur.references.length) return state;
      return {
        ...state,
        draftsBySession: {
          ...state.draftsBySession,
          [key]: { ...cur, references: nextRefs },
        },
      };
    }
    case "send_preparing":
      return state.sending ? state : { ...state, sending: true };
    case "send_started": {
      const draftKey = getDraftKey(state);
      const existing = state.messagesBySession[action.sessionId] ?? [];
      const reply: ChatMessage = existing.find((m) => m.id === action.turnId) ?? {
        id: action.turnId,
        role: "assistant",
        content: "",
        tools: [],
        citations: [],
      };
      const sessionRefsBySession =
        action.references.length > 0
          ? {
              ...state.sessionRefsBySession,
              [action.sessionId]: mergeReferences(
                state.sessionRefsBySession[action.sessionId] ?? [],
                action.references
              ),
            }
          : state.sessionRefsBySession;
      return {
        ...state,
        sending: false,
        explicitNewSession: false,
        activeSessionId: action.sessionId,
        streamingSessionId: state.settledTurnIds[action.turnId]
          ? state.streamingSessionId
          : action.sessionId,
        sessionRefsBySession,
        draftsBySession: {
          ...state.draftsBySession,
          [draftKey]: { input: "", references: [] },
        },
        messagesBySession: {
          ...state.messagesBySession,
          [action.sessionId]: [
            ...existing.filter((m) => m.id !== action.turnId),
            { id: `u-${action.turnId}`, role: "user", content: action.userText, tools: [], citations: [] },
            reply,
          ],
        },
      };
    }
    case "send_failed": {
      const cur = state.draftsBySession[action.draftKey] ?? { input: "", references: [] };
      const restored =
        action.restoredText !== undefined
          ? cur.input
            ? `${action.restoredText}\n${cur.input}`
            : action.restoredText
          : cur.input;
      return {
        ...state,
        sending: false,
        streamingSessionId: null,
        draftsBySession:
          action.restoredText !== undefined
            ? { ...state.draftsBySession, [action.draftKey]: { ...cur, input: restored } }
            : state.draftsBySession,
      };
    }
    case "pi_event":
      return reducePiEvent(state, action.event, action.formatError);
    case "abort_succeeded": {
      const existing = state.messagesBySession[action.sessionId];
      const nextMessagesBySession = existing
        ? {
            ...state.messagesBySession,
            [action.sessionId]: existing.map((m, idx, arr) =>
              idx === arr.length - 1 && m.role === "assistant" && !m.content
                ? { ...m, aborted: true }
                : m
            ),
          }
        : state.messagesBySession;
      return {
        ...state,
        sending: false,
        streamingSessionId:
          state.streamingSessionId === action.sessionId ? null : state.streamingSessionId,
        messagesBySession: nextMessagesBySession,
      };
    }
    case "evolution_started": {
      if (state.evolvingByTurnId[action.turnId]) return state;
      return {
        ...state,
        evolvingByTurnId: {
          ...state.evolvingByTurnId,
          [action.turnId]: {
            sessionId: action.sessionId,
            startedAtMs: action.startedAtMs,
          },
        },
      };
    }
    case "evolution_succeeded": {
      const nextEvolving = { ...state.evolvingByTurnId };
      delete nextEvolving[action.turnId];
      const existing = state.messagesBySession[action.sessionId];
      const nextMessagesBySession = existing
        ? {
            ...state.messagesBySession,
            [action.sessionId]: existing.map((m) =>
              m.id === action.turnId ? { ...m, evolvedCommit: action.commitOid } : m
            ),
          }
        : state.messagesBySession;
      return {
        ...state,
        evolvingByTurnId: nextEvolving,
        messagesBySession: nextMessagesBySession,
      };
    }
    case "evolution_failed": {
      if (!state.evolvingByTurnId[action.turnId]) return state;
      const nextEvolving = { ...state.evolvingByTurnId };
      delete nextEvolving[action.turnId];
      return { ...state, evolvingByTurnId: nextEvolving };
    }
    case "evolution_timeout_tick": {
      const timeoutMs = action.timeoutMs ?? PI_CONFIRM_EVOLUTION_TIMEOUT_MS;
      let changed = false;
      const nextEvolving: Record<string, EvolvingTurnState> = {};
      for (const [turnId, entry] of Object.entries(state.evolvingByTurnId)) {
        if (action.nowMs - entry.startedAtMs >= timeoutMs) {
          changed = true;
        } else {
          nextEvolving[turnId] = entry;
        }
      }
      return changed ? { ...state, evolvingByTurnId: nextEvolving } : state;
    }
  }
}
