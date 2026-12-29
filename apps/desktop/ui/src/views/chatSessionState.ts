import { defaultZhTranslator, type TranslateFn } from "../i18n/core";
import type { PiReferenceContext, PiSessionSummary } from "../lib/types";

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
 * Resolves the active session after the initial session list finishes loading.
 * Never hijacks an explicit new session (e.g. triggered by Reading View "AI 追问" or Mod+N).
 */
export function resolveInitialActiveSessionId(
  currentSessionId: string | null,
  sessions: ReadonlyArray<Pick<PiSessionSummary, "session_id">>,
  preferNewSession: boolean
): string | null {
  if (currentSessionId) return currentSessionId;
  if (preferNewSession) return null;
  return sessions[0]?.session_id ?? null;
}

/**
 * Replaces the clean new-session draft with a cross-view seed (e.g. Feed or Wiki "AI 追问")
 * so stale unsent references from a previous article never leak into the new discussion.
 */
export function applyCrossViewSeedDraft(
  prevDrafts: Record<string, ChatDraftState>,
  newSessionDraftKey: string,
  seedReference: PiReferenceContext | null,
  seedPrompt: string | null
): Record<string, ChatDraftState> {
  return {
    ...prevDrafts,
    [newSessionDraftKey]: {
      input: seedPrompt ?? "",
      references: seedReference ? [seedReference] : [],
    },
  };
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
