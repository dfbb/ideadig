import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  AtSign,
  BookMarked,
  BookOpen,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  PenTool,
  Plus,
  RotateCcw,
  Search,
  Send,
  Settings,
  Sparkles,
  Square,
  Terminal,
  X,
} from "lucide-react";
import type { NotifyFn } from "../App";
import {
  corpusSearch,
  onPiChatEvent,
  piAbortSession,
  piConfirmEvolution,
  piListSessions,
  piListSkills,
  piSendMessage,
  wikiList,
  wikiSearch,
} from "../lib/ipc";
import type {
  CorpusHit,
  PiChatEvent,
  PiReferenceContext,
  PiSessionSummary,
  PiSkillSummary,
  WikiSearchHit,
} from "../lib/types";
import { MarkdownView } from "../components/MarkdownView";
import {
  defaultZhTranslator,
  useI18n,
  type TranslateFn,
  type TranslationKey,
} from "../i18n";
import {
  PI_CONFIRM_EVOLUTION_TIMEOUT_MS,
  applyCrossViewSeedDraft,
  buildArticleStarterPrompts,
  buildConfirmEvolutionPayload,
  resolveInitialActiveSessionId,
  withEvolutionTimeout,
  type ChatDraftState,
} from "./chatSessionState";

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

const WIKI_DIR_KEYS: Record<string, TranslationKey> = {
  claims: "chat.wikiDir.claims",
  concepts: "chat.wikiDir.concepts",
  digests: "chat.wikiDir.digests",
  contradictions: "chat.wikiDir.contradictions",
  opportunities: "chat.wikiDir.opportunities",
  directions: "chat.wikiDir.directions",
};

const STARTER_PROMPT_SPECS: ReadonlyArray<{
  id: string;
  titleKey: TranslationKey;
  promptKey: TranslationKey;
  commandPrefix?: string;
}> = [
  {
    id: "blindspot",
    titleKey: "chat.starter.blindspot.title",
    promptKey: "chat.starter.blindspot.prompt",
  },
  {
    id: "topic-research",
    titleKey: "chat.starter.topicResearch.title",
    promptKey: "chat.starter.topicResearch.prompt",
    commandPrefix: "/skill:topic-research ",
  },
  {
    id: "methodology",
    titleKey: "chat.starter.methodology.title",
    promptKey: "chat.starter.methodology.prompt",
    commandPrefix: "/skill:methodology-deep-dive ",
  },
  {
    id: "writing-coach",
    titleKey: "chat.starter.writingCoach.title",
    promptKey: "chat.starter.writingCoach.prompt",
    commandPrefix: "/skill:writing-coach ",
  },
];

function getSkillDisplay(skill: PiSkillSummary, t: TranslateFn): { title: string; summary: string } {
  const mapped = SKILL_META_KEYS[skill.name];
  if (mapped) return { title: t(mapped.titleKey), summary: t(mapped.summaryKey) };
  return { title: `/${skill.name}`, summary: skill.description };
}

