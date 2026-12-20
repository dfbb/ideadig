import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Bookmark,
  ExternalLink,
  FileText,
  MessageCircle,
  MessageSquarePlus,
  Search,
  Sparkles,
  ThumbsDown,
  ThumbsUp,
  XCircle,
} from "lucide-react";
import { isEditableTarget } from "../lib/desktopShell";
import {
  getInterests,
  hydrateItem,
  listFeed,
  loadComments,
  openExternalPath,
  submitFeedback,
} from "../lib/ipc";
import type {
  FeedbackAction,
  FeedComment,
  FeedItem,
  FeedTabFilter,
  InterestDirection,
} from "../lib/types";
import { MarkdownView } from "../components/MarkdownView";

interface FeedViewProps {
  onAskPiWithFeed: (item: FeedItem) => void;
  onNotify: (msg: string) => void;
  refreshToken: number;
}

const FILTER_TABS: Array<{ id: FeedTabFilter; label: string }> = [
  { id: "all", label: "全部" },
  { id: "unread", label: "未读" },
  { id: "high_gain", label: "高增量" },
  { id: "bookmarks", label: "外部收藏" },
  { id: "direction", label: "按方向" },
];

const BOOKMARK_PLATFORM_OPTIONS: Array<{ value: string; label: string }> = [
  { value: "", label: "全部平台" },
  { value: "twitter", label: "Twitter / X" },
  { value: "zhihu", label: "知乎" },
  { value: "weibo", label: "微博" },
  { value: "reddit", label: "Reddit" },
];

const FEED_PAGE_SIZE = 100;

function formatAge(iso: string | null): string {
  if (!iso) return "近期";
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return iso;
  const hours = Math.max(0, Math.round((Date.now() - ts) / 3600000));
  if (hours < 1) return "刚刚";
  if (hours < 24) return `${hours}h`;
  return `${Math.round(hours / 24)}d`;
}

