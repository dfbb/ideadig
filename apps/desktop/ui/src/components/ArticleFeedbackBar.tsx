import { useEffect, useRef, useState } from "react";
import {
  Ban,
  Bookmark,
  FileSearch,
  MessageSquarePlus,
  MoreHorizontal,
  PenTool,
  ThumbsDown,
  ThumbsUp,
  XCircle,
} from "lucide-react";
import type { TranslateFn } from "../i18n";
import type { FeedItem, VoteStateDto } from "../lib/types";

interface ArticleFeedbackBarProps {
  item: FeedItem;
  actionsDisabled: boolean;
  submitting: boolean;
  onFeedback: (item: FeedItem, action: VoteStateDto, note?: string) => void;
  onToggleBookmark?: (item: FeedItem) => void;
  onBlockSource?: (item: FeedItem) => void;
  onBlockTopic?: (item: FeedItem, topic: string) => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferToStudio?: (item: FeedItem) => void;
  onOpenFilterLog?: (item: FeedItem) => void;
  t: TranslateFn;
}

export function ArticleFeedbackBar({
  item,
  actionsDisabled,
  submitting,
  onFeedback,
  onToggleBookmark,
  onBlockSource,
  onBlockTopic,
  onAskPiWithFeed,
  onTransferToStudio,
  onOpenFilterLog,
  t,
}: ArticleFeedbackBarProps) {
  const [disagreeOpen, setDisagreeOpen] = useState(false);
  const [disagreeNote, setDisagreeNote] = useState("");
  const [blockMenuOpen, setBlockMenuOpen] = useState(false);
  const blockMenuRef = useRef<HTMLDivElement>(null);
  const disagreeBoxRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setDisagreeOpen(false);
    setDisagreeNote("");
    setBlockMenuOpen(false);
  }, [item.id]);

  useEffect(() => {
    if (!blockMenuOpen && !disagreeOpen) return;
    const onMouseDown = (e: MouseEvent) => {
      if (blockMenuOpen && blockMenuRef.current && !blockMenuRef.current.contains(e.target as Node)) {
        setBlockMenuOpen(false);
      }
      if (disagreeOpen && disagreeBoxRef.current && !disagreeBoxRef.current.contains(e.target as Node)) {
        setDisagreeOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setBlockMenuOpen(false);
        setDisagreeOpen(false);
      }
    };
    window.addEventListener("mousedown", onMouseDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("mousedown", onMouseDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [blockMenuOpen, disagreeOpen]);

  const activeVote: VoteStateDto | null =
    item.vote_state ??
    (item.read_state === "like" ||
    item.read_state === "dislike" ||
    item.read_state === "not_interested" ||
    item.read_state === "disagree"
      ? item.read_state
      : null);
  const topics = item.topics ?? [];
  const canBlockSource = Boolean(onBlockSource && item.source_id.trim().length > 0);
  const canBlockTopics = Boolean(onBlockTopic && topics.length > 0);
  const canBlock = canBlockSource || canBlockTopics;
  const sourceBlockLabel = item.source_title || item.author || item.source_id;

  return (
    <div
      role="toolbar"
      aria-label={t("reader.detail.bar.aria")}
      className="reader-actions chrome relative flex shrink-0 items-center justify-between gap-2 border-t px-4 py-1.5"
      style={{
        backgroundColor: "var(--bg-canvas)",
        borderColor: "var(--border)",
      }}
    >
      <div className="flex min-w-0 items-center gap-1">
        <button
          type="button"
          aria-pressed={activeVote === "like"}
          disabled={actionsDisabled || submitting}
          onClick={() => onFeedback(item, "like")}
          title={t("reader.detail.bar.likeTitle")}
          className="btn-base btn-secondary btn-sm"
          style={
            activeVote === "like"
              ? {
                  backgroundColor: "var(--success)",
                  borderColor: "var(--success)",
                  color: "var(--accent-fg)",
                }
              : undefined
          }
        >
          <ThumbsUp size={12} />
          <span>
            {activeVote === "like" ? t("reader.detail.bar.liked") : t("reader.detail.bar.like")}
          </span>
          <kbd
            className="kbd-hint"
            style={
              activeVote === "like"
                ? {
                    backgroundColor: "rgba(255,255,255,0.2)",
                    borderColor: "transparent",
                    color: "inherit",
                  }
                : undefined
            }
          >
            1
          </kbd>
        </button>

        <button
          type="button"
          aria-pressed={activeVote === "dislike"}
          disabled={actionsDisabled || submitting}
          onClick={() => onFeedback(item, "dislike")}
          title={t("reader.detail.bar.dislikeTitle")}
          className="btn-base btn-secondary btn-sm"
          style={
            activeVote === "dislike"
              ? {
                  backgroundColor: "var(--ink-secondary)",
                  borderColor: "var(--ink-secondary)",
                  color: "var(--bg-surface)",
                }
              : undefined
          }
        >
          <ThumbsDown size={12} />
          <span>
            {activeVote === "dislike"
              ? t("reader.detail.bar.disliked")
              : t("reader.detail.bar.dislike")}
          </span>
          <kbd
            className="kbd-hint"
            style={
              activeVote === "dislike"
                ? {
                    backgroundColor: "rgba(255,255,255,0.2)",
                    borderColor: "transparent",
                    color: "inherit",
                  }
                : undefined
            }
          >
            2
          </kbd>
        </button>

        <button
          type="button"
          aria-pressed={activeVote === "not_interested"}
          disabled={actionsDisabled || submitting}
          onClick={() => onFeedback(item, "not_interested")}
          title={t("reader.detail.bar.notInterestedTitle")}
          className="btn-base btn-secondary btn-sm"
          style={
            activeVote === "not_interested"
              ? {
                  backgroundColor: "var(--danger)",
                  borderColor: "var(--danger)",
                  color: "var(--accent-fg)",
                }
              : undefined
          }
        >
          <XCircle size={12} />
          <span>
            {activeVote === "not_interested"
              ? t("reader.detail.bar.notInterestedActive")
              : t("reader.detail.bar.notInterested")}
          </span>
          <kbd
            className="kbd-hint"
            style={
              activeVote === "not_interested"
                ? {
                    backgroundColor: "rgba(255,255,255,0.2)",
                    borderColor: "transparent",
                    color: "inherit",
                  }
                : undefined
            }
          >
            3
          </kbd>
        </button>

        <span
          className="mx-0.5 h-4 w-px shrink-0"
          style={{ backgroundColor: "var(--border-strong)" }}
          aria-hidden="true"
        />

        <div ref={disagreeBoxRef} className="relative">
          <button
            type="button"
            aria-pressed={activeVote === "disagree"}
            aria-expanded={disagreeOpen}
            disabled={actionsDisabled || submitting}
            title={t("reader.detail.bar.disagreeTitle")}
            onClick={() => {
              if (activeVote === "disagree") {
                onFeedback(item, "disagree");
              } else {
                setBlockMenuOpen(false);
                setDisagreeOpen((prev) => !prev);
              }
            }}
            className="btn-base btn-secondary btn-sm"
            style={
              activeVote === "disagree"
                ? {
                    backgroundColor: "var(--warning)",
                    borderColor: "var(--warning)",
                    color: "var(--accent-fg)",
                  }
                : undefined
            }
          >
            <span>
              {activeVote === "disagree"
                ? t("reader.detail.bar.disagreed")
                : t("reader.detail.bar.disagree")}
            </span>
            <kbd
              className="kbd-hint"
              style={
                activeVote === "disagree"
                  ? {
                      backgroundColor: "rgba(255,255,255,0.2)",
                      borderColor: "transparent",
                      color: "inherit",
                    }
                  : undefined
              }
            >
              4
            </kbd>
          </button>

          {disagreeOpen && (
            <div
              className="absolute bottom-full left-0 z-30 mb-2 w-[300px] rounded-[6px] border p-2.5 shadow-lg"
              style={{
                backgroundColor: "var(--bg-surface)",
                borderColor: "var(--border-strong)",
              }}
            >
              <div className="mb-1.5 text-[11.5px] font-medium" style={{ color: "var(--ink)" }}>
                {t("reader.detail.bar.disagreeHeading")}
              </div>
              <textarea
                value={disagreeNote}
                onChange={(e) => setDisagreeNote(e.target.value)}
                onKeyDown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                    e.preventDefault();
                    const trimmed = disagreeNote.trim();
                    setDisagreeOpen(false);
                    setDisagreeNote("");
                    onFeedback(item, "disagree", trimmed || undefined);
                  }
                }}
                autoFocus
                rows={2}
                placeholder={t("reader.detail.bar.disagreePlaceholder")}
                className="mb-2 w-full rounded-[4px] border px-2 py-1.5 text-[12px]"
                style={{
                  borderColor: "var(--border-strong)",
                  backgroundColor: "var(--bg-canvas)",
                  color: "var(--ink)",
                }}
              />
              <div className="flex justify-end gap-1.5">
                <button
                  type="button"
                  className="btn-base btn-secondary btn-sm"
                  onClick={() => setDisagreeOpen(false)}
                >
                  {t("common.cancel")}
                </button>
                <button
                  type="button"
                  className="btn-base btn-primary btn-sm"
                  onClick={() => {
                    const trimmed = disagreeNote.trim();
                    setDisagreeOpen(false);
                    setDisagreeNote("");
                    onFeedback(item, "disagree", trimmed || undefined);
                  }}
                >
                  {t("reader.detail.bar.submitDisagree")}
                </button>
              </div>
            </div>
          )}
        </div>

        {onToggleBookmark && (
          <button
            type="button"
            aria-pressed={item.bookmarked_in_app}
            disabled={actionsDisabled || submitting}
            onClick={() => onToggleBookmark(item)}
            title={t("reader.detail.bar.bookmarkTitle")}
            className="btn-base btn-secondary btn-sm"
            style={
              item.bookmarked_in_app
                ? {
                    backgroundColor: "var(--accent)",
                    borderColor: "var(--accent)",
                    color: "var(--accent-fg)",
                  }
                : undefined
            }
          >
            <Bookmark size={12} />
            <span>
              {item.bookmarked_in_app
                ? t("reader.detail.bar.bookmarked")
                : t("reader.detail.bar.bookmark")}
            </span>
            <kbd
              className="kbd-hint"
              style={
                item.bookmarked_in_app
                  ? {
                      backgroundColor: "rgba(255,255,255,0.2)",
                      borderColor: "transparent",
                      color: "inherit",
                    }
                  : undefined
              }
            >
              S
            </kbd>
          </button>
        )}

        {(canBlock || onOpenFilterLog) && (
          <div ref={blockMenuRef} className="relative">
            <button
              type="button"
              aria-expanded={blockMenuOpen}
              aria-haspopup="menu"
              aria-label={t("reader.detail.bar.moreAria")}
              title={t("reader.detail.bar.moreTitle")}
              disabled={actionsDisabled || submitting}
              onClick={() => {
                setDisagreeOpen(false);
                setBlockMenuOpen((prev) => !prev);
              }}
              className="btn-base btn-secondary btn-sm px-2"
            >
              <MoreHorizontal size={13} />
            </button>

            {blockMenuOpen && (
              <div
                role="menu"
                aria-label={t("reader.detail.bar.moreMenuAria")}
                className="absolute bottom-full left-0 z-30 mb-2 min-w-[210px] max-w-[290px] rounded-[6px] border p-1 shadow-lg"
                style={{
                  backgroundColor: "var(--bg-surface)",
                  borderColor: "var(--border-strong)",
                }}
              >
                {onOpenFilterLog && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setBlockMenuOpen(false);
                      onOpenFilterLog(item);
                    }}
                    className="flex w-full items-center justify-between gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] transition-colors hover:bg-[var(--bg-hover)]"
                    style={{ color: "var(--ink)" }}
                  >
                    <span className="flex items-center gap-2">
                      <FileSearch size={12} className="shrink-0" style={{ color: "var(--ink-secondary)" }} />
                      <span>{t("reader.detail.bar.viewFilterLog")}</span>
                    </span>
                    <kbd className="kbd-hint">I</kbd>
                  </button>
                )}
                {onOpenFilterLog && canBlock && (
                  <div className="my-1 border-t" style={{ borderColor: "var(--border)" }} />
                )}
                {canBlockSource && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setBlockMenuOpen(false);
                      onBlockSource?.(item);
                    }}
                    className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] transition-colors hover:bg-[var(--bg-hover)]"
                    style={{ color: "var(--ink)" }}
                  >
                    <Ban size={12} className="shrink-0" style={{ color: "var(--danger)" }} />
                    <span
                      className="truncate"
                      title={t("reader.detail.bar.blockSource", { label: sourceBlockLabel })}
                    >
                      {t("reader.detail.bar.blockSource", { label: sourceBlockLabel })}
                    </span>
                  </button>
                )}
                {canBlockTopics && (
                  <>
                    {canBlockSource && (
                      <div className="my-1 border-t" style={{ borderColor: "var(--border)" }} />
                    )}
                    <div className="px-2.5 py-1 text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                      {t("reader.detail.bar.blockTopic")}
                    </div>
                    {topics.map((topic) => (
                      <button
                        key={topic}
                        type="button"
                        role="menuitem"
                        onClick={() => {
                          setBlockMenuOpen(false);
                          onBlockTopic?.(item, topic);
                        }}
                        className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] transition-colors hover:bg-[var(--bg-hover)]"
                        style={{ color: "var(--ink)" }}
                      >
                        <span className="truncate" title={`#${topic}`}>#{topic}</span>
                      </button>
                    ))}
                  </>
                )}
              </div>
            )}
          </div>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-1.5">
        {onTransferToStudio && (
          <button
            type="button"
            disabled={actionsDisabled}
            onClick={() => onTransferToStudio(item)}
            title={t("reader.detail.bar.studioTitle")}
            className="btn-base btn-secondary btn-sm"
          >
            <PenTool size={12} />
            <span>{t("reader.detail.bar.studio")}</span>
            <kbd className="kbd-hint">W</kbd>
          </button>
        )}
        <button
          type="button"
          disabled={actionsDisabled}
          onClick={() => onAskPiWithFeed(item)}
          title={t("reader.detail.bar.askAiTitle")}
          className="btn-base btn-primary btn-sm"
        >
          <MessageSquarePlus size={12} />
          <span>{t("reader.detail.bar.askAi")}</span>
          <kbd
            className="kbd-hint"
            style={{
              backgroundColor: "rgba(255,255,255,0.2)",
              borderColor: "transparent",
              color: "inherit",
            }}
          >
            A
          </kbd>
        </button>
      </div>
    </div>
  );
}