function getSkillTitle(skillName: string, t: TranslateFn): string {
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

interface ChatToolCall {
  name: string;
  args: string;
  output?: string;
  done: boolean;
}

interface ChatCitation {
  code: string;
  title: string;
  target_id: string;
  kind: "wiki" | "corpus" | "source";
}

interface ChatMessage {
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

interface ChatViewProps {
  onDirtyChange: (dirty: boolean) => void;
  seedReference?: PiReferenceContext | null;
  seedPrompt?: string | null;
  seedSeq?: number;
  newSessionSeq?: number;
  onConsumeSeed: () => void;
  onJumpToWiki: (wikiId: string) => void;
  onTransferToStudio: (topic: string, wikiIds: string[]) => void;
  onJumpSettings?: (section: "models" | "sources" | "corpus") => void;
  onNotify: NotifyFn;
}

const NEW_SESSION_DRAFT_KEY = "__new__";

export function ChatView({
  onDirtyChange,
  seedReference,
  seedPrompt,
  seedSeq = 0,
  newSessionSeq = 0,
  onConsumeSeed,
  onJumpToWiki,
  onTransferToStudio,
  onJumpSettings,
  onNotify,
}: ChatViewProps) {
  const { t } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
  const [leftPanelOpen, setLeftPanelOpen] = useState(true);
  const [wikiTitleMap, setWikiTitleMap] = useState<Map<string, { id: string; title: string }>>(
    () => new Map()
  );
  const [wikiIndexReady, setWikiIndexReady] = useState(false);

  useEffect(() => {
    let cancelled = false;
    void wikiList({ preview_only: true, limit: 500 })
      .then((pages) => {
        if (cancelled) return;
        const map = new Map<string, { id: string; title: string }>();
        for (const p of pages) {
          const entry = { id: p.id, title: p.title };
          const noExt = p.path.replace(/\.md$/i, "");
          const noPages = noExt.replace(/^pages\//i, "");
          const leaf = noPages.split("/").pop() ?? noPages;
          map.set(p.id, entry);
          map.set(p.path, entry);
          map.set(noExt, entry);
          map.set(noPages, entry);
          if (!map.has(leaf)) map.set(leaf, entry);
        }
        setWikiTitleMap(map);
        setWikiIndexReady(true);
      })
      .catch(() => {
        if (!cancelled) setWikiIndexReady(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const lookupWikiEntry = useCallback(
    (target: string) => {
      const clean = target.trim().replace(/^W:/i, "").replace(/\.md$/i, "");
      const noPages = clean.replace(/^pages\//i, "");
      return (
        wikiTitleMap.get(clean) ??
        wikiTitleMap.get(noPages) ??
        wikiTitleMap.get(noPages.split("/").pop() ?? noPages) ??
        null
      );
    },
    [wikiTitleMap]
  );

  const resolveWikiLabel = useCallback(
    (target: string) => {
      const found = lookupWikiEntry(target);
      if (found) return found.title;
      const noPages = target.trim().replace(/^W:/i, "").replace(/\.md$/i, "").replace(/^pages\//i, "");
      const [dir, ...rest] = noPages.split("/");
      const leaf = (rest.length > 0 ? rest.join("/") : dir).replace(/[-_]+/g, " ");
      const prefixKey = rest.length > 0 ? WIKI_DIR_KEYS[dir.toLowerCase()] : undefined;
      return prefixKey ? `${t(prefixKey)} · ${leaf}` : leaf;
    },
    [lookupWikiEntry, t]
  );

  const handleJumpResolvedWiki = useCallback(
    (target: string) => {
      const found = lookupWikiEntry(target);
      if (found) {
        onJumpToWiki(found.id);
      } else if (wikiIndexReady) {
        onNotify(t("chat.citation.archivedNotice"));
      } else {
        onJumpToWiki(target.trim().replace(/^W:/i, "").replace(/\.md$/i, ""));
      }
    },
    [lookupWikiEntry, wikiIndexReady, onJumpToWiki, onNotify, t]
  );
  const hasInitialSeed = Boolean(seedReference || seedPrompt);
  const [sessions, setSessions] = useState<PiSessionSummary[]>([]);
  const [sessionFilter, setSessionFilter] = useState("");
  const [loadingSessions, setLoadingSessions] = useState(true);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [explicitNewSession, setExplicitNewSession] = useState(hasInitialSeed);
  const preferNewSessionRef = useRef(hasInitialSeed);
  const lastSeedSeqRef = useRef(0);
  const [messagesBySession, setMessagesBySession] = useState<Record<string, ChatMessage[]>>({});
  const [sessionRefsBySession, setSessionRefsBySession] = useState<
    Record<string, PiReferenceContext[]>
  >({});
  const [historyError, setHistoryError] = useState("");
  const [retryHistory, setRetryHistory] = useState(0);
  const needsHistory = !!activeSessionId && !messagesBySession[activeSessionId];
  const waitingInitialSession = loadingSessions && activeSessionId === null && !explicitNewSession;

  const [skills, setSkills] = useState<PiSkillSummary[]>([]);
  const [draftsBySession, setDraftsBySession] = useState<Record<string, ChatDraftState>>({});
  const draftKey = activeSessionId ?? NEW_SESSION_DRAFT_KEY;
  const input = draftsBySession[draftKey]?.input ?? "";
  const references = draftsBySession[draftKey]?.references ?? [];
  const setInput = useCallback(
    (updater: string | ((prev: string) => string)) => {
      setDraftsBySession((prev) => {
        const cur = prev[draftKey] ?? { input: "", references: [] };
        const nextVal = typeof updater === "function" ? updater(cur.input) : updater;
        return { ...prev, [draftKey]: { ...cur, input: nextVal } };
      });
    },
    [draftKey]
  );
  const setReferences = useCallback(
    (
      updater:
        | PiReferenceContext[]
        | ((prev: PiReferenceContext[]) => PiReferenceContext[])
    ) => {
      setDraftsBySession((prev) => {
        const cur = prev[draftKey] ?? { input: "", references: [] };
        const nextRefs = typeof updater === "function" ? updater(cur.references) : updater;
        return { ...prev, [draftKey]: { ...cur, references: nextRefs } };
      });
    },
    [draftKey]
  );

  const [streaming, setStreaming] = useState(false);
  const [streamingSessionId, setStreamingSessionId] = useState<string | null>(null);
  const [evolvingIds, setEvolvingIds] = useState<Set<string>>(new Set());
  const [evolvingStartedAt, setEvolvingStartedAt] = useState<Record<string, number>>({});
  const [evolvingNow, setEvolvingNow] = useState<number>(() => Date.now());
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({});
  const [rightPanelOpen, setRightPanelOpen] = useState(() =>
    typeof window !== "undefined" ? window.matchMedia("(min-width: 1180px)").matches : true
  );
  const lastNewSeqRef = useRef(newSessionSeq);

  useEffect(() => {
    if (evolvingIds.size === 0) return;
    setEvolvingNow(Date.now());
    const id = window.setInterval(() => setEvolvingNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [evolvingIds.size]);

  // Autocomplete popovers
  const [slashOpen, setSlashOpen] = useState(false);
  const [atOpen, setAtOpen] = useState(false);
  const [atQuery, setAtQuery] = useState("");
  const [searching, setSearching] = useState(false);
  const [optionIndex, setOptionIndex] = useState(0);
  const [atWikiHits, setAtWikiHits] = useState<WikiSearchHit[]>([]);
  const [atCorpusHits, setAtCorpusHits] = useState<CorpusHit[]>([]);

  const dirty = streaming || evolvingIds.size > 0 || !!input || references.length > 0;
  useEffect(() => { onDirtyChange(dirty); }, [dirty, onDirtyChange]);

  const composer = useRef<HTMLTextAreaElement>(null);
  const messagesRef = useRef<HTMLDivElement>(null);
  const followOutput = useRef(true);

  useEffect(() => {
    if (!activeSessionId || !needsHistory) return;
    let cancelled = false;
    setHistoryError("");
    piListSessions(activeSessionId)
      .then(([session]) => {
        if (cancelled) return;
        const history: ChatMessage[] = (session?.messages ?? []).map((m) => {
          const parsed = m.role === "user" ? { thinking: "", content: m.content } : splitThinkContent(m.content);
          return {
            id: m.id,
            role: m.role === "user" ? "user" : "assistant",
            content: parsed.content,
            thinking: parsed.thinking || undefined,
            tools: [],
            citations: [],
          };
        });
        setMessagesBySession((prev) => prev[activeSessionId] ? prev : { ...prev, [activeSessionId]: history });
      })
      .catch((err) => { if (!cancelled) setHistoryError(String(err)); });
    return () => { cancelled = true; };
  }, [activeSessionId, needsHistory, retryHistory]);

  // Load skills and historical sessions independently so the chat shell renders immediately.
  useEffect(() => {
    let cancelled = false;
    setLoadingSessions(true);

    piListSkills()
      .then((skillList) => {
        if (!cancelled) setSkills(skillList);
      })
      .catch((err) => {
        if (!cancelled) onNotify(tRef.current("chat.error.loadSkills", { error: String(err) }));
      });

    piListSessions()
      .then((sessList) => {
        if (cancelled) return;
        setSessions(sessList);
        setActiveSessionId((id) =>
          resolveInitialActiveSessionId(id, sessList, preferNewSessionRef.current)
        );
      })
      .catch((err) => {
        if (!cancelled) onNotify(tRef.current("chat.error.loadSessions", { error: String(err) }));
      })
      .finally(() => {
        if (!cancelled) setLoadingSessions(false);
      });

    return () => {
      cancelled = true;
    };
  }, [onNotify]);

  // Handle Mod+N new session trigger from App
  useEffect(() => {
    if (newSessionSeq === lastNewSeqRef.current) return;
    lastNewSeqRef.current = newSessionSeq;
    preferNewSessionRef.current = true;
    setExplicitNewSession(true);
    setActiveSessionId(null);
    window.setTimeout(() => composer.current?.focus(), 0);
  }, [newSessionSeq]);

  // Accept cross-view seed (e.g. from Feed "AI 追问" or Wiki "AI 追问") into a clean new session
  useEffect(() => {
    const hasSeed = Boolean(seedReference || seedPrompt);
    if (!hasSeed && seedSeq === lastSeedSeqRef.current) return;
    if (seedSeq > 0) lastSeedSeqRef.current = seedSeq;
    if (!hasSeed) return;
    preferNewSessionRef.current = true;
    setExplicitNewSession(true);
    setActiveSessionId(null);
    setDraftsBySession((prev) =>
      applyCrossViewSeedDraft(prev, NEW_SESSION_DRAFT_KEY, seedReference ?? null, seedPrompt ?? "")
    );
    onConsumeSeed();
    window.setTimeout(() => composer.current?.focus(), 30);
  }, [seedSeq, seedReference, seedPrompt, onConsumeSeed]);

  // Subscribe to streaming pi_chat_event
  useEffect(() => {
    const subscription = onPiChatEvent((ev: PiChatEvent) => {
      if (ev.kind === "thinking") return;
      if (ev.kind === "done" || ev.kind === "error") {
        setStreaming(false);
        setStreamingSessionId(null);
      }
      setMessagesBySession((prev) => {
        const list = [...(prev[ev.session_id] ?? [])];
        let idx = list.findIndex((m) => m.id === ev.turn_id);
        if (idx === -1) {
          list.push({
            id: ev.turn_id,
            role: "assistant",
            content: "",
            tools: [],
            citations: [],
          });
          idx = list.length - 1;
        }
        const msg = { ...list[idx], tools: [...list[idx].tools], citations: [...list[idx].citations] };

        if (ev.kind === "delta" && ev.text) {
          msg.streamingText = (msg.streamingText ?? msg.content) + ev.text;
          const parsed = splitThinkContent(msg.streamingText);
          msg.content = parsed.content;
          if (parsed.thinking) msg.thinking = parsed.thinking;
        } else if (ev.kind === "tool_start" && ev.tool_name) {
          msg.tools.push({ name: ev.tool_name, args: ev.tool_args ?? "{}", done: false });
        } else if (ev.kind === "tool_end" && ev.tool_name) {
          const tIdx = [...msg.tools].reverse().findIndex((t) => t.name === ev.tool_name && !t.done);
          if (tIdx >= 0) {
            const realIdx = msg.tools.length - 1 - tIdx;
            msg.tools[realIdx] = { ...msg.tools[realIdx], output: ev.tool_output, done: true };
          }
        } else if (ev.kind === "citation" && ev.citation) {
          if (!msg.citations.some((c) => c.code === ev.citation!.code)) {
            msg.citations.push(ev.citation);
          }
        } else if (ev.kind === "evolution_proposal" && ev.proposal_summary) {
          msg.proposalSummary = ev.proposal_summary;
        } else if (ev.kind === "error" && ev.error) {
          msg.isError = true;
          msg.content += `\n\n> ${tRef.current("chat.error.message", { error: ev.error })}`;
          delete msg.streamingText;
        } else if (ev.kind === "done") {
          if (ev.text?.trim()) {
            const parsed = splitThinkContent(ev.text);
            msg.content = parsed.content;
            if (parsed.thinking) msg.thinking = parsed.thinking;
          }
          delete msg.streamingText;
        }

        list[idx] = msg;
        return { ...prev, [ev.session_id]: list };
      });
    });
    return () => {
      void subscription.then((stop) => stop());
    };
  }, []);

  // @ reference picker query
  useEffect(() => {
    if (!atOpen) return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      Promise.all([
        wikiSearch({ query: atQuery, limit: 6 }),
        corpusSearch({ query: atQuery, limit: 6 }),
      ])
        .then(([wHits, cHits]) => {
          if (cancelled) return;
          setAtWikiHits(wHits);
          setAtCorpusHits(cHits);
        })
        .catch((err) => {
          if (!cancelled) onNotify(tRef.current("chat.error.searchReferences", { error: String(err) }));
        })
        .finally(() => { if (!cancelled) setSearching(false); });
    }, 120);
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [atOpen, atQuery, onNotify]);

  const currentMessages = activeSessionId ? messagesBySession[activeSessionId] ?? [] : [];

  useEffect(() => {
    const panel = messagesRef.current;
    if (!panel?.firstElementChild) return;
    followOutput.current = true;
    const observer = new ResizeObserver(() => {
      if (followOutput.current) panel.scrollTop = panel.scrollHeight;
    });
    observer.observe(panel.firstElementChild);
    return () => observer.disconnect();
  }, [activeSessionId]);

  const handleInputChange = (val: string) => {
    setInput(val);
    setOptionIndex(0);
    const atMatch = val.match(/(?:^|[^a-zA-Z0-9_.+-])@([^\s@]*)$/);
    setSlashOpen(!atMatch && /^\/\S*$/.test(val.trimStart()));
    setAtOpen(!!atMatch);
    if (atMatch && (!atOpen || atQuery !== atMatch[1])) {
      setSearching(true);
      setAtWikiHits([]);
      setAtCorpusHits([]);
      setAtQuery(atMatch[1]);
    }
  };

  const handlePickSkill = (skill: PiSkillSummary) => {
    const question = slashOpen ? "" : input.replace(/^\s*\/skill:\S+\s*/, "");
    setInput(`/skill:${skill.name} ${question}`);
    setSlashOpen(false);
    setAtOpen(false);
    composer.current?.focus();
  };

  const handlePickReference = (ref: PiReferenceContext) => {
    setReferences((prev) =>
      prev.some((r) => r.id === ref.id && r.kind === ref.kind) ? prev : [...prev, ref]
    );
    setInput((prev) => prev.replace(/@([^\s@]*)$/, ""));
    setAtOpen(false);
    composer.current?.focus();
  };

  const handleSend = useCallback(
    async (overrideText?: string) => {
      const text = (overrideText ?? input).trim();
      if (!text || streaming || waitingInitialSession || needsHistory) return;
      followOutput.current = true;
      setStreaming(true);
      setSlashOpen(false);
      setAtOpen(false);
      if (overrideText === undefined) {
        setInput("");
      }

      const sentReferences = [...references];
      try {
        const res = await piSendMessage({
          session_id: activeSessionId,
          mode: "wiki_chat",
          message: text,
          references: sentReferences,
        });

        const sid = res.session_id;
        preferNewSessionRef.current = false;
        setExplicitNewSession(false);
        setStreamingSessionId(sid);
        setActiveSessionId(sid);
        if (sentReferences.length > 0) {
          setSessionRefsBySession((prev) => {
            const existing = prev[sid] ?? [];
            const merged = [...existing];
            for (const r of sentReferences) {
              if (!merged.some((item) => item.id === r.id && item.kind === r.kind)) {
                merged.push(r);
              }
            }
            return { ...prev, [sid]: merged };
          });
        }
        setDraftsBySession((prev) => ({
          ...prev,
          [draftKey]: { input: "", references: [] },
        }));
        setMessagesBySession((prev) => {
          const messages = prev[sid] ?? [];
          const reply: ChatMessage = messages.find((m) => m.id === res.turn_id) ?? {
            id: res.turn_id, role: "assistant", content: "", tools: [], citations: [],
          };
          return {
            ...prev,
            [sid]: [
              ...messages.filter((m) => m.id !== res.turn_id),
              { id: `u-${res.turn_id}`, role: "user", content: text, tools: [], citations: [] },
              reply,
            ],
          };
        });

        void piListSessions()
          .then(setSessions)
          .catch(() => onNotify(t("chat.error.refreshSessions"), true));
      } catch (err) {
        setStreaming(false);
        setStreamingSessionId(null);
        if (overrideText === undefined) {
          setInput((draft) => (draft ? `${text}\n${draft}` : text));
        }
        onNotify(t("chat.error.sendMessage", { error: String(err) }), {
          isError: true,
          actionLabel: onJumpSettings ? t("chat.error.checkModelConfig") : undefined,
          onAction: onJumpSettings ? () => onJumpSettings("models") : undefined,
        });
      }
    },
    [input, streaming, waitingInitialSession, needsHistory, activeSessionId, references, draftKey, setInput, onNotify, onJumpSettings, t]
  );

  const handleAbort = async () => {
    const targetSid = streamingSessionId ?? activeSessionId;
    if (!targetSid) return;
    try {
      await piAbortSession({ session_id: targetSid });
      setStreaming(false);
      setStreamingSessionId(null);
      setMessagesBySession((prev) => ({
        ...prev,
        [targetSid]: (prev[targetSid] ?? []).map((m, idx, arr) =>
          idx === arr.length - 1 && m.role === "assistant" && !m.content
            ? { ...m, aborted: true }
            : m
        ),
      }));
      onNotify(t("chat.notice.aborted"));
    } catch (err) {
      onNotify(t("chat.error.abortFailed", { error: String(err) }), true);
    }
  };

  const handleConfirmEvolution = async (msg: ChatMessage) => {
    const targetSessionId = activeSessionId;
    if (!targetSessionId || evolvingIds.has(msg.id)) return;
    const startedAt = Date.now();
    setEvolvingNow(startedAt);
    setEvolvingIds((prev) => {
      const next = new Set(prev);
      next.add(msg.id);
      return next;
    });
    setEvolvingStartedAt((prev) => ({ ...prev, [msg.id]: startedAt }));
    try {
      const payload = buildConfirmEvolutionPayload(msg, attachedFeedRef);
      const res = await withEvolutionTimeout(
        piConfirmEvolution({
          session_id: targetSessionId,
          turn_id: msg.id,
          summary_note: payload.summary_note,
          source_refs: payload.source_refs,
        }),
        PI_CONFIRM_EVOLUTION_TIMEOUT_MS,
        t
      );
      setMessagesBySession((prev) => ({
        ...prev,
        [targetSessionId]: (prev[targetSessionId] ?? []).map((m) =>
          m.id === msg.id ? { ...m, evolvedCommit: res.commit_oid } : m
        ),
      }));
      onNotify(t("chat.notice.evolved", { commit: res.commit_oid.slice(0, 7) }));
    } catch (err) {
      onNotify(t("chat.error.evolutionFailed", { error: String(err) }), true);
    } finally {
      setEvolvingIds((prev) => {
        const next = new Set(prev);
        next.delete(msg.id);
        return next;
      });
      setEvolvingStartedAt((prev) => {
        const next = { ...prev };
        delete next[msg.id];
        return next;
      });
    }
  };

  const handleCopyMessage = (msg: ChatMessage) => {
    if (!msg.content) return;
    void navigator.clipboard
      ?.writeText(msg.content)
      .then(() => {
        setCopiedId(msg.id);
        window.setTimeout(() => setCopiedId((cur) => (cur === msg.id ? null : cur)), 1500);
      })
      .catch(() => onNotify(t("chat.error.copyFailed"), true));
  };

  const filteredSessions = useMemo(() => {
    const q = sessionFilter.trim().toLowerCase();
    if (!q) return sessions;
    return sessions.filter((s) => s.title.toLowerCase().includes(q));
  }, [sessions, sessionFilter]);

  const activeSession = sessions.find((s) => s.session_id === activeSessionId) ?? null;
  const activeSessionRefs = activeSessionId ? sessionRefsBySession[activeSessionId] ?? [] : [];
  const attachedFeedRef =
    references.find((r) => r.kind === "feed") ??
    activeSessionRefs.find((r) => r.kind === "feed") ??
    null;
  const newSessionFeedRef =
    activeSessionId === null ? references.find((r) => r.kind === "feed") ?? null : null;
  const articleStarterPrompts = useMemo(
    () => (newSessionFeedRef ? buildArticleStarterPrompts(newSessionFeedRef.title, t) : []),
    [newSessionFeedRef, t]
  );
  const headerTitle =
    activeSession?.title ??
    (newSessionFeedRef
      ? t("chat.header.newSessionWithArticle", { title: newSessionFeedRef.title })
      : t("chat.header.newSession"));
  const wikiPageLabel = t("chat.citation.wikiPage");
  const uniqueCitations = useMemo(() => {
    const map = new Map<string, { code: string; kind: string; target_id: string; title: string }>();
    for (const m of currentMessages) {
      for (const c of m.citations) {
        const resolved = c.kind === "wiki" ? wikiTitleMap.get(c.target_id.replace(/\.md$/i, "")) : undefined;
        map.set(c.code, {
          ...c,
          target_id: resolved ? resolved.id : c.target_id,
          title: resolved ? resolved.title : c.title,
        });
      }
      if (m.role === "assistant" && m.content) {
        const re = /W:([a-zA-Z0-9_-]+(?:\/[a-zA-Z0-9_.-]+)+)/g;
        let match: RegExpExecArray | null;
        while ((match = re.exec(m.content)) !== null) {
          const slug = match[1].replace(/\.md$/i, "");
          if (!map.has(slug)) {
            const resolved = lookupWikiEntry(slug);
            map.set(slug, {
              code: resolved ? wikiPageLabel : t("chat.citation.archivedRef"),
              kind: "wiki",
              target_id: resolved?.id ?? slug,
              title: resolveWikiLabel(slug),
            });
          }
        }
      }
    }
    return Array.from(map.values());
  }, [currentMessages, wikiTitleMap, lookupWikiEntry, resolveWikiLabel, wikiPageLabel, t]);

  const options = useMemo(() => {
    if (slashOpen) {
      const q = input.trim().replace(/^\/(skill:)?/, "").toLowerCase();
      return skills
        .filter((s) => {
          const disp = getSkillDisplay(s, t);
          return (
            !q ||
            s.name.toLowerCase().includes(q) ||
            disp.title.toLowerCase().includes(q) ||
            disp.summary.toLowerCase().includes(q)
          );
        })
        .map((skill) => {
          const disp = getSkillDisplay(skill, t);
          return { title: `${disp.title} (/${skill.name})`, hint: disp.summary, skill };
        });
    }
    if (!atOpen) return [];
    return [
      ...atWikiHits.map((hit) => ({ ...hit, kind: "wiki" as const, hint: t("chat.citation.knowledgeBase") })),
      ...atCorpusHits.map((hit) => ({ ...hit, kind: "corpus" as const, hint: hit.format.toUpperCase() })),
    ];
  }, [slashOpen, input, skills, atOpen, atWikiHits, atCorpusHits, t]);
  const pickerOpen = slashOpen || atOpen;
  const selectOption = (index: number) => {
    const opt = options[index];
    if (!opt) return;
    if ("skill" in opt) handlePickSkill(opt.skill);
    else handlePickReference({ id: opt.id, title: opt.title, kind: opt.kind });
  };
  useEffect(() => {
    if (pickerOpen) document.getElementById(`chat-option-${optionIndex}`)?.scrollIntoView({ block: "nearest" });
  }, [pickerOpen, optionIndex]);

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left session list (collapsible) */}
      {leftPanelOpen && (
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
            onClick={() => {
              preferNewSessionRef.current = true;
              setExplicitNewSession(true);
              setActiveSessionId(null);
              composer.current?.focus();
            }}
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
                onChange={(e) => setSessionFilter(e.target.value)}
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
                onClick={() => {
                  preferNewSessionRef.current = false;
                  setExplicitNewSession(false);
                  setActiveSessionId(s.session_id);
                }}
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
      )}

      {/* Center streaming AI conversation */}
      <div
        className="flex min-w-0 flex-1 flex-col overflow-hidden"
        style={{ backgroundColor: "var(--bg-surface)" }}
      >
        <div
          className="chrome flex shrink-0 items-center justify-between gap-2 border-b px-4 py-1.5 text-[12px]"
          style={{ borderColor: "var(--border)" }}
        >
          <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-hidden">
            <button
              type="button"
              onClick={() => setLeftPanelOpen((v) => !v)}
              className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
              title={leftPanelOpen ? t("chat.panel.collapseLeft") : t("chat.panel.expandLeft")}
              aria-label={leftPanelOpen ? t("chat.panel.collapseLeft") : t("chat.panel.expandLeft")}
            >
              {leftPanelOpen ? <PanelLeftClose size={14} /> : <PanelLeftOpen size={14} />}
            </button>
            <span
              className="min-w-0 flex-1 truncate font-medium"
              style={{ color: "var(--ink-secondary)" }}
              title={headerTitle}
            >
              {headerTitle}
            </span>
          </div>
          <button
            type="button"
            onClick={() => setRightPanelOpen((v) => !v)}
            className="btn-base btn-ghost btn-sm px-1.5"
            title={rightPanelOpen ? t("chat.panel.collapseRight") : t("chat.panel.expandRight")}
            aria-label={rightPanelOpen ? t("chat.panel.collapseRight") : t("chat.panel.expandRight")}
          >
            {rightPanelOpen ? <PanelRightClose size={14} /> : <PanelRightOpen size={14} />}
          </button>
        </div>
        <div
          ref={messagesRef}
          className="scroll-region flex-1 px-6 py-4"
          onScroll={(e) => {
            const panel = e.currentTarget;
            followOutput.current = panel.scrollHeight - panel.scrollTop - panel.clientHeight < 48;
          }}
        >
          <div className="mx-auto max-w-[740px] space-y-4">
            {needsHistory && historyError ? (
              <div className="space-y-3 py-10 text-center">
                <p role="alert">{t("chat.error.loadHistory", { error: historyError })}</p>
                <button type="button" className="btn-base btn-secondary" onClick={() => setRetryHistory((n) => n + 1)}>
                  {t("common.retry")}
                </button>
              </div>
            ) : waitingInitialSession || needsHistory ? (
              <p role="status" className="py-10 text-center">{t("chat.sessions.loading")}</p>
            ) : currentMessages.length === 0 && newSessionFeedRef ? (
              <div className="mx-auto max-w-[580px] py-[6vh] text-center">
                <div
                  className="mx-auto mb-3 inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[11.5px] font-medium"
                  style={{
                    borderColor: "var(--border-strong)",
                    backgroundColor: "var(--bg-canvas)",
                    color: "var(--accent)",
                  }}
                >
                  <BookOpen size={12} />
                  <span>{t("chat.article.contextBadge")}</span>
                </div>
                <h2 className="mb-1.5 text-[17px] font-semibold leading-snug" style={{ color: "var(--ink)" }}>
                  {t("chat.article.titleQuoted", { title: newSessionFeedRef.title })}
                </h2>
                <p className="mb-5 text-[12.5px] text-[var(--ink-secondary)]">
                  {t("chat.article.contextHint")}
                </p>
                <div className="mb-5 grid grid-cols-1 gap-2 text-left sm:grid-cols-2">
                  {articleStarterPrompts.map((item) => (
                    <button
                      key={item.title}
                      type="button"
                      disabled={streaming}
                      onClick={() => void handleSend(item.prompt)}
                      className="rounded-[6px] border p-2.5 text-left transition-colors hover:bg-[var(--bg-hover)] disabled:opacity-50"
                      style={{
                        borderColor: "var(--border)",
                        backgroundColor: "var(--bg-canvas)",
                      }}
                    >
                      <div className="text-[12.5px] font-semibold" style={{ color: "var(--ink)" }}>
                        {item.title}
                      </div>
                      <div
                        className="mt-0.5 line-clamp-2 text-[11.5px]"
                        style={{ color: "var(--ink-muted)" }}
                      >
                        {item.summary}
                      </div>
                    </button>
                  ))}
                </div>
              </div>
            ) : currentMessages.length === 0 && (
              <div className="mx-auto max-w-[540px] py-[8vh] text-center">
                <Sparkles size={24} className="mx-auto mb-3 text-[var(--accent)]" />
                <h2 className="mb-1.5 text-[17px] font-semibold">{t("chat.empty.title")}</h2>
                <p className="mb-5 text-[12.5px] text-[var(--ink-secondary)]">
                  {t("chat.empty.subtitle")}
                </p>
                <div className="mb-5 grid grid-cols-1 gap-2 text-left sm:grid-cols-2">
                  {STARTER_PROMPT_SPECS.map((item) => {
                    const promptBody = t(item.promptKey);
                    return (
                    <button
                      key={item.id}
                      type="button"
                      onClick={() => {
                        setInput(`${item.commandPrefix ?? ""}${promptBody}`);
                        composer.current?.focus();
                      }}
                      className="rounded-[6px] border p-2.5 text-left transition-colors hover:bg-[var(--bg-hover)]"
                      style={{
                        borderColor: "var(--border)",
                        backgroundColor: "var(--bg-canvas)",
                      }}
                    >
                      <div className="text-[12.5px] font-semibold" style={{ color: "var(--ink)" }}>
                        {t(item.titleKey)}
                      </div>
                      <div
                        className="mt-0.5 line-clamp-2 text-[11.5px]"
                        style={{ color: "var(--ink-muted)" }}
                      >
                        {promptBody}
                      </div>
                    </button>
                    );
                  })}
                </div>
                <div className="flex flex-wrap justify-center gap-2">
                  <button type="button" className="btn-base btn-secondary btn-sm" onClick={() => {
                    handleInputChange(`${input}${input && !input.endsWith(" ") ? " " : ""}@`);
                    composer.current?.focus();
                  }}>
                    <AtSign size={12} />{t("chat.empty.refButton")}
                  </button>
                  {skills.length > 0 && (
                    <button type="button" className="btn-base btn-secondary btn-sm" onClick={() => {
                      handleInputChange("/");
                      composer.current?.focus();
                    }}>
                      <Terminal size={12} />{t("chat.empty.skillButton")}
                    </button>
                  )}
                </div>
              </div>
            )}

            {currentMessages.map((msg, msgIdx) => {
              const prevUserMsg =
                msg.role === "assistant" && msgIdx > 0 && currentMessages[msgIdx - 1]?.role === "user"
                  ? currentMessages[msgIdx - 1]
                  : null;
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
                key={msg.id}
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
                        onClick={() => {
                          setInput(msg.content);
                          composer.current?.focus();
                        }}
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
                        onClick={() => void handleSend(prevUserMsg.content)}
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
                        onClick={() => handleCopyMessage(msg)}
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
                            onClick={() =>
                              setExpandedTools((prev) => ({ ...prev, [key]: !prev[key] }))
                            }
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
                            onClick={() => void handleSend(prevUserMsg.content)}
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
                      onSelectWikiId={handleJumpResolvedWiki}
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
                          onClick={() => void handleConfirmEvolution(msg)}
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
                            msg.proposalSummary || activeSession?.title || t("chat.message.defaultStudioTopic"),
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
            })}
          </div>
        </div>

        {/* Composer with / Skill and @ Reference popovers */}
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
                  {slashOpen ? t("chat.picker.noMatchingSkills") : searching ? t("chat.picker.searching") :
                    atQuery ? t("chat.picker.noMatchingRefs") : t("chat.picker.refHint")}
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
                  onClick={() => selectOption(i)}
                  className="list-row flex w-full items-center justify-between gap-3 rounded-[4px] px-2.5 py-1.5 text-left text-[12px]"
                >
                  <span className={slashOpen ? "max-w-[65%] shrink-0 truncate font-mono font-semibold text-[var(--accent)]" : "truncate"}>
                    {opt.title}
                  </span>
                  <span className="truncate text-[var(--ink-secondary)]" title={opt.hint}>{opt.hint}</span>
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
                    onClick={() =>
                      setReferences((prev) => prev.filter((r) => !(r.id === ref.id && r.kind === ref.kind)))
                    }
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
              ref={composer}
              aria-label={t("chat.composer.ariaLabel")}
              aria-autocomplete="list"
              aria-controls={pickerOpen ? "chat-options" : undefined}
              aria-activedescendant={options[optionIndex] ? `chat-option-${optionIndex}` : undefined}
              value={input}
              onBlur={() => { setSlashOpen(false); setAtOpen(false); }}
              onChange={(e) => {
                handleInputChange(e.target.value);
                e.currentTarget.style.height = "auto";
                e.currentTarget.style.height = `${Math.min(180, Math.max(44, e.currentTarget.scrollHeight))}px`;
              }}
              onKeyDown={(e) => {
                if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                if (e.key === "Escape" && !pickerOpen && streaming) {
                  e.preventDefault();
                  void handleAbort();
                  return;
                }
                if (e.shiftKey || e.metaKey || e.ctrlKey || e.altKey) return;
                if (pickerOpen) {
                  if (e.key === "Escape") {
                    e.preventDefault();
                    setSlashOpen(false);
                    setAtOpen(false);
                  } else if (e.key === "Enter" || (e.key === "Tab" && options.length)) {
                    e.preventDefault();
                    selectOption(optionIndex);
                  } else if (options.length && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
                    e.preventDefault();
                    const step = e.key === "ArrowDown" ? 1 : -1;
                    setOptionIndex((i) => (i + step + options.length) % options.length);
                  }
                  return;
                }
                if (e.key === "ArrowUp" && !input.trim()) {
                  const lastUser = [...currentMessages].reverse().find((m) => m.role === "user");
                  if (lastUser?.content) {
                    e.preventDefault();
                    setInput(lastUser.content);
                  }
                  return;
                }
                if (e.key === "Enter" && !e.repeat) {
                  e.preventDefault();
                  void handleSend();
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
                    handleInputChange(`${input}${input && !input.endsWith(" ") ? " " : ""}@`);
                    composer.current?.focus();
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
                      handleInputChange("/");
                      composer.current?.focus();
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
                <button type="button" onClick={() => void handleAbort()} className="btn-base btn-secondary btn-sm" title={t("chat.composer.stopTooltip")}>
                  <Square size={11} />
                  <span>{t("chat.composer.stop")}</span>
                </button>
              ) : (
                <button
                  type="button"
                  disabled={!input.trim() || waitingInitialSession || needsHistory}
                  onClick={() => void handleSend()}
                  className="btn-base btn-primary btn-sm"
                >
                  <Send size={12} />
                  <span>{t("chat.composer.send")}</span>
                </button>
              )}
            </div>
          </div>
        </div>
      </div>

      {/* Right context summary panel (collapsible on all widths) */}
      {rightPanelOpen && (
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
            <span>{currentMessages.length}</span>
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
                onClick={() => handlePickSkill(sk)}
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
                  if (c.kind === "wiki") handleJumpResolvedWiki(c.target_id);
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
      )}
    </div>
  );
}