export function FeedView({ onAskPiWithFeed, onNotify, refreshToken }: FeedViewProps) {
  const [tab, setTab] = useState<FeedTabFilter>("all");
  const [directionId, setDirectionId] = useState<string>("");
  const [bookmarkPlatform, setBookmarkPlatform] = useState<string>("");
  const [directions, setDirections] = useState<InterestDirection[]>([]);
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState<number>(FEED_PAGE_SIZE);
  const [items, setItems] = useState<FeedItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const [hydrating, setHydrating] = useState(false);
  const [commentsByItem, setCommentsByItem] = useState<Record<string, FeedComment[]>>({});
  const [loadingComments, setLoadingComments] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const feedReqSeqRef = useRef(0);

  useEffect(() => {
    setLimit(FEED_PAGE_SIZE);
  }, [tab, directionId, bookmarkPlatform, query]);

  const loadFeedList = useCallback(async () => {
    const seq = ++feedReqSeqRef.current;
    setLoading(true);
    try {
      const list = await listFeed({
        tab,
        direction_id: tab === "direction" ? directionId || null : null,
        platform: tab === "bookmarks" && bookmarkPlatform ? bookmarkPlatform : null,
        query: query.trim() || null,
        limit,
      });
      if (seq !== feedReqSeqRef.current) return;
      setItems(list);
      setSelectedId((prev) => {
        if (prev && list.some((i) => i.id === prev)) return prev;
        return list[0]?.id ?? null;
      });
    } catch (err) {
      if (seq === feedReqSeqRef.current) {
        onNotify(`加载阅读流失败：${String(err)}`);
      }
    } finally {
      if (seq === feedReqSeqRef.current) {
        setLoading(false);
      }
    }
  }, [tab, directionId, bookmarkPlatform, query, limit, onNotify]);

  useEffect(() => {
    void loadFeedList();
  }, [loadFeedList, refreshToken]);

  useEffect(() => {
    let cancelled = false;
    getInterests()
      .then((cfg) => {
        if (cancelled) return;
        setDirections(cfg.directions);
        setDirectionId((prev) => prev || cfg.directions[0]?.id || "");
      })
      .catch(() => {
        // non-fatal
      });
    return () => {
      cancelled = true;
    };
  }, [refreshToken]);

  const selectedIndex = useMemo(
    () => items.findIndex((i) => i.id === selectedId),
    [items, selectedId]
  );
  const selectedItem = selectedIndex >= 0 ? items[selectedIndex] : null;

  const handleFeedback = useCallback(
    async (item: FeedItem, action: FeedbackAction) => {
      if (submitting) return;
      setSubmitting(true);
      try {
        const res = await submitFeedback({ item_id: item.id, action });
        setItems((prev) =>
          prev.map((row) =>
            row.id === item.id ? { ...row, read_state: res.read_state } : row
          )
        );
        const label =
          action === "agree"
            ? "已赞同并入队更新个人立场"
            : action === "disagree"
              ? "已记录反对立场并保留主题关注"
              : action === "useless"
                ? "已标记没用（不写入知识库）"
                : "已记录阅读";
        onNotify(label);

        if (action === "useless" && selectedIndex >= 0 && selectedIndex + 1 < items.length) {
          setSelectedId(items[selectedIndex + 1].id);
        }
      } catch (err) {
        onNotify(`提交反馈失败：${String(err)}`);
      } finally {
        setSubmitting(false);
      }
    },
    [submitting, onNotify, selectedIndex, items]
  );

  const handleHydrate = async (parseArxivPdf: boolean) => {
    if (!selectedItem || hydrating) return;
    setHydrating(true);
    try {
      const res = await hydrateItem({
        item_id: selectedItem.id,
        parse_arxiv_pdf: parseArxivPdf,
      });
      setItems((prev) =>
        prev.map((row) =>
          row.id === selectedItem.id
            ? { ...row, raw_text: res.full_text, full_text_fetched: res.full_text_fetched }
            : row
        )
      );
      onNotify(parseArxivPdf ? "已完成 arXiv PDF 深度解析" : "已完成全文补抓");
    } catch (err) {
      onNotify(`正文补全失败：${String(err)}`);
    } finally {
      setHydrating(false);
    }
  };

  const handleLoadComments = async () => {
    if (!selectedItem || loadingComments) return;
    setLoadingComments(true);
    try {
      const rows = await loadComments({ item_id: selectedItem.id, limit: 20 });
      setCommentsByItem((prev) => ({ ...prev, [selectedItem.id]: rows }));
    } catch (err) {
      onNotify(`加载评论失败：${String(err)}`);
    } finally {
      setLoadingComments(false);
    }
  };

  // Feed keyboard navigation & 1/2/3/O/A hotkeys (DK-05, DK-06)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (isEditableTarget(e.target) || e.metaKey || e.ctrlKey || e.altKey) return;
      if (items.length === 0) return;

      if (e.key === "j" || e.key === "ArrowDown") {
        e.preventDefault();
        const next = Math.min(items.length - 1, Math.max(0, selectedIndex + 1));
        setSelectedId(items[next].id);
        return;
      }
      if (e.key === "k" || e.key === "ArrowUp") {
        e.preventDefault();
        const prev = Math.max(0, selectedIndex - 1);
        setSelectedId(items[prev].id);
        return;
      }

      if (!selectedItem) return;
      if (e.key === "1") {
        e.preventDefault();
        void handleFeedback(selectedItem, "agree");
      } else if (e.key === "2") {
        e.preventDefault();
        void handleFeedback(selectedItem, "disagree");
      } else if (e.key === "3") {
        e.preventDefault();
        void handleFeedback(selectedItem, "useless");
      } else if (e.key.toLowerCase() === "o") {
        e.preventDefault();
        void openExternalPath({ target: selectedItem.canonical_url });
      } else if (e.key.toLowerCase() === "a") {
        e.preventDefault();
        onAskPiWithFeed(selectedItem);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [items, selectedIndex, selectedItem, handleFeedback, onAskPiWithFeed]);

  const activeComments = selectedItem ? commentsByItem[selectedItem.id] : undefined;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Filter toolbar */}
      <div
        role="toolbar"
        aria-label="阅读流筛选"
        className="chrome flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-4 py-2"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border)",
        }}
      >
        <div className="flex items-center gap-2">
          <div className="segmented" role="tablist" aria-label="信息流视图切换">
            {FILTER_TABS.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={tab === t.id}
                onClick={() => setTab(t.id)}
                className="segmented-item"
              >
                {t.label}
              </button>
            ))}
          </div>

          {tab === "bookmarks" && (
            <select
              value={bookmarkPlatform}
              onChange={(e) => setBookmarkPlatform(e.target.value)}
              className="input-desktop"
              aria-label="按平台筛选收藏"
            >
              {BOOKMARK_PLATFORM_OPTIONS.map((opt) => (
                <option key={opt.value || "all"} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          )}

          {tab === "direction" && directions.length > 0 && (
            <select
              value={directionId}
              onChange={(e) => setDirectionId(e.target.value)}
              className="input-desktop"
              aria-label="选择关注方向"
            >
              {directions.map((d) => (
                <option key={d.id} value={d.id}>
                  {d.name}
                </option>
              ))}
            </select>
          )}
        </div>

        <div className="relative flex items-center">
          <Search
            size={13}
            className="pointer-events-none absolute left-2.5"
            style={{ color: "var(--ink-muted)" }}
          />
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="过滤标题或摘要…"
            spellCheck={false}
            autoComplete="off"
            className="input-desktop w-[210px] pl-7"
          />
        </div>
      </div>

      {/* Main split: left compact list + right reader */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* Compact feed list */}
        <div
          role="listbox"
          aria-label="今日条目列表"
          className="scroll-region w-[360px] shrink-0 border-r"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
          }}
        >
          {loading && items.length === 0 ? (
            <div className="p-4 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              正在加载今日阅读流…
            </div>
          ) : items.length === 0 ? (
            <div className="p-4 text-[12px]" style={{ color: "var(--ink-muted)" }}>
              当前筛选条件下暂无条目。点击右上角「立即同步」拉取最新内容。
            </div>
          ) : (
            items.map((item) => {
              const selected = item.id === selectedId;
              return (
                <button
                  key={item.id}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  onClick={() => setSelectedId(item.id)}
                  className="list-row block w-full border-b px-3.5 py-2.5 text-left"
                  style={{
                    borderColor: "var(--border)",
                    opacity: item.read_state === "useless" ? 0.52 : 1,
                  }}
                >
                  <div className="mb-1 flex items-center justify-between gap-2 text-[11px] tabular-nums">
                    <span className="flex items-center gap-1.5 font-medium" style={{ color: "var(--ink-secondary)" }}>
                      <span className="uppercase">{item.platform}</span>
                      {item.is_bookmark && (
                        <Bookmark size={11} style={{ color: "var(--accent)" }} />
                      )}
                      {item.read_state === "agreed" && (
                        <span style={{ color: "var(--success)" }}>已赞同</span>
                      )}
                      {item.read_state === "disagreed" && (
                        <span style={{ color: "var(--warning)" }}>已反对</span>
                      )}
                    </span>
                    <span style={{ color: "var(--ink-muted)" }}>
                      增量 {Math.round(item.jev_info_gain * 100)} · {formatAge(item.published_at)}
                    </span>
                  </div>

                  <div
                    className="mb-1 line-clamp-2 text-[13px] leading-snug"
                    style={{
                      fontWeight: item.read_state === "unread" ? 600 : 500,
                      color: "var(--ink)",
                    }}
                  >
                    {item.title}
                  </div>

                  <div
                    className="mb-1 line-clamp-1 text-[12px]"
                    style={{ color: "var(--accent)" }}
                  >
                    {item.recommend_reason}
                  </div>

                  <div
                    className="line-clamp-2 text-[12px] leading-relaxed"
                    style={{ color: "var(--ink-secondary)" }}
                  >
                    {item.summary_md}
                  </div>
                </button>
              );
            })
          )}
          {!loading && items.length >= limit && (
            <div className="p-3 text-center">
              <button
                type="button"
                onClick={() => setLimit((prev) => prev + FEED_PAGE_SIZE)}
                className="btn-base btn-secondary btn-sm"
              >
                加载更多（当前已展示 {items.length} 条）
              </button>
            </div>
          )}
        </div>

        {/* Right detail reader */}
        <div
          className="flex min-w-0 flex-1 flex-col overflow-hidden"
          style={{ backgroundColor: "var(--bg-surface)" }}
        >
          {!selectedItem ? (
            <div className="flex flex-1 items-center justify-center text-[13px]" style={{ color: "var(--ink-muted)" }}>
              在左侧选择条目以展开精读与反馈（快捷键 J / K）
            </div>
          ) : (
            <>
              <div className="scroll-region flex-1 px-6 py-5">
                <article className="mx-auto max-w-[700px]">
                  <div className="mb-2 flex flex-wrap items-center gap-2 text-[12px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                    <span className="font-medium uppercase" style={{ color: "var(--ink-secondary)" }}>
                      {selectedItem.platform}
                    </span>
                    {selectedItem.author && <span>· {selectedItem.author}</span>}
                    <span>· {formatAge(selectedItem.published_at)}</span>
                    <span>· 综合分 {(selectedItem.rank_score * 100).toFixed(0)}</span>
                    <span>· 信息增量 {(selectedItem.jev_info_gain * 100).toFixed(0)}%</span>
                    {selectedItem.cluster_sources.length > 1 && (
                      <span>· 同事件源：{selectedItem.cluster_sources.join(" / ")}</span>
                    )}
                  </div>

                  <h2
                    className="selectable mb-3 font-semibold tracking-tight"
                    style={{ fontSize: "18px", lineHeight: 1.35, color: "var(--ink)" }}
                  >
                    {selectedItem.title}
                  </h2>

                  <div
                    className="selectable mb-4 rounded-[6px] border px-3.5 py-2.5 text-[12.5px]"
                    style={{
                      backgroundColor: "var(--bg-canvas)",
                      borderColor: "var(--border)",
                      color: "var(--ink-secondary)",
                    }}
                  >
                    <span className="font-semibold" style={{ color: "var(--accent)" }}>
                      推荐理由：
                    </span>
                    {selectedItem.recommend_reason}
                  </div>

                  {/* Summary */}
                  <section className="mb-5">
                    <h3 className="mb-1.5 text-[13px] font-semibold">中文精炼摘要</h3>
                    <MarkdownView markdown={selectedItem.summary_md} />
                  </section>

                  {/* Methodology notes */}
                  {selectedItem.methodology_notes.length > 0 && (
                    <section className="mb-5">
                      <h3 className="mb-2 flex items-center gap-1.5 text-[13px] font-semibold">
                        <Sparkles size={13} style={{ color: "var(--layer-infer)" }} />
                        <span>方法论初析</span>
                      </h3>
                      <div className="space-y-2">
                        {selectedItem.methodology_notes.map((note, idx) => (
                          <div
                            key={idx}
                            className="selectable rounded-r-[5px] border-l-[3px] px-3 py-2 text-[13px]"
                            style={{
                              borderLeftColor: "var(--layer-infer)",
                              backgroundColor: "var(--layer-infer-bg)",
                            }}
                          >
                            <span className="font-semibold" style={{ color: "var(--layer-infer)" }}>
                              {note.method}：
                            </span>
                            <span>{note.insight}</span>
                          </div>
                        ))}
                      </div>
                    </section>
                  )}

                  {/* Full text / arXiv PDF hydration */}
                  <section className="mb-5 border-t pt-4" style={{ borderColor: "var(--border)" }}>
                    <div className="mb-2 flex items-center justify-between">
                      <h3 className="text-[13px] font-semibold">
                        原文内容 {selectedItem.full_text_fetched ? "（已补全）" : "（摘要阶段）"}
                      </h3>
                      <div className="flex items-center gap-2">
                        {selectedItem.is_arxiv && (
                          <button
                            type="button"
                            disabled={hydrating}
                            onClick={() => void handleHydrate(true)}
                            className="btn-base btn-secondary btn-sm"
                          >
                            <FileText size={12} />
                            <span>{hydrating ? "解析中…" : "深度解析 PDF"}</span>
                          </button>
                        )}
                        {!selectedItem.full_text_fetched && !selectedItem.is_arxiv && (
                          <button
                            type="button"
                            disabled={hydrating}
                            onClick={() => void handleHydrate(false)}
                            className="btn-base btn-secondary btn-sm"
                          >
                            <FileText size={12} />
                            <span>{hydrating ? "抓取中…" : "补抓全文"}</span>
                          </button>
                        )}
                        <button
                          type="button"
                          disabled={loadingComments}
                          onClick={() => void handleLoadComments()}
                          className="btn-base btn-secondary btn-sm"
                        >
                          <MessageCircle size={12} />
                          <span>{loadingComments ? "加载中…" : "加载评论"}</span>
                        </button>
                      </div>
                    </div>

                    <div
                      className="selectable whitespace-pre-wrap text-[13.5px] leading-relaxed"
                      style={{ color: "var(--ink)" }}
                    >
                      {selectedItem.raw_text}
                    </div>
                  </section>

                  {/* On-demand comments */}
                  {activeComments && (
                    <section className="mb-4 border-t pt-4" style={{ borderColor: "var(--border)" }}>
                      <h3 className="mb-2 text-[13px] font-semibold">
                        社区讨论（{activeComments.length} 条）
                      </h3>
                      <div className="space-y-2.5">
                        {activeComments.map((c) => (
                          <div
                            key={c.id}
                            className="selectable border-l-2 pl-3 text-[12.5px]"
                            style={{ borderColor: "var(--border-strong)" }}
                          >
                            <div className="mb-0.5 flex items-center gap-2 text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                              <span className="font-medium" style={{ color: "var(--ink-secondary)" }}>
                                {c.author}
                              </span>
                              {c.score !== null && <span className="tabular-nums">+{c.score}</span>}
                            </div>
                            <div style={{ color: "var(--ink)" }}>{c.body}</div>
                          </div>
                        ))}
                      </div>
                    </section>
                  )}
                </article>
              </div>

              {/* Sticky bottom feedback bar */}
              <div
                role="toolbar"
                aria-label="阅读反馈操作栏"
                className="chrome flex shrink-0 items-center justify-between border-t px-5 py-2"
                style={{
                  backgroundColor: "var(--bg-canvas)",
                  borderColor: "var(--border)",
                }}
              >
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={submitting}
                    onClick={() => void handleFeedback(selectedItem, "agree")}
                    className={`btn-base ${selectedItem.read_state === "agreed" ? "btn-primary" : "btn-secondary"}`}
                  >
                    <ThumbsUp size={13} />
                    <span>赞同</span>
                    <kbd className="kbd-hint">1</kbd>
                  </button>
                  <button
                    type="button"
                    disabled={submitting}
                    onClick={() => void handleFeedback(selectedItem, "disagree")}
                    className="btn-base btn-secondary"
                    style={
                      selectedItem.read_state === "disagreed"
                        ? { borderColor: "var(--warning)", color: "var(--warning)" }
                        : undefined
                    }
                  >
                    <ThumbsDown size={13} />
                    <span>反对</span>
                    <kbd className="kbd-hint">2</kbd>
                  </button>
                  <button
                    type="button"
                    disabled={submitting}
                    onClick={() => void handleFeedback(selectedItem, "useless")}
                    className="btn-base btn-ghost"
                  >
                    <XCircle size={13} />
                    <span>没用</span>
                    <kbd className="kbd-hint">3</kbd>
                  </button>
                </div>

                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => void openExternalPath({ target: selectedItem.canonical_url })}
                    className="btn-base btn-secondary"
                  >
                    <ExternalLink size={13} />
                    <span>打开原文</span>
                    <kbd className="kbd-hint">O</kbd>
                  </button>
                  <button
                    type="button"
                    onClick={() => onAskPiWithFeed(selectedItem)}
                    className="btn-base btn-primary"
                  >
                    <MessageSquarePlus size={13} />
                    <span>用 Pi 追问</span>
                    <kbd className="kbd-hint" style={{ backgroundColor: "rgba(255,255,255,0.2)", borderColor: "transparent", color: "inherit" }}>
                      A
                    </kbd>
                  </button>
                </div>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
