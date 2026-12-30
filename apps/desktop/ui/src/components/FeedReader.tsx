import { useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import type { NotifyFn } from "../App";
import { useI18n, type TranslationKey } from "../i18n";
import type { FeedItemDto_Serialize, VoteStateDto } from "../lib/bindings";
import {
  addBlockRule,
  getFeedItemDetail,
  hydrateItem,
  loadComments,
  openExternalPath,
  recordReadingProgress,
  removeBlockRule,
  submitFeedback,
  translateItem,
} from "../lib/ipc";
import type { FeedComment, FeedItem } from "../lib/types";
import { ignoreReaderKey } from "../lib/useListNavigation";
import { FeedDetailPane } from "./FeedDetailPane";
import {
  ReadingTracker,
  estimateReadingSecs,
  isReadingActive,
  resolveVoteAction,
  shouldShowReaderLoading,
} from "./feedRerankLogic";

interface ReaderProps<T extends Pick<FeedItem, "id" | "read_state" | "translated_title">> {
  selection?: T;
  setRows: Dispatch<SetStateAction<T[]>>;
  bookmarkPlatform?: string;
  loading: boolean;
  refreshToken: number;
  emptyText: string;
  onNotify: NotifyFn;
  onRefreshStatus?: () => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferToStudio?: (item: FeedItem) => void;
  onOpenFilterLog?: (item: FeedItem) => void;
  onNextUnread?: () => void;
  onPoolOrder?: (poolOrder: FeedItemDto_Serialize[], anchorItemId: string) => void;
  onBlocked?: () => void;
  markRead?: boolean;
  onMarkRead?: (id: string) => void;
  zenMode?: boolean;
  onToggleZenMode?: () => void;
}

const VOTE_NOTIFY_KEYS: Record<string, TranslationKey> = {
  like: "reader.pane.vote.like",
  dislike: "reader.pane.vote.dislike",
  not_interested: "reader.pane.vote.not_interested",
  disagree: "reader.pane.vote.disagree",
  clear_vote: "reader.pane.vote.clear_vote",
};

export function FeedReader<T extends Pick<FeedItem, "id" | "read_state" | "translated_title">>({
  selection,
  setRows,
  bookmarkPlatform,
  loading,
  refreshToken,
  emptyText,
  onNotify,
  onRefreshStatus,
  onAskPiWithFeed,
  onTransferToStudio,
  onOpenFilterLog,
  onNextUnread,
  onPoolOrder,
  onBlocked,
  markRead,
  onMarkRead,
  zenMode,
  onToggleZenMode,
}: ReaderProps<T>) {
  const { t } = useI18n();
  const id = selection?.id;
  const [detail, setDetail] = useState<FeedItem | null>(null);
  const [loadError, setLoadError] = useState("");
  const [retry, setRetry] = useState(0);
  const [hydratingId, setHydratingId] = useState<string | null>(null);
  const [translatingId, setTranslatingId] = useState<string | null>(null);
  const [langToggleSeq, setLangToggleSeq] = useState(0);
  const [comments, setComments] = useState<Record<string, FeedComment[]>>({});
  const [commentsId, setCommentsId] = useState<string | null>(null);
  const [pending, setPending] = useState<Set<string>>(new Set());
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const onPoolOrderRef = useRef(onPoolOrder);
  const onRefreshStatusRef = useRef(onRefreshStatus);
  const setRowsRef = useRef(setRows);
  onPoolOrderRef.current = onPoolOrder;
  onRefreshStatusRef.current = onRefreshStatus;
  setRowsRef.current = setRows;

  const submitting = !!id && pending.has(id);
  const setSubmitting = (target: string, busy: boolean) => {
    setPending((prev) => {
      const next = new Set(prev);
      if (busy) next.add(target);
      else next.delete(target);
      return next;
    });
  };
  const lastClicked = useRef<string | null>(null);
  const feedbackSeqRef = useRef(0);

  useEffect(() => {
    setLoadError("");
    if (!id) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    getFeedItemDetail({ item_id: id })
      .then((value) => {
        if (!cancelled) setDetail(value);
      })
      .catch((err) => {
        if (!cancelled) setLoadError(String(err));
      });
    return () => {
      cancelled = true;
    };
  }, [id, refreshToken, retry]);

  const item =
    selection && detail && detail.id === id
      ? { ...detail, read_state: selection.read_state, platform: bookmarkPlatform ?? detail.platform }
      : null;
  const readerBlocking = shouldShowReaderLoading({
    listLoading: loading,
    selectedId: id,
    hasLoadedItem: Boolean(item),
  });

  // 显式选中后立即上报一次点击并落盘已读状态（弱正反馈），有效阅读由专注计时与滚动进度独立判定。
  useEffect(() => {
    if (!markRead || !id) {
      lastClicked.current = null;
      return;
    }
    if (loading || lastClicked.current === id) return;
    lastClicked.current = id;
    const reqSeq = ++feedbackSeqRef.current;
    onMarkRead?.(id);
    void submitFeedback({ item_id: id, action: "click" })
      .then((res) => {
        setDetail((prev) =>
          prev?.id === id
            ? {
                ...prev,
                read_state: res.read_state,
                vote_state: res.vote_state,
                bookmarked_in_app: res.bookmarked_in_app,
                effective_read: res.effective_read,
              }
            : prev
        );
        if (reqSeq === feedbackSeqRef.current && res.pool_order && res.pool_order.length > 0) {
          onPoolOrderRef.current?.(res.pool_order, id);
        } else {
          setRowsRef.current((rows) =>
            rows.map((row) => (row.id === id ? { ...row, read_state: res.read_state } : row))
          );
        }
        onRefreshStatusRef.current?.();
      })
      .catch(() => {
        // Click telemetry failures are non-fatal; keep reading uninterrupted.
      });
  }, [id, loading, markRead, onMarkRead]);

  // 精确采集有效阅读：仅在页面可见且窗口聚焦期间累计时长，同时跟踪最大滚动进度 [0, 1]。
  useEffect(() => {
    if (!id || id !== detail?.id || readerBlocking) return;
    const rawText = detail.translated_text || detail.raw_text || "";
    const tracker = new ReadingTracker(
      estimateReadingSecs(rawText),
      Date.now(),
      isReadingActive(document.visibilityState, document.hasFocus())
    );
    let disposed = false;

    const sendProgress = (payload: ReturnType<ReadingTracker["flush"]>) => {
      if (!payload) return;
      const reqSeq = ++feedbackSeqRef.current;
      void recordReadingProgress({ item_id: id, ...payload })
        .then((res) => {
          if (!disposed) {
            setDetail((prev) =>
              prev?.id === id
                ? {
                    ...prev,
                    read_state: res.read_state,
                    vote_state: res.vote_state,
                    bookmarked_in_app: res.bookmarked_in_app,
                    effective_read: res.effective_read,
                    dwell_secs: res.dwell_secs,
                    scroll_progress: res.scroll_progress,
                  }
                : prev
            );
          }
          if (reqSeq === feedbackSeqRef.current && res.pool_order && res.pool_order.length > 0) {
            onPoolOrderRef.current?.(res.pool_order, id);
          } else if (res.effective_read) {
            setRowsRef.current((rows) =>
              rows.map((row) => (row.id === id ? { ...row, read_state: res.read_state } : row))
            );
          }
          if (res.model_updated) {
            onRefreshStatusRef.current?.();
          }
        })
        .catch(() => {
          // Reading progress telemetry is best-effort.
        });
    };

    const syncActive = () => {
      sendProgress(
        tracker.setActive(isReadingActive(document.visibilityState, document.hasFocus()), Date.now())
      );
    };

    const onScroll = () => {
      const el = scrollContainerRef.current;
      if (!el) return;
      if (!isReadingActive(document.visibilityState, document.hasFocus())) return;
      sendProgress(tracker.updateScroll(el.scrollTop, el.clientHeight, el.scrollHeight, Date.now()));
    };

    const timerId = window.setInterval(() => {
      sendProgress(
        tracker.tick(Date.now(), isReadingActive(document.visibilityState, document.hasFocus()))
      );
    }, 1000);

    document.addEventListener("visibilitychange", syncActive);
    window.addEventListener("focus", syncActive);
    window.addEventListener("blur", syncActive);
    const scroller = scrollContainerRef.current;
    scroller?.addEventListener("scroll", onScroll, { passive: true });

    return () => {
      disposed = true;
      window.clearInterval(timerId);
      document.removeEventListener("visibilitychange", syncActive);
      window.removeEventListener("focus", syncActive);
      window.removeEventListener("blur", syncActive);
      scroller?.removeEventListener("scroll", onScroll);
      sendProgress(tracker.flush(Date.now()));
    };
  }, [id, detail?.id, readerBlocking]);

  const applyFeedbackResult = (
    targetId: string,
    res: Awaited<ReturnType<typeof submitFeedback>>,
    reqSeq: number
  ) => {
    setDetail((prev) =>
      prev?.id === targetId
        ? {
            ...prev,
            read_state: res.read_state,
            vote_state: res.vote_state,
            bookmarked_in_app: res.bookmarked_in_app,
            effective_read: res.effective_read,
          }
        : prev
    );
    if (reqSeq === feedbackSeqRef.current && res.pool_order && res.pool_order.length > 0) {
      onPoolOrderRef.current?.(res.pool_order, targetId);
    } else {
      setRows((rows) =>
        rows.map((row) => (row.id === targetId ? { ...row, read_state: res.read_state } : row))
      );
    }
    onRefreshStatus?.();
  };

  const vote = async (target: FeedItem, clickedVote: VoteStateDto, note?: string) => {
    if (submitting || readerBlocking) return;
    const action = note ? clickedVote : resolveVoteAction(target.vote_state, clickedVote);
    const reqSeq = ++feedbackSeqRef.current;
    setSubmitting(target.id, true);
    try {
      const res = await submitFeedback({
        item_id: target.id,
        action,
        note: note ?? null,
      });
      applyFeedbackResult(target.id, res, reqSeq);
      const notifyKey = VOTE_NOTIFY_KEYS[action];
      onNotify(notifyKey ? t(notifyKey) : t("reader.pane.vote.updated"));
    } catch (err) {
      onNotify(t("reader.pane.vote.failed", { error: String(err) }));
    } finally {
      setSubmitting(target.id, false);
    }
  };

  const toggleBookmark = async (target: FeedItem) => {
    if (submitting || readerBlocking) return;
    const action = target.bookmarked_in_app ? "unbookmark" : "bookmark";
    const reqSeq = ++feedbackSeqRef.current;
    setSubmitting(target.id, true);
    try {
      const res = await submitFeedback({ item_id: target.id, action });
      applyFeedbackResult(target.id, res, reqSeq);
      onNotify(
        action === "bookmark" ? t("reader.pane.bookmark.added") : t("reader.pane.bookmark.removed")
      );
    } catch (err) {
      onNotify(t("reader.pane.bookmark.failed", { error: String(err) }));
    } finally {
      setSubmitting(target.id, false);
    }
  };

  const blockSource = async (target: FeedItem) => {
    const sourceId = target.source_id.trim();
    if (!sourceId || submitting || readerBlocking) return;
    const label = target.source_title || target.author || sourceId;
    setSubmitting(target.id, true);
    try {
      const rule = await addBlockRule({ kind: "source", value: sourceId, label });
      onNotify(t("reader.pane.block.sourceAdded", { label }), {
        actionLabel: t("reader.pane.block.undo"),
        onAction: () => {
          void removeBlockRule(rule.id)
            .then(() => {
              onBlocked?.();
              onRefreshStatus?.();
              onNotify(t("reader.pane.block.sourceRestored", { label }));
            })
            .catch((e) => onNotify(t("reader.pane.block.undoFailed", { error: String(e) }), true));
        },
      });
      onBlocked?.();
      onRefreshStatus?.();
    } catch (err) {
      onNotify(t("reader.pane.block.sourceFailed", { error: String(err) }), true);
    } finally {
      setSubmitting(target.id, false);
    }
  };

  const blockTopic = async (target: FeedItem, topic: string) => {
    const normalized = topic.trim();
    if (!normalized || submitting || readerBlocking) return;
    setSubmitting(target.id, true);
    try {
      const rule = await addBlockRule({ kind: "topic", value: normalized, label: normalized });
      onNotify(t("reader.pane.block.topicAdded", { topic: normalized }), {
        actionLabel: t("reader.pane.block.undo"),
        onAction: () => {
          void removeBlockRule(rule.id)
            .then(() => {
              onBlocked?.();
              onRefreshStatus?.();
              onNotify(t("reader.pane.block.topicRestored", { topic: normalized }));
            })
            .catch((e) => onNotify(t("reader.pane.block.undoFailed", { error: String(e) }), true));
        },
      });
      onBlocked?.();
      onRefreshStatus?.();
    } catch (err) {
      onNotify(t("reader.pane.block.topicFailed", { error: String(err) }), true);
    } finally {
      setSubmitting(target.id, false);
    }
  };

  const hydrate = async (pdf: boolean) => {
    if (!item || hydratingId === item.id || translatingId === item.id) return;
    const targetId = item.id;
    setHydratingId(targetId);
    try {
      const res = await hydrateItem({ item_id: targetId, parse_arxiv_pdf: pdf });
      setDetail((prev) =>
        prev?.id === targetId
          ? {
              ...prev,
              raw_text: res.full_text,
              full_text_fetched: res.full_text_fetched,
              can_translate: res.can_translate,
              translated_title: res.translated_title ?? prev.translated_title,
              translated_text:
                res.translated_text !== null
                  ? res.translated_text
                  : res.full_text !== prev.raw_text
                    ? null
                    : prev.translated_text,
            }
          : prev
      );
      if (res.translated_title) {
        setRows((rows) =>
          rows.map((row) =>
            row.id === targetId ? { ...row, translated_title: res.translated_title } : row
          )
        );
      }
      onNotify(
        res.full_text_fetched ? t("reader.pane.hydrate.done") : t("reader.pane.hydrate.none")
      );
    } catch (err) {
      onNotify(t("reader.pane.hydrate.failed", { error: String(err) }));
    } finally {
      setHydratingId((prev) => (prev === targetId ? null : prev));
    }
  };

  const translate = async () => {
    if (!item || translatingId === item.id || hydratingId === item.id) return;
    const targetId = item.id;
    setTranslatingId(targetId);
    try {
      const res = await translateItem({ item_id: targetId });
      setDetail((prev) =>
        prev?.id === targetId
          ? {
              ...prev,
              raw_text: res.full_text,
              full_text_fetched: res.full_text_fetched,
              translated_title: res.translated_title,
              translated_text: res.translated_text,
            }
          : prev
      );
      if (res.translated_title) {
        setRows((rows) =>
          rows.map((row) =>
            row.id === targetId ? { ...row, translated_title: res.translated_title } : row
          )
        );
      }
      onNotify(t("reader.pane.translate.done"));
    } catch (err) {
      onNotify(t("reader.pane.translate.failed", { error: String(err) }));
    } finally {
      setTranslatingId((prev) => (prev === targetId ? null : prev));
    }
  };

  const showComments = async () => {
    if (!item || commentsId === item.id) return;
    setCommentsId(item.id);
    try {
      const rows = await loadComments({ item_id: item.id, limit: 20 });
      setComments((prev) => ({ ...prev, [item.id]: rows }));
    } catch (err) {
      onNotify(t("reader.pane.comments.failed", { error: String(err) }));
    } finally {
      setCommentsId((prev) => (prev === item.id ? null : prev));
    }
  };

  const open = (target: string) => {
    if (!/^https?:\/\//.test(target)) return;
    void openExternalPath({ target }).catch((err) =>
      onNotify(t("reader.pane.openFailed", { error: String(err) }), true)
    );
  };

  const copyLink = (target: string) => {
    if (!target) return;
    void navigator.clipboard
      ?.writeText(target)
      .then(() => onNotify(t("reader.pane.copySuccess")))
      .catch(() => onNotify(t("reader.pane.copyFailed"), true));
  };

  useEffect(() => {
    if (!item || readerBlocking || loadError) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === " " && !e.metaKey && !e.ctrlKey && !e.altKey) {
        const t = e.target as HTMLElement | null;
        const isEditable =
          t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT|BUTTON|A)$/.test(t.tagName));
        if (!isEditable && !document.querySelector('[aria-modal="true"]')) {
          const scroller = scrollContainerRef.current;
          if (scroller) {
            e.preventDefault();
            scroller.scrollBy({
              top: (e.shiftKey ? -1 : 1) * Math.round(scroller.clientHeight * 0.78),
              behavior: "smooth",
            });
          }
          return;
        }
      }
      if (ignoreReaderKey(e) || e.repeat) return;
      switch (e.key.toLowerCase()) {
        case "1":
          void vote(item, "like");
          break;
        case "2":
          void vote(item, "dislike");
          break;
        case "3":
          void vote(item, "not_interested");
          break;
        case "4":
          void vote(item, "disagree");
          break;
        case "s":
          void toggleBookmark(item);
          break;
        case "o":
          open(item.canonical_url);
          break;
        case "c":
          if (!item.canonical_url) return;
          copyLink(item.canonical_url);
          break;
        case "z":
          if (!onToggleZenMode) return;
          onToggleZenMode();
          break;
        case "a":
          onAskPiWithFeed(item);
          break;
        case "w":
          if (!onTransferToStudio) return;
          onTransferToStudio(item);
          break;
        case "t":
          if (item.translated_text) {
            setLangToggleSeq((n) => n + 1);
          } else if (item.can_translate) {
            void translate();
          } else {
            return;
          }
          break;
        case "n":
          if (!onNextUnread) return;
          onNextUnread();
          break;
        case "i":
          if (!onOpenFilterLog) return;
          onOpenFilterLog(item);
          break;
        default:
          return;
      }
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  if (id && loadError) {
    return (
      <div className="flex min-w-0 flex-1 flex-col items-center justify-center gap-3 p-6">
        <p role="alert" className="break-all">
          {t("reader.pane.loadError", { error: loadError })}
        </p>
        <button className="btn-base btn-secondary" onClick={() => setRetry((n) => n + 1)}>
          {t("common.retry")}
        </button>
      </div>
    );
  }
  return (
    <FeedDetailPane
      item={item}
      loading={readerBlocking}
      emptyText={emptyText}
      actionsDisabled={readerBlocking}
      hydrating={hydratingId === id}
      translating={translatingId === id}
      loadingComments={commentsId === id}
      submitting={submitting}
      comments={id ? comments[id] : undefined}
      scrollContainerRef={scrollContainerRef}
      onHydrate={hydrate}
      onTranslate={() => void translate()}
      onLoadComments={showComments}
      onFeedback={vote}
      onToggleBookmark={(target) => void toggleBookmark(target)}
      onBlockSource={(target) => void blockSource(target)}
      onBlockTopic={(target, topic) => void blockTopic(target, topic)}
      onAskPiWithFeed={onAskPiWithFeed}
      onTransferToStudio={onTransferToStudio}
      onOpenFilterLog={onOpenFilterLog}
      onOpenExternal={open}
      onCopyLink={copyLink}
      zenMode={zenMode}
      onToggleZenMode={onToggleZenMode}
      langToggleSeq={langToggleSeq}
    />
  );
}
