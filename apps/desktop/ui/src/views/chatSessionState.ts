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
  timeoutMs: number = PI_CONFIRM_EVOLUTION_TIMEOUT_MS
): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeoutPromise = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      reject(new Error(`沉淀到知识库超时（超过 ${Math.round(timeoutMs / 1000)} 秒），请稍后重试`));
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
export function buildArticleStarterPrompts(articleTitle: string): ArticleStarterPrompt[] {
  const title = articleTitle.trim() || "当前文章";
  return [
    {
      title: "方法论深度拆解",
      summary: "结合个人知识库与思维框架拆解核心观点，对照既有立场异同",
      prompt: `结合我的个人知识库，对《${title}》做方法论深度拆解，并检查与我既有立场的共识与分歧。`,
    },
    {
      title: "核心论点与脆弱前提",
      summary: "提炼关键论据、隐含假设，指出论证中最值得质疑的环节",
      prompt: `请提炼《${title}》的核心论点、关键证据与隐含前提，并指出其中最薄弱或最值得追问的环节。`,
    },
    {
      title: "与我的知识库对照",
      summary: "检索本地 Wiki 与历史写作，找出本文带来的真实信息增量",
      prompt: `检索我的个人知识库，对比《${title}》与我既有观点之间的共识、冲突，以及它带来了哪些新的信息增量。`,
    },
    {
      title: "反方视角与证伪检验",
      summary: "从对立视角挑战主要结论，给出可验证的证伪条件与二阶影响",
      prompt: `请从反方视角挑战《${title}》的主要结论，给出可验证的证伪条件，并推演可能的二阶影响。`,
    },
  ];
}
