import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import {
  AtSign,
  BookOpen,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  Sparkles,
  Terminal,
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
  PiSkillSummary,
  WikiSearchHit,
} from "../lib/types";
import { useI18n, type TranslationKey } from "../i18n";
import {
  NEW_SESSION_DRAFT_KEY,
  PI_CONFIRM_EVOLUTION_TIMEOUT_MS,
  buildArticleStarterPrompts,
  buildConfirmEvolutionPayload,
  createInitialChatSessionState,
  getSkillDisplay,
  reduceChatSession,
  withEvolutionTimeout,
} from "./chatSessionState";
import { ChatComposer } from "./chat/ChatComposer";
import { ChatMessageItem, type ChatMessage } from "./chat/ChatMessageItem";
import { ChatContextSidebar, ChatSessionSidebar } from "./chat/ChatSidebar";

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

const EMPTY_REFERENCES: PiReferenceContext[] = [];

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
  const [state, dispatch] = useReducer(
    reduceChatSession,
    hasInitialSeed,
    createInitialChatSessionState
  );
  const {
    sessions,
    loadingSessions,
    activeSessionId,
    explicitNewSession,
    messagesBySession,
    sessionRefsBySession,
    draftsBySession,
    sending,
    streamingSessionId,
    evolvingByTurnId,
  } = state;
  const [sessionFilter, setSessionFilter] = useState("");
  const lastSeedSeqRef = useRef(0);
  const [historyError, setHistoryError] = useState("");
  const [retryHistory, setRetryHistory] = useState(0);
  const needsHistory = !!activeSessionId && !messagesBySession[activeSessionId];
  const waitingInitialSession = loadingSessions && activeSessionId === null && !explicitNewSession;

  const [skills, setSkills] = useState<PiSkillSummary[]>([]);
  const draftKey = activeSessionId ?? NEW_SESSION_DRAFT_KEY;
  const input = draftsBySession[draftKey]?.input ?? "";
  const references = draftsBySession[draftKey]?.references ?? EMPTY_REFERENCES;
  const setInput = useCallback((val: string) => {
    dispatch({ type: "set_draft_input", input: val });
  }, []);

  const streaming = sending || streamingSessionId !== null;
  const { evolvingIds, evolvingStartedAt } = useMemo(() => {
    const ids = new Set<string>();
    const started: Record<string, number> = {};
    for (const [turnId, entry] of Object.entries(evolvingByTurnId)) {
      ids.add(turnId);
      started[turnId] = entry.startedAtMs;
    }
    return { evolvingIds: ids, evolvingStartedAt: started };
  }, [evolvingByTurnId]);
  const [evolvingNow, setEvolvingNow] = useState<number>(() => Date.now());
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({});
  const [rightPanelOpen, setRightPanelOpen] = useState(() =>
    typeof window !== "undefined" ? window.matchMedia("(min-width: 1180px)").matches : true
  );
  const lastNewSeqRef = useRef(newSessionSeq);

  useEffect(() => {
    if (evolvingIds.size === 0) return;
    const tick = () => {
      const now = Date.now();
      setEvolvingNow(now);
      dispatch({ type: "evolution_timeout_tick", nowMs: now });
    };
    tick();
    const id = window.setInterval(tick, 1000);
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
        dispatch({
          type: "history_loaded",
          sessionId: activeSessionId,
          messages: session?.messages ?? [],
        });
      })
      .catch((err) => { if (!cancelled) setHistoryError(String(err)); });
    return () => { cancelled = true; };
  }, [activeSessionId, needsHistory, retryHistory]);

  // Load skills and historical sessions independently so the chat shell renders immediately.
  useEffect(() => {
    let cancelled = false;

    piListSkills()
      .then((skillList) => {
        if (!cancelled) setSkills(skillList);
      })
      .catch((err) => {
        if (!cancelled) onNotify(tRef.current("chat.error.loadSkills", { error: String(err) }));
      });

    piListSessions()
      .then((sessList) => {
        if (!cancelled) dispatch({ type: "sessions_loaded", sessions: sessList });
      })
      .catch((err) => {
        if (!cancelled) {
          dispatch({ type: "sessions_loaded", sessions: [] });
          onNotify(tRef.current("chat.error.loadSessions", { error: String(err) }));
        }
      });

    return () => {
      cancelled = true;
    };
  }, [onNotify]);

  // Handle Mod+N new session trigger from App
  useEffect(() => {
    if (newSessionSeq === lastNewSeqRef.current) return;
    lastNewSeqRef.current = newSessionSeq;
    dispatch({ type: "start_new_session" });
    window.setTimeout(() => composer.current?.focus(), 0);
  }, [newSessionSeq]);

  // Accept cross-view seed (e.g. from Feed "AI 追问" or Wiki "AI 追问") into a clean new session
  useEffect(() => {
    const hasSeed = Boolean(seedReference || seedPrompt);
    if (!hasSeed && seedSeq === lastSeedSeqRef.current) return;
    if (seedSeq > 0) lastSeedSeqRef.current = seedSeq;
    if (!hasSeed) return;
    dispatch({
      type: "apply_cross_view_seed",
      reference: seedReference ?? null,
      prompt: seedPrompt ?? "",
    });
    onConsumeSeed();
    window.setTimeout(() => composer.current?.focus(), 30);
  }, [seedSeq, seedReference, seedPrompt, onConsumeSeed]);

  // Subscribe to streaming pi_chat_event
  useEffect(() => {
    const subscription = onPiChatEvent((ev: PiChatEvent) => {
      dispatch({
        type: "pi_event",
        event: ev,
        formatError: (error) => tRef.current("chat.error.message", { error }),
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
    dispatch({ type: "add_draft_reference", reference: ref });
    setInput(input.replace(/@([^\s@]*)$/, ""));
    setAtOpen(false);
    composer.current?.focus();
  };

  const handleSend = useCallback(
    async (overrideText?: string) => {
      const text = (overrideText ?? input).trim();
      if (!text || streaming || waitingInitialSession || needsHistory) return;
      const sendDraftKey = draftKey;
      const sendSessionId = activeSessionId;
      const sentReferences = [...references];
      followOutput.current = true;
      dispatch({ type: "send_preparing" });
      setSlashOpen(false);
      setAtOpen(false);
      if (overrideText === undefined) {
        setInput("");
      }

      try {
        const res = await piSendMessage({
          session_id: sendSessionId,
          mode: "wiki_chat",
          message: text,
          references: sentReferences,
        });

        dispatch({
          type: "send_started",
          sessionId: res.session_id,
          turnId: res.turn_id,
          userText: text,
          references: sentReferences,
        });

        void piListSessions()
          .then((sessList) => dispatch({ type: "sessions_loaded", sessions: sessList }))
          .catch(() => onNotify(t("chat.error.refreshSessions"), true));
      } catch (err) {
        dispatch({
          type: "send_failed",
          draftKey: sendDraftKey,
          restoredText: overrideText === undefined ? text : undefined,
        });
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
      dispatch({ type: "abort_succeeded", sessionId: targetSid });
      onNotify(t("chat.notice.aborted"));
    } catch (err) {
      onNotify(t("chat.error.abortFailed", { error: String(err) }), true);
    }
  };

  const handleConfirmEvolution = async (msg: ChatMessage) => {
    const targetSessionId = activeSessionId;
    if (!targetSessionId || evolvingByTurnId[msg.id]) return;
    const startedAt = Date.now();
    setEvolvingNow(startedAt);
    dispatch({
      type: "evolution_started",
      sessionId: targetSessionId,
      turnId: msg.id,
      startedAtMs: startedAt,
    });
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
      dispatch({
        type: "evolution_succeeded",
        sessionId: targetSessionId,
        turnId: msg.id,
        commitOid: res.commit_oid,
      });
      if (!res.skipped) {
        onNotify(t("chat.notice.evolved", { commit: res.commit_oid.slice(0, 7) }));
      }
    } catch (err) {
      dispatch({ type: "evolution_failed", turnId: msg.id });
      onNotify(t("chat.error.evolutionFailed", { error: String(err) }), true);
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
        <ChatSessionSidebar
          sessions={sessions}
          filteredSessions={filteredSessions}
          sessionFilter={sessionFilter}
          onSessionFilterChange={setSessionFilter}
          loadingSessions={loadingSessions}
          activeSessionId={activeSessionId}
          streaming={streaming}
          streamingSessionId={streamingSessionId}
          onNewSession={() => {
            dispatch({ type: "start_new_session" });
            composer.current?.focus();
          }}
          onSelectSession={(sessionId) => {
            dispatch({ type: "select_session", sessionId });
          }}
          t={t}
        />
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

            {currentMessages.map((msg, msgIdx) => (
              <ChatMessageItem
                key={msg.id}
                msg={msg}
                prevUserMsg={
                  msg.role === "assistant" && msgIdx > 0 && currentMessages[msgIdx - 1]?.role === "user"
                    ? currentMessages[msgIdx - 1]
                    : null
                }
                streaming={streaming}
                copiedId={copiedId}
                expandedTools={expandedTools}
                evolvingIds={evolvingIds}
                evolvingNow={evolvingNow}
                evolvingStartedAt={evolvingStartedAt}
                activeSessionTitle={activeSession?.title}
                onEditResend={(content) => {
                  setInput(content);
                  composer.current?.focus();
                }}
                onRegenerate={(prompt) => void handleSend(prompt)}
                onCopyMessage={handleCopyMessage}
                onToggleTool={(key) =>
                  setExpandedTools((prev) => ({ ...prev, [key]: !prev[key] }))
                }
                onJumpResolvedWiki={handleJumpResolvedWiki}
                resolveWikiLabel={resolveWikiLabel}
                onJumpToWiki={onJumpToWiki}
                onConfirmEvolution={(targetMsg) => void handleConfirmEvolution(targetMsg)}
                onTransferToStudio={onTransferToStudio}
                onJumpSettings={onJumpSettings}
                onNotify={onNotify}
                t={t}
              />
            ))}
          </div>
        </div>

        {/* Composer with / Skill and @ Reference popovers */}
        <ChatComposer
          composerRef={composer}
          input={input}
          references={references}
          skills={skills}
          streaming={streaming}
          waitingInitialSession={waitingInitialSession}
          needsHistory={needsHistory}
          newSessionFeedRef={newSessionFeedRef}
          currentMessages={currentMessages}
          pickerOpen={pickerOpen}
          slashOpen={slashOpen}
          atQuery={atQuery}
          searching={searching}
          options={options}
          optionIndex={optionIndex}
          onOptionIndexChange={setOptionIndex}
          onSelectOption={selectOption}
          onInputChange={handleInputChange}
          onSetInput={setInput}
          onClosePickers={() => {
            setSlashOpen(false);
            setAtOpen(false);
          }}
          onRemoveReference={(ref) =>
            dispatch({ type: "remove_draft_reference", kind: ref.kind, id: ref.id })
          }
          onSend={() => void handleSend()}
          onAbort={() => void handleAbort()}
          t={t}
        />
      </div>

      {/* Right context summary panel (collapsible on all widths) */}
      {rightPanelOpen && (
        <ChatContextSidebar
          activeSession={activeSession}
          currentMessagesCount={currentMessages.length}
          attachedFeedRef={attachedFeedRef}
          skills={skills}
          onPickSkill={handlePickSkill}
          uniqueCitations={uniqueCitations}
          wikiPageLabel={wikiPageLabel}
          onJumpResolvedWiki={handleJumpResolvedWiki}
          onNotify={onNotify}
          t={t}
        />
      )}
    </div>
  );
}
