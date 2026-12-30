import { useCallback, useEffect, useRef, useState } from "react";
import type { NotifyFn } from "../App";
import { useI18n, type TranslationKey } from "../i18n";
import { openExternalPath } from "../lib/ipc";
import type { ReadingFlowSession, ReadingFlowSnapshot } from "../lib/readingFlowSession";
import type { FeedItem, VoteStateDto } from "../lib/types";
import { ignoreReaderKey } from "../lib/useListNavigation";
import { FeedDetailPane } from "./FeedDetailPane";
import { shouldShowReaderLoading } from "./feedRerankLogic";

interface ReaderProps<T extends Pick<FeedItem, "id" | "read_state" | "translated_title">> {
  selection?: T;
  session: ReadingFlowSession;
  snapshot: ReadingFlowSnapshot;
  bookmarkPlatform?: string;
  loading: boolean;
  emptyText: string;
  onNotify: NotifyFn;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferToStudio?: (item: FeedItem) => void;
  onOpenFilterLog?: (item: FeedItem) => void;
  onNextUnread?: () => void;
  markRead?: boolean;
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
  session,
  snapshot,
  bookmarkPlatform,
  loading,
  emptyText,
  onNotify,
  onAskPiWithFeed,
  onTransferToStudio,
  onOpenFilterLog,
  onNextUnread,
  markRead,
  zenMode,
  onToggleZenMode,
}: ReaderProps<T>) {
  const { t } = useI18n();
  const id = selection?.id;
  const [langToggleSeq, setLangToggleSeq] = useState(0);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const targetId = id ?? null;
    const shouldMarkRead = Boolean(markRead);
    if (
      snapshot.selectedId !== targetId ||
      (shouldMarkRead && targetId !== null && snapshot.explicitSelectedId !== targetId)
    ) {
      void session.selectItem(targetId, { markRead: shouldMarkRead });
    }
  }, [session, id, markRead, snapshot.selectedId, snapshot.explicitSelectedId]);

  const item =
    selection && snapshot.detail && snapshot.detail.id === id
      ? bookmarkPlatform
        ? { ...snapshot.detail, platform: bookmarkPlatform }
        : snapshot.detail
      : null;
  const submitting = Boolean(id && snapshot.pendingItemIds.has(id));
  const readerBlocking = shouldShowReaderLoading({
    listLoading: loading,
    selectedId: id,
    hasLoadedItem: Boolean(item),
  });

  // Drive session-owned ReadingTracker (有效阅读) while an article is loaded and visible.
  useEffect(() => {
    if (!id || id !== snapshot.detail?.id || readerBlocking) return;
    const syncActive = () => session.onVisibilityOrFocusChange();
    const onScroll = () => {
      const el = scrollContainerRef.current;
      if (!el) return;
      session.onScroll(el.scrollTop, el.clientHeight, el.scrollHeight);
    };
    const timerId = window.setInterval(() => session.tick(), 1000);
    document.addEventListener("visibilitychange", syncActive);
    window.addEventListener("focus", syncActive);
    window.addEventListener("blur", syncActive);
    const scroller = scrollContainerRef.current;
    scroller?.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      window.clearInterval(timerId);
      document.removeEventListener("visibilitychange", syncActive);
      window.removeEventListener("focus", syncActive);
      window.removeEventListener("blur", syncActive);
      scroller?.removeEventListener("scroll", onScroll);
    };
  }, [session, id, snapshot.detail?.id, readerBlocking]);

  const vote = useCallback(
    async (target: FeedItem, clickedVote: VoteStateDto, note?: string) => {
      if (submitting || readerBlocking) return;
      const result = await session.submitVote(target.id, clickedVote, note);
      if (!result) return;
      if (result.ok) {
        const notifyKey = VOTE_NOTIFY_KEYS[result.value.action];
        onNotify(notifyKey ? t(notifyKey) : t("reader.pane.vote.updated"));
      } else {
        onNotify(t("reader.pane.vote.failed", { error: result.error }));
      }
    },
    [session, submitting, readerBlocking, onNotify, t]
  );

  const toggleBookmark = useCallback(
    async (target: FeedItem) => {
      if (submitting || readerBlocking) return;
      const result = await session.toggleBookmark(target.id);
      if (!result) return;
      if (result.ok) {
        onNotify(
          result.value.action === "bookmark"
            ? t("reader.pane.bookmark.added")
            : t("reader.pane.bookmark.removed")
        );
      } else {
        onNotify(t("reader.pane.bookmark.failed", { error: result.error }));
      }
    },
    [session, submitting, readerBlocking, onNotify, t]
  );

  const blockSource = useCallback(
    async (target: FeedItem) => {
      if (submitting || readerBlocking) return;
      const result = await session.blockSource(target.id);
      if (!result) return;
      if (result.ok) {
        const { label, undo } = result.value;
        onNotify(t("reader.pane.block.sourceAdded", { label }), {
          actionLabel: t("reader.pane.block.undo"),
          onAction: () => {
            void undo().then((undoRes) => {
              if (undoRes.ok) {
                onNotify(t("reader.pane.block.sourceRestored", { label }));
              } else {
                onNotify(t("reader.pane.block.undoFailed", { error: undoRes.error }), true);
              }
            });
          },
        });
      } else {
        onNotify(t("reader.pane.block.sourceFailed", { error: result.error }), true);
      }
    },
    [session, submitting, readerBlocking, onNotify, t]
  );

  const blockTopic = useCallback(
    async (target: FeedItem, topic: string) => {
      if (submitting || readerBlocking) return;
      const result = await session.blockTopic(target.id, topic);
      if (!result) return;
      if (result.ok) {
        const { label, undo } = result.value;
        onNotify(t("reader.pane.block.topicAdded", { topic: label }), {
          actionLabel: t("reader.pane.block.undo"),
          onAction: () => {
            void undo().then((undoRes) => {
              if (undoRes.ok) {
                onNotify(t("reader.pane.block.topicRestored", { topic: label }));
              } else {
                onNotify(t("reader.pane.block.undoFailed", { error: undoRes.error }), true);
              }
            });
          },
        });
      } else {
        onNotify(t("reader.pane.block.topicFailed", { error: result.error }), true);
      }
    },
    [session, submitting, readerBlocking, onNotify, t]
  );

  const hydrate = useCallback(
    async (pdf: boolean) => {
      if (!item) return;
      const result = await session.hydrate(item.id, pdf);
      if (!result) return;
      if (result.ok) {
        onNotify(
          result.value.full_text_fetched
            ? t("reader.pane.hydrate.done")
            : t("reader.pane.hydrate.none")
        );
      } else {
        onNotify(t("reader.pane.hydrate.failed", { error: result.error }));
      }
    },
    [session, item, onNotify, t]
  );

  const translate = useCallback(async () => {
    if (!item) return;
    const result = await session.translate(item.id);
    if (!result) return;
    if (result.ok) {
      onNotify(t("reader.pane.translate.done"));
    } else {
      onNotify(t("reader.pane.translate.failed", { error: result.error }));
    }
  }, [session, item, onNotify, t]);

  const showComments = useCallback(async () => {
    if (!item) return;
    const result = await session.loadComments(item.id);
    if (result && !result.ok) {
      onNotify(t("reader.pane.comments.failed", { error: result.error }));
    }
  }, [session, item, onNotify, t]);

  const open = useCallback(
    (target: string) => {
      if (!/^https?:\/\//.test(target)) return;
      void openExternalPath({ target }).catch((err) =>
        onNotify(t("reader.pane.openFailed", { error: String(err) }), true)
      );
    },
    [onNotify, t]
  );

  const copyLink = useCallback(
    (target: string) => {
      if (!target) return;
      void navigator.clipboard
        ?.writeText(target)
        .then(() => onNotify(t("reader.pane.copySuccess")))
        .catch(() => onNotify(t("reader.pane.copyFailed"), true));
    },
    [onNotify, t]
  );

  const keyStateRef = useRef({
    item,
    vote,
    toggleBookmark,
    translate,
    open,
    copyLink,
    onToggleZenMode,
    onAskPiWithFeed,
    onTransferToStudio,
    onNextUnread,
    onOpenFilterLog,
  });
  keyStateRef.current = {
    item,
    vote,
    toggleBookmark,
    translate,
    open,
    copyLink,
    onToggleZenMode,
    onAskPiWithFeed,
    onTransferToStudio,
    onNextUnread,
    onOpenFilterLog,
  };

  const hasInteractiveItem = Boolean(item && !readerBlocking && !snapshot.detailError);

  useEffect(() => {
    if (!hasInteractiveItem) return;
    const onKey = (e: KeyboardEvent) => {
      const cur = keyStateRef.current;
      const activeItem = cur.item;
      if (!activeItem) return;
      if (e.key === " " && !e.metaKey && !e.ctrlKey && !e.altKey) {
        const targetEl = e.target as HTMLElement | null;
        const isEditable =
          targetEl &&
          (targetEl.isContentEditable ||
            /^(INPUT|TEXTAREA|SELECT|BUTTON|A)$/.test(targetEl.tagName));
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
          void cur.vote(activeItem, "like");
          break;
        case "2":
          void cur.vote(activeItem, "dislike");
          break;
        case "3":
          void cur.vote(activeItem, "not_interested");
          break;
        case "4":
          void cur.vote(activeItem, "disagree");
          break;
        case "s":
          void cur.toggleBookmark(activeItem);
          break;
        case "o":
          cur.open(activeItem.canonical_url);
          break;
        case "c":
          if (!activeItem.canonical_url) return;
          cur.copyLink(activeItem.canonical_url);
          break;
        case "z":
          if (!cur.onToggleZenMode) return;
          cur.onToggleZenMode();
          break;
        case "a":
          cur.onAskPiWithFeed(activeItem);
          break;
        case "w":
          if (!cur.onTransferToStudio) return;
          cur.onTransferToStudio(activeItem);
          break;
        case "t":
          if (activeItem.translated_text) {
            setLangToggleSeq((n) => n + 1);
          } else if (activeItem.can_translate) {
            void cur.translate();
          } else {
            return;
          }
          break;
        case "n":
          if (!cur.onNextUnread) return;
          cur.onNextUnread();
          break;
        case "i":
          if (!cur.onOpenFilterLog) return;
          cur.onOpenFilterLog(activeItem);
          break;
        default:
          return;
      }
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [hasInteractiveItem]);

  if (id && snapshot.detailError) {
    return (
      <div className="flex min-w-0 flex-1 flex-col items-center justify-center gap-3 p-6">
        <p role="alert" className="break-all">
          {t("reader.pane.loadError", { error: snapshot.detailError })}
        </p>
        <button className="btn-base btn-secondary" onClick={() => void session.reloadDetail()}>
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
      hydrating={snapshot.hydratingId === id}
      translating={snapshot.translatingId === id}
      loadingComments={snapshot.loadingCommentsId === id}
      submitting={submitting}
      comments={id ? snapshot.commentsByItemId[id] : undefined}
      scrollContainerRef={scrollContainerRef}
      onHydrate={(pdf) => void hydrate(pdf)}
      onTranslate={() => void translate()}
      onLoadComments={() => void showComments()}
      onFeedback={(target, action, note) => void vote(target, action, note)}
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
