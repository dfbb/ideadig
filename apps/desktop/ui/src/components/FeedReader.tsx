import { useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { getFeedItemDetail, hydrateItem, loadComments, openExternalPath, submitFeedback, translateItem } from "../lib/ipc";
import type { FeedComment, FeedItem, ReadState } from "../lib/types";
import { ignoreReaderKey } from "../lib/useListNavigation";
import { FeedDetailPane } from "./FeedDetailPane";

interface ReaderProps<T extends Pick<FeedItem, "id" | "read_state" | "translated_title">> {
  selection?: T;
  setRows: Dispatch<SetStateAction<T[]>>;
  bookmarkPlatform?: string;
  loading: boolean;
  refreshToken: number;
  emptyText: string;
  onNotify: (message: string) => void;
  onRefreshStatus?: () => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  markRead?: boolean;
  onMarkRead?: (id: string) => void;
}

export function FeedReader<T extends Pick<FeedItem, "id" | "read_state" | "translated_title">>({
  selection, setRows, bookmarkPlatform, loading, refreshToken, emptyText,
  onNotify, onRefreshStatus, onAskPiWithFeed, markRead, onMarkRead,
}: ReaderProps<T>) {
  const id = selection?.id;
  const [detail, setDetail] = useState<FeedItem | null>(null);
  const [loadError, setLoadError] = useState("");
  const [retry, setRetry] = useState(0);
  const [hydratingId, setHydratingId] = useState<string | null>(null);
  const [translatingId, setTranslatingId] = useState<string | null>(null);
  const [comments, setComments] = useState<Record<string, FeedComment[]>>({});
  const [commentsId, setCommentsId] = useState<string | null>(null);
  const [pending, setPending] = useState<Set<string>>(new Set());
  const submitting = !!id && pending.has(id);
  const setSubmitting = (target: string, busy: boolean) => {
    setPending((prev) => {
      const next = new Set(prev);
      if (busy) next.add(target);
      else next.delete(target);
      return next;
    });
  };
  const lastRead = useRef<string | null>(null);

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
    return () => { cancelled = true; };
  }, [id, refreshToken, retry]);

  const item = selection && detail && detail.id === id
    ? { ...detail, read_state: selection.read_state, platform: bookmarkPlatform ?? detail.platform }
    : null;

  // 详情成功显示后才标记已读，跳过快速浏览时尚未呈现的条目和外部收藏。
  useEffect(() => {
    if (!markRead || !id || id !== detail?.id || loading || submitting ||
        selection?.read_state !== "unread" || lastRead.current === id) return;
    lastRead.current = id;
    onMarkRead?.(id);
    setSubmitting(id, true);
    void submitFeedback({ item_id: id, action: "read" })
      .then((res) => {
        setRows((rows) => rows.map((row) =>
          row.id === id && row.read_state === "unread" ? { ...row, read_state: res.read_state } : row
        ));
        onRefreshStatus?.();
      })
      .catch((err) => {
        onNotify(`标记已读失败：${String(err)}`);
      })
      .finally(() => setSubmitting(id, false));
  }, [id, detail?.id, loading, markRead, submitting, selection?.read_state, setRows, onRefreshStatus, onMarkRead]);

  const vote = async (target: FeedItem, action: "agree" | "disagree" | "useless") => {
    const state: ReadState = action === "agree" ? "agreed" : action === "disagree" ? "disagreed" : "useless";
    if (submitting || loading || state === target.read_state) return;
    setSubmitting(target.id, true);
    try {
      const res = await submitFeedback({ item_id: target.id, action });
      setRows((rows) => rows.map((row) =>
        row.id === target.id ? { ...row, read_state: res.read_state } : row
      ));
      onRefreshStatus?.();
      onNotify(action === "agree" ? "已赞同" : action === "disagree" ? "已记录反对立场" : "已标记没用");
    } catch (err) {
      onNotify(`提交反馈失败：${String(err)}`);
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
      onNotify(res.full_text_fetched ? "已补全正文" : "未获取到更多正文");
    } catch (err) {
      onNotify(`正文补全失败：${String(err)}`);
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
      onNotify("已完成中文翻译");
    } catch (err) {
      onNotify(`翻译失败：${String(err)}`);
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
      onNotify(`加载评论失败：${String(err)}`);
    } finally {
      setCommentsId((prev) => prev === item.id ? null : prev);
    }
  };

  const open = (target: string) => {
    if (!/^https?:\/\//.test(target)) return;
    void openExternalPath({ target }).catch((err) => onNotify(`无法打开原文：${String(err)}`));
  };

  useEffect(() => {
    if (!item || loading || loadError) return;
    const onKey = (e: KeyboardEvent) => {
      if (ignoreReaderKey(e) || e.repeat) return;
      switch (e.key.toLowerCase()) {
        case "1": void vote(item, "agree"); break;
        case "2": void vote(item, "disagree"); break;
        case "3": void vote(item, "useless"); break;
        case "o": open(item.canonical_url); break;
        case "a": onAskPiWithFeed(item); break;
        default: return;
      }
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  if (id && loadError) {
    return (
      <div className="flex min-w-0 flex-1 flex-col items-center justify-center gap-3 p-6">
        <p role="alert" className="break-all">无法读取正文 · {loadError}</p>
        <button className="btn-base btn-secondary" onClick={() => setRetry((n) => n + 1)}>重试</button>
      </div>
    );
  }
  return (
    <FeedDetailPane
      item={item}
      loading={loading || (!!id && !item)}
      emptyText={emptyText}
      actionsDisabled={loading}
      hydrating={hydratingId === id}
      translating={translatingId === id}
      loadingComments={commentsId === id}
      submitting={submitting}
      comments={id ? comments[id] : undefined}
      onHydrate={hydrate}
      onTranslate={() => void translate()}
      onLoadComments={showComments}
      onFeedback={vote}
      onAskPiWithFeed={onAskPiWithFeed}
      onOpenExternal={open}
    />
  );
}
