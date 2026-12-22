import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AtSign,
  BookMarked,
  ChevronDown,
  ChevronRight,
  PenTool,
  Plus,
  Send,
  Sparkles,
  Square,
  Terminal,
  X,
} from "lucide-react";
import {
  corpusSearch,
  onPiChatEvent,
  piAbortSession,
  piConfirmEvolution,
  piListSessions,
  piListSkills,
  piSendMessage,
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
  streamingText?: string;
  tools: ChatToolCall[];
  citations: ChatCitation[];
  proposalSummary?: string;
  evolvedCommit?: string;
}

interface ChatViewProps {
  onDirtyChange: (dirty: boolean) => void;
  seedReference?: PiReferenceContext | null;
  seedPrompt?: string | null;
  onConsumeSeed: () => void;
  onJumpToWiki: (wikiId: string) => void;
  onTransferToStudio: (topic: string, wikiIds: string[]) => void;
  onNotify: (msg: string) => void;
}

export function ChatView({
  onDirtyChange,
  seedReference,
  seedPrompt,
  onConsumeSeed,
  onJumpToWiki,
  onTransferToStudio,
  onNotify,
}: ChatViewProps) {
  const [sessions, setSessions] = useState<PiSessionSummary[]>([]);
  const [loadingSessions, setLoadingSessions] = useState(true);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [messagesBySession, setMessagesBySession] = useState<Record<string, ChatMessage[]>>({});
  const [historyError, setHistoryError] = useState("");
  const [retryHistory, setRetryHistory] = useState(0);
  const needsHistory = !!activeSessionId && !messagesBySession[activeSessionId];

  const [skills, setSkills] = useState<PiSkillSummary[]>([]);
  const [input, setInput] = useState("");
  const [references, setReferences] = useState<PiReferenceContext[]>([]);
  const [streaming, setStreaming] = useState(false);
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({});

  // Autocomplete popovers
  const [slashOpen, setSlashOpen] = useState(false);
  const [atOpen, setAtOpen] = useState(false);
  const [atQuery, setAtQuery] = useState("");
  const [searching, setSearching] = useState(false);
  const [optionIndex, setOptionIndex] = useState(0);
  const [atWikiHits, setAtWikiHits] = useState<WikiSearchHit[]>([]);
  const [atCorpusHits, setAtCorpusHits] = useState<CorpusHit[]>([]);

  const dirty = streaming || !!input || references.length > 0;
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
        const history: ChatMessage[] = (session?.messages ?? []).map((m) => ({
          id: m.id,
          role: m.role === "user" ? "user" : "assistant",
          content: m.role === "user" ? m.content : splitThinkContent(m.content).content,
          tools: [],
          citations: [],
        }));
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
        if (!cancelled) onNotify(`加载 Pi Skills 失败：${String(err)}`);
      });

    piListSessions()
      .then((sessList) => {
        if (cancelled) return;
        setSessions(sessList);
        if (sessList[0]) setActiveSessionId((id) => id ?? sessList[0].session_id);
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载历史对话失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingSessions(false);
      });

    return () => {
      cancelled = true;
    };
  }, [onNotify]);

  // Accept cross-view seed (e.g. from Feed "用 Pi 追问" or Wiki "就本页向 Pi 发问")
  useEffect(() => {
    if (!seedReference && !seedPrompt) return;
    if (seedReference) {
      setReferences((prev) =>
        prev.some((r) => r.id === seedReference.id && r.kind === seedReference.kind)
          ? prev
          : [...prev, seedReference]
      );
    }
    if (seedPrompt) {
      setInput((current) => current || seedPrompt);
    }
    onConsumeSeed();
  }, [seedReference, seedPrompt, onConsumeSeed]);

  // Subscribe to streaming pi_chat_event
  useEffect(() => {
    const subscription = onPiChatEvent((ev: PiChatEvent) => {
      if (ev.kind === "thinking") return;
      if (ev.kind === "done" || ev.kind === "error") setStreaming(false);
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
          msg.content = splitThinkContent(msg.streamingText).content;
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
          msg.content += `\n\n> 错误：${ev.error}`;
          delete msg.streamingText;
        } else if (ev.kind === "done") {
          if (ev.text?.trim()) msg.content = splitThinkContent(ev.text).content;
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
        .catch((err) => { if (!cancelled) onNotify(`检索引用失败：${String(err)}`); })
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

  const handleSend = useCallback(async () => {
    const text = input.trim();
    if (!text || streaming || loadingSessions || needsHistory) return;
    followOutput.current = true;
    setStreaming(true);
    setSlashOpen(false);
    setAtOpen(false);
    setInput("");

    try {
      const res = await piSendMessage({
        session_id: activeSessionId,
        mode: "wiki_chat",
        message: text,
        references,
      });

      const sid = res.session_id;
      setActiveSessionId(sid);
      setReferences((prev) => prev.filter((r) => !references.includes(r)));
      setMessagesBySession((prev) => {
        const messages = prev[sid] ?? [];
        // 极快的回复可能先于命令返回到达，沿用已经开始显示的消息。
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

      void piListSessions().then(setSessions).catch(() => onNotify("刷新会话列表失败"));
    } catch (err) {
      setStreaming(false);
      setInput((draft) => draft ? `${text}\n${draft}` : text);
      onNotify(`发送消息失败：${String(err)}`);
    }
  }, [input, streaming, loadingSessions, needsHistory, activeSessionId, references, onNotify]);

  const handleAbort = async () => {
    if (!activeSessionId) return;
    try {
      await piAbortSession({ session_id: activeSessionId });
      setStreaming(false);
      onNotify("已中断当前 Pi Agent 生成");
    } catch (err) {
      onNotify(`中断失败：${String(err)}`);
    }
  };

  const handleConfirmEvolution = async (msg: ChatMessage) => {
    if (!activeSessionId) return;
    try {
      const res = await piConfirmEvolution({
        session_id: activeSessionId,
        turn_id: msg.id,
        summary_note: msg.proposalSummary || msg.content.slice(0, 200),
        source_refs: msg.citations.map((c) => c.target_id),
      });
      setMessagesBySession((prev) => ({
        ...prev,
        [activeSessionId]: (prev[activeSessionId] ?? []).map((m) =>
          m.id === msg.id ? { ...m, evolvedCommit: res.commit_oid } : m
        ),
      }));
      onNotify(`已沉淀至知识库（commit ${res.commit_oid}）`);
    } catch (err) {
      onNotify(`沉淀知识库失败：${String(err)}`);
    }
  };

  const activeSession = sessions.find((s) => s.session_id === activeSessionId) ?? null;
  const uniqueCitations = useMemo(() => {
    const citations = currentMessages.flatMap((m) => m.citations);
    return Array.from(new Map(citations.map((c) => [c.code, c])).values());
  }, [currentMessages]);

  const options = useMemo(() => {
    if (slashOpen) {
      const q = input.trim().replace(/^\/(skill:)?/, "").toLowerCase();
      return skills.filter((s) => !q || s.name.toLowerCase().includes(q) || s.description.toLowerCase().includes(q))
        .map((skill) => ({ title: `/skill:${skill.name}`, hint: skill.description, skill }));
    }
    if (!atOpen) return [];
    return [
      ...atWikiHits.map((hit) => ({ ...hit, kind: "wiki" as const, hint: "知识库" })),
      ...atCorpusHits.map((hit) => ({ ...hit, kind: "corpus" as const, hint: hit.format.toUpperCase() })),
    ];
  }, [slashOpen, input, skills, atOpen, atWikiHits, atCorpusHits]);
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
      {/* Left session list */}
      <div
        className="flex w-[clamp(184px,16vw,220px)] shrink-0 flex-col border-r"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div className="border-b p-2.5" style={{ borderColor: "var(--border)" }}>
          <button
            type="button"
            disabled={streaming || loadingSessions}
            onClick={() => {
              setActiveSessionId(null);
              composer.current?.focus();
            }}
            className="btn-base btn-secondary w-full justify-start"
          >
            <Plus size={13} />
            <span>新建知识对话</span>
          </button>
        </div>
        <div className="scroll-region flex-1 space-y-0.5 p-2">
          {loadingSessions && sessions.length === 0 ? (
            <div className="px-2 py-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              正在加载历史对话…
            </div>
          ) : (
            sessions.map((s) => (
              <button
                key={s.session_id}
                type="button"
                aria-selected={s.session_id === activeSessionId}
                disabled={streaming}
                onClick={() => setActiveSessionId(s.session_id)}
                className="list-row flex w-full flex-col rounded-[5px] px-2.5 py-2 text-left"
              >
                <span className="truncate text-[12.5px] font-medium" style={{ color: "var(--ink)" }}>
                  {s.title}
                </span>
                <span className="mt-0.5 flex items-center justify-between text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                  <span>{s.active_skill ? `/${s.active_skill}` : "WikiChat"}</span>
                  <span>{s.message_count} 条</span>
                </span>
              </button>
            ))
          )}
        </div>
      </div>

      {/* Center streaming Pi conversation */}
      <div
        className="flex min-w-0 flex-1 flex-col overflow-hidden"
        style={{ backgroundColor: "var(--bg-surface)" }}
      >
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
                <p role="alert">无法读取这段对话，{historyError}</p>
                <button type="button" className="btn-base btn-secondary" onClick={() => setRetryHistory((n) => n + 1)}>
                  重试
                </button>
              </div>
            ) : loadingSessions || needsHistory ? (
              <p role="status" className="py-10 text-center">正在加载历史对话…</p>
            ) : currentMessages.length === 0 && (
              <div className="mx-auto max-w-[420px] py-[12vh] text-center">
                <Sparkles size={25} className="mx-auto mb-4 text-[var(--accent)]" />
                <h2 className="mb-2 text-[18px] font-semibold">想深入了解什么？</h2>
                <p className="mb-5 text-[13px] text-[var(--ink-secondary)]">
                  输入问题，或从知识库和个人文档中选择一份参考资料。
                </p>
                <div className="flex flex-wrap justify-center gap-2">
                  <button type="button" className="btn-base btn-secondary" onClick={() => {
                    handleInputChange(`${input}${input && !input.endsWith(" ") ? " " : ""}@`);
                    composer.current?.focus();
                  }}>
                    <AtSign size={13} />引用资料
                  </button>
                  {!input && skills.length > 0 && (
                    <button type="button" className="btn-base btn-secondary" onClick={() => {
                      handleInputChange("/");
                      composer.current?.focus();
                    }}>
                      <Terminal size={13} />选择技能
                    </button>
                  )}
                </div>
              </div>
            )}

            {currentMessages.map((msg) => (
              <div
                key={msg.id}
                className={`rounded-[6px] border px-4 py-3 ${msg.role === "user" ? "" : ""}`}
                style={{
                  borderColor: "var(--border)",
                  backgroundColor:
                    msg.role === "user" ? "var(--bg-canvas)" : "var(--bg-surface)",
                }}
              >
                <div className="mb-1.5 flex items-center justify-between text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                  <span className="font-semibold" style={{ color: msg.role === "user" ? "var(--ink)" : "var(--accent)" }}>
                    {msg.role === "user" ? "你" : "Pi Agent"}
                  </span>
                </div>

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
                            <span className="flex items-center gap-1.5 font-mono text-[11.5px]">
                              {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                              <Terminal size={11} style={{ color: "var(--layer-fact)" }} />
                              <span>{tool.name}</span>
                            </span>
                            <span className="text-[11px]" style={{ color: tool.done ? "var(--success)" : "var(--ink-muted)" }}>
                              {tool.done ? "已完成" : "执行中…"}
                            </span>
                          </button>
                          {open && (
                            <div
                              className="selectable border-t px-2.5 py-1.5 font-mono text-[11px]"
                              style={{ borderColor: "var(--border)", color: "var(--ink-secondary)" }}
                            >
                              <div>参数：{tool.args}</div>
                              {tool.output && <div className="mt-1">输出：{tool.output}</div>}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}

                {msg.content ? (
                  <MarkdownView
                    markdown={msg.content}
                    onSelectWikiId={onJumpToWiki}
                  />
                ) : (
                  <div className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
                    正在推演…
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
                            if (c.kind === "wiki") onJumpToWiki(c.target_id);
                          }}
                          className="btn-base btn-secondary btn-sm font-mono text-[11px]"
                          title={c.title}
                        >
                          [{c.code}]
                        </button>
                      ))}
                    </div>

                    <div className="flex items-center gap-1.5">
                      {msg.evolvedCommit ? (
                        <span className="font-mono text-[11.5px]" style={{ color: "var(--success)" }}>
                          已沉淀 ({msg.evolvedCommit})
                        </span>
                      ) : (
                        <button
                          type="button"
                          onClick={() => void handleConfirmEvolution(msg)}
                          className="btn-base btn-secondary btn-sm"
                        >
                          <BookMarked size={12} />
                          <span>沉淀到知识库</span>
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() =>
                          onTransferToStudio(
                            msg.proposalSummary || activeSession?.title || "基于对话的新选题",
                            msg.citations.filter((c) => c.kind === "wiki").map((c) => c.target_id)
                          )
                        }
                        className="btn-base btn-ghost btn-sm"
                      >
                        <PenTool size={12} />
                        <span>转入创作台</span>
                      </button>
                    </div>
                  </div>
                )}
              </div>
            ))}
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
              aria-label={slashOpen ? "选择技能" : "选择参考资料"}
              className="absolute bottom-full left-5 right-5 z-20 mb-1 max-h-[220px] overflow-auto rounded-[6px] border p-1 shadow-md"
              style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
            >
              {options.length === 0 && (
                <p role="status" className="px-2 py-1.5 text-[12px] text-[var(--ink-muted)]">
                  {slashOpen ? "没有匹配的技能" : searching ? "正在检索…" :
                    atQuery ? "没有匹配的资料" : "输入关键词检索知识库或个人文档"}
                  <span className="float-right">Esc 关闭</span>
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
                    borderColor: "var(--border-strong)",
                    backgroundColor: "var(--bg-surface)",
                  }}
                >
                  <AtSign size={11} style={{ color: "var(--accent)" }} />
                  <span className="max-w-[180px] truncate">{ref.title}</span>
                  <button
                    type="button"
                    onClick={() =>
                      setReferences((prev) => prev.filter((r) => !(r.id === ref.id && r.kind === ref.kind)))
                    }
                    aria-label="移除引用"
                    className="btn-ghost rounded p-0.5"
                  >
                    <X size={11} />
                  </button>
                </span>
              ))}
            </div>
          )}

          <div className="flex items-end gap-2">
            <textarea
              ref={composer}
              aria-label="知识对话输入框"
              aria-autocomplete="list"
              aria-controls={pickerOpen ? "chat-options" : undefined}
              aria-activedescendant={options[optionIndex] ? `chat-option-${optionIndex}` : undefined}
              value={input}
              onBlur={() => { setSlashOpen(false); setAtOpen(false); }}
              onChange={(e) => handleInputChange(e.target.value)}
              onKeyDown={(e) => {
                if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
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
                if (e.key === "Enter" && !e.repeat) {
                  e.preventDefault();
                  void handleSend();
                }
              }}
              rows={2}
              placeholder="输入问题，/ 唤起 Skill，@ 引用 Wiki 或个人文档（Enter 发送，Shift+Enter 换行）"
              className="textarea-desktop flex-1 resize-none"
            />

            {streaming ? (
              <button type="button" onClick={() => void handleAbort()} className="btn-base btn-secondary">
                <Square size={12} />
                <span>停止</span>
              </button>
            ) : (
              <button
                type="button"
                disabled={!input.trim() || loadingSessions || needsHistory}
                onClick={() => void handleSend()}
                className="btn-base btn-primary"
              >
                <Send size={13} />
                <span>发送</span>
              </button>
            )}
          </div>
        </div>
      </div>

      {/* Right context summary panel */}
      <div
        className="scroll-region hidden w-[clamp(206px,18vw,240px)] shrink-0 border-l p-3 lg:block"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <h3 className="mb-2 text-[12px] font-semibold" style={{ color: "var(--ink)" }}>
          当前会话上下文
        </h3>

        <div className="mb-4 space-y-1.5 text-[12px]">
          <div className="flex items-center justify-between">
            <span style={{ color: "var(--ink-muted)" }}>模式</span>
            <span className="font-mono">WikiChat（只读沙盒）</span>
          </div>
          <div className="flex items-center justify-between">
            <span style={{ color: "var(--ink-muted)" }}>激活 Skill</span>
            <span className="font-mono" style={{ color: "var(--accent)" }}>
              {activeSession?.active_skill ?? "无"}
            </span>
          </div>
          <div className="flex items-center justify-between tabular-nums">
            <span style={{ color: "var(--ink-muted)" }}>消息数</span>
            <span>{currentMessages.length}</span>
          </div>
        </div>

        <h4 className="mb-1.5 flex items-center gap-1 text-[12px] font-semibold">
          <Sparkles size={12} style={{ color: "var(--accent)" }} />
          <span>可用 Skills（{skills.length}）</span>
        </h4>
        <div className="mb-4 space-y-1">
          {skills.map((sk) => (
            <button
              key={sk.name}
              type="button"
              onClick={() => handlePickSkill(sk)}
              title={sk.description}
              className="list-row block w-full rounded-[4px] px-2 py-1 text-left text-[12px]"
            >
              <div className="font-mono font-medium" style={{ color: "var(--ink)" }}>
                /{sk.name}
              </div>
              <div className="truncate text-[11px]" style={{ color: "var(--ink-muted)" }}>
                {sk.description}
              </div>
            </button>
          ))}
        </div>

        <h4 className="mb-1.5 text-[12px] font-semibold">本会话引用出处</h4>
        {uniqueCitations.length === 0 ? (
          <div className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
            对话触发检索后，引用卡片将汇总在此处。
          </div>
        ) : (
          <div className="space-y-1">
            {uniqueCitations.map((c) => (
              <button
                key={c.code}
                type="button"
                onClick={() => c.kind === "wiki" && onJumpToWiki(c.target_id)}
                className="list-row block w-full rounded-[4px] px-2 py-1 text-left text-[12px]"
              >
                <div className="font-mono text-[11px]" style={{ color: "var(--accent)" }}>
                  [{c.code}]
                </div>
                <div className="truncate" style={{ color: "var(--ink-secondary)" }}>
                  {c.title}
                </div>
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
