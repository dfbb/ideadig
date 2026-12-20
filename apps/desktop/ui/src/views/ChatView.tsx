import { useCallback, useEffect, useRef, useState } from "react";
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
  thinking?: string;
  tools: ChatToolCall[];
  citations: ChatCitation[];
  proposalSummary?: string;
  evolvedCommit?: string;
}

interface ChatViewProps {
  seedReference?: PiReferenceContext | null;
  seedPrompt?: string | null;
  onConsumeSeed: () => void;
  onJumpToWiki: (wikiId: string) => void;
  onTransferToStudio: (topic: string, wikiIds: string[]) => void;
  onNotify: (msg: string) => void;
}

export function ChatView({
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
  const [messagesBySession, setMessagesBySession] = useState<Record<string, ChatMessage[]>>({
    "sess-default": [
      {
        id: "m-init",
        role: "assistant",
        content:
          "已连接本地内嵌 Pi Agent 与个人知识库索引。输入 `/` 可调用内置或自定义 Skills（如 `/skill:contradiction-audit`），输入 `@` 可精准挂载 Wiki 页面或个人历史文档。",
        tools: [],
        citations: [],
      },
    ],
  });

  const [skills, setSkills] = useState<PiSkillSummary[]>([]);
  const [input, setInput] = useState("");
  const [references, setReferences] = useState<PiReferenceContext[]>([]);
  const [streaming, setStreaming] = useState(false);
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({});

  // Autocomplete popovers
  const [slashOpen, setSlashOpen] = useState(false);
  const [atOpen, setAtOpen] = useState(false);
  const [atQuery, setAtQuery] = useState("");
  const [atWikiHits, setAtWikiHits] = useState<WikiSearchHit[]>([]);
  const [atCorpusHits, setAtCorpusHits] = useState<CorpusHit[]>([]);

  const endRef = useRef<HTMLDivElement | null>(null);
  const activeSessionRef = useRef<string | null>(activeSessionId);
  activeSessionRef.current = activeSessionId;

  const hydrateSessionHistory = useCallback((session: PiSessionSummary) => {
    const history = session.messages;
    if (!history || history.length === 0) return;
    setMessagesBySession((prev) => {
      if ((prev[session.session_id]?.length ?? 0) > 0) return prev;
      return {
        ...prev,
        [session.session_id]: history.map((m) => {
          const role = m.role === "user" ? "user" : "assistant";
          if (role === "assistant") {
            const parsed = splitThinkContent(m.content);
            return {
              id: m.id,
              role,
              content: parsed.content,
              thinking: parsed.thinking || undefined,
              tools: [],
              citations: [],
            };
          }
          return {
            id: m.id,
            role,
            content: m.content,
            tools: [],
            citations: [],
          };
        }),
      };
    });
  }, []);

  const handleSelectSession = useCallback(
    (session: PiSessionSummary) => {
      setActiveSessionId(session.session_id);
      hydrateSessionHistory(session);
    },
    [hydrateSessionHistory]
  );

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
        if (!activeSessionRef.current && sessList[0]) {
          handleSelectSession(sessList[0]);
        }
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
  }, [handleSelectSession, onNotify]);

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
      setInput(seedPrompt);
    }
    onConsumeSeed();
  }, [seedReference, seedPrompt, onConsumeSeed]);

  // Subscribe to streaming pi_chat_event
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    onPiChatEvent((ev: PiChatEvent) => {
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
          const combined = msg.content + ev.text;
          const parsed = splitThinkContent(combined);
          if (parsed.thinking) {
            msg.thinking = msg.thinking ? `${msg.thinking}\n${parsed.thinking}` : parsed.thinking;
          }
          msg.content = parsed.content;
        } else if (ev.kind === "thinking" && ev.text) {
          msg.thinking = (msg.thinking ?? "") + ev.text;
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
          setStreaming(false);
        } else if (ev.kind === "done") {
          if (ev.text && ev.text.trim()) {
            const parsed = splitThinkContent(ev.text);
            msg.content = parsed.content;
          } else if (msg.content) {
            const parsed = splitThinkContent(msg.content);
            msg.content = parsed.content;
          }
          setStreaming(false);
        }

        list[idx] = msg;
        return { ...prev, [ev.session_id]: list };
      });
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, []);

  // @ reference picker query
  useEffect(() => {
    if (!atOpen) return;
    const timer = window.setTimeout(() => {
      Promise.all([
        wikiSearch({ query: atQuery, limit: 6 }),
        corpusSearch({ query: atQuery, limit: 6 }),
      ])
        .then(([wHits, cHits]) => {
          setAtWikiHits(wHits);
          setAtCorpusHits(cHits);
        })
        .catch(() => {
          // ignore
        });
    }, 120);
    return () => window.clearTimeout(timer);
  }, [atOpen, atQuery]);

  const currentMessages = activeSessionId ? messagesBySession[activeSessionId] ?? [] : [];

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [currentMessages.length, streaming]);

  const handleInputChange = (val: string) => {
    setInput(val);
    const trimmed = val.trimStart();
    if (trimmed.startsWith("/") && !trimmed.includes(" ")) {
      setSlashOpen(true);
      setAtOpen(false);
    } else {
      setSlashOpen(false);
    }
    const atMatch = val.match(/@([^\s@]*)$/);
    if (atMatch) {
      setAtOpen(true);
      setAtQuery(atMatch[1]);
    } else {
      setAtOpen(false);
    }
  };

  const handlePickSkill = (skill: PiSkillSummary) => {
    setInput(`/skill:${skill.name} `);
    setSlashOpen(false);
  };

  const handlePickReference = (ref: PiReferenceContext) => {
    setReferences((prev) =>
      prev.some((r) => r.id === ref.id && r.kind === ref.kind) ? prev : [...prev, ref]
    );
    setInput((prev) => prev.replace(/@([^\s@]*)$/, ""));
    setAtOpen(false);
  };

  const handleSend = useCallback(async () => {
    const text = input.trim();
    if (!text || streaming) return;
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
      setMessagesBySession((prev) => ({
        ...prev,
        [sid]: [
          ...(prev[sid] ?? []),
          {
            id: `u-${Date.now()}`,
            role: "user",
            content: text,
            tools: [],
            citations: [],
          },
          {
            id: res.turn_id,
            role: "assistant",
            content: "",
            tools: [],
            citations: [],
          },
        ],
      }));

      const freshSessions = await piListSessions();
      setSessions(freshSessions);
    } catch (err) {
      setStreaming(false);
      onNotify(`发送消息失败：${String(err)}`);
    }
  }, [input, streaming, activeSessionId, references, onNotify]);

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
  const allSessionCitations = currentMessages.flatMap((m) => m.citations);
  const uniqueCitations = Array.from(
    new Map(allSessionCitations.map((c) => [c.code, c])).values()
  );

  const filteredSkills = skills.filter((s) => {
    const q = input.trim().replace(/^\/(skill:)?/, "").toLowerCase();
    return !q || s.name.toLowerCase().includes(q) || s.description.toLowerCase().includes(q);
  });

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left session list */}
      <div
        className="flex w-[220px] shrink-0 flex-col border-r"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div className="border-b p-2.5" style={{ borderColor: "var(--border)" }}>
          <button
            type="button"
            onClick={() => {
              setActiveSessionId(null);
              setReferences([]);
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
                onClick={() => handleSelectSession(s)}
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
        <div className="scroll-region flex-1 px-6 py-4">
          <div className="mx-auto max-w-[740px] space-y-4">
            {currentMessages.length === 0 && (
              <div className="py-10 text-center text-[13px]" style={{ color: "var(--ink-muted)" }}>
                输入问题、键入 <code className="font-mono">/</code> 选择 Skill，或键入 <code className="font-mono">@</code> 挂载知识库与个人文档。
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
                    onSelectWikiId={(wikiId) => onJumpToWiki(wikiId)}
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
            <div ref={endRef} />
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
          {/* Slash Skill autocomplete */}
          {slashOpen && filteredSkills.length > 0 && (
            <div
              role="listbox"
              className="absolute bottom-full left-5 right-5 z-20 mb-1 max-h-[200px] overflow-auto rounded-[6px] border p-1 shadow-md"
              style={{
                backgroundColor: "var(--bg-surface)",
                borderColor: "var(--border-strong)",
              }}
            >
              {filteredSkills.map((sk) => (
                <button
                  key={sk.name}
                  type="button"
                  onClick={() => handlePickSkill(sk)}
                  className="list-row flex w-full items-center justify-between rounded-[4px] px-2.5 py-1.5 text-left"
                >
                  <span className="font-mono text-[12px] font-semibold" style={{ color: "var(--accent)" }}>
                    /skill:{sk.name}
                  </span>
                  <span className="ml-3 truncate text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                    {sk.description}
                  </span>
                </button>
              ))}
            </div>
          )}

          {/* @ Wiki & Corpus picker */}
          {atOpen && (
            <div
              role="listbox"
              className="absolute bottom-full left-5 right-5 z-20 mb-1 max-h-[220px] overflow-auto rounded-[6px] border p-1.5 shadow-md"
              style={{
                backgroundColor: "var(--bg-surface)",
                borderColor: "var(--border-strong)",
              }}
            >
              <div className="px-2 py-1 text-[11px] font-semibold" style={{ color: "var(--ink-muted)" }}>
                引用 Wiki 页面
              </div>
              {atWikiHits.map((w) => (
                <button
                  key={w.id}
                  type="button"
                  onClick={() => handlePickReference({ kind: "wiki", id: w.id, title: w.title })}
                  className="list-row flex w-full items-center justify-between rounded-[4px] px-2 py-1 text-left text-[12px]"
                >
                  <span className="truncate">{w.title}</span>
                  <span className="font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                    W:{w.id}
                  </span>
                </button>
              ))}
              <div className="mt-1 px-2 py-1 text-[11px] font-semibold" style={{ color: "var(--ink-muted)" }}>
                引用个人历史语料
              </div>
              {atCorpusHits.map((c) => (
                <button
                  key={c.id}
                  type="button"
                  onClick={() => handlePickReference({ kind: "corpus", id: c.id, title: c.title })}
                  className="list-row flex w-full items-center justify-between rounded-[4px] px-2 py-1 text-left text-[12px]"
                >
                  <span className="truncate">{c.title}</span>
                  <span className="font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                    {c.format.toUpperCase()}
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
              value={input}
              onChange={(e) => handleInputChange(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  void handleSend();
                } else if (e.key === "Escape") {
                  setSlashOpen(false);
                  setAtOpen(false);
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
                disabled={!input.trim()}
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
        className="scroll-region hidden w-[240px] shrink-0 border-l p-3 lg:block"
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
              onClick={() => setInput(`/skill:${sk.name} `)}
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
