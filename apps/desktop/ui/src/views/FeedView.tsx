import { lazy, memo, Suspense, useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { X } from "lucide-react";
import type { NotifyFn } from "../App";
import { DailyList } from "../components/DailyList";
import { isAllUnreadRecommendedScope, type RecommendedScope } from "../components/feedListLogic";
import { SearchField } from "../components/SearchField";
import { useI18n, type TranslationKey } from "../i18n";
import {
  addBlockRule,
  getFeedItemDetail,
  getTodayLocalDate,
  hydrateItem,
  listFeed,
  loadComments,
  recordFeedExposure,
  recordReadingProgress,
  removeBlockRule,
  shiftLocalDate,
  submitFeedback,
  translateItem,
} from "../lib/ipc";
import { createReadingFlowSession, type ReadingFlowPorts } from "../lib/readingFlowSession";
import type {
  AppStatus,
  FeedFocusRequest,
  FeedItem,
  FeedTabFilter,
  WidgetOpenItemEvent,
} from "../lib/types";
import type { SettingsSection } from "./settings/settingsState";

function createBrowserReadingFlowPorts(): ReadingFlowPorts {
  return {
    listFeed,
    getFeedItemDetail,
    submitFeedback,
    recordReadingProgress,
    recordFeedExposure,
    hydrateItem,
    translateItem,
    loadComments,
    addBlockRule,
    removeBlockRule,
    now: () => Date.now(),
    getTodayLocalDate,
    shiftLocalDate,
    isPageActive: () =>
      typeof document !== "undefined" &&
      document.visibilityState === "visible" &&
      document.hasFocus(),
  };
}

const BookmarksPanel = lazy(() => import("../components/BookmarksPanel").then((m) => ({ default: m.BookmarksPanel })));
const RssDirectoryPanel = lazy(() => import("../components/RssDirectoryPanel").then((m) => ({ default: m.RssDirectoryPanel })));

interface FeedViewProps {
  isActive?: boolean;
  feedDate: string;
  onChangeFeedDate?: (nextDate: string) => void;
  status?: AppStatus | null;
  focusRequest?: FeedFocusRequest | null;
  onConsumeFocusRequest?: (seq: number) => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferFeedToStudio?: (item: FeedItem) => void;
  onTriggerSync?: () => void;
  onJumpSettings?: (section: SettingsSection) => void;
  onNotify: NotifyFn;
  onRefreshStatus?: () => void;
  refreshToken: number;
}

const DAILY_FEED_TABS: Array<{
  id: Exclude<FeedTabFilter, "unread" | "high_gain">;
  labelKey: TranslationKey;
}> = [
  { id: "recommended", labelKey: "feed.tab.recommended" },
  { id: "all", labelKey: "feed.tab.allRss" },
  { id: "active_search", labelKey: "shell.translationTier.active_search" },
  { id: "bookmarks", labelKey: "feed.toolbar.bookmarks" },
];

const AUTO_FALLBACK_DATE_TOKEN = "__IDEADIG_FALLBACK_DATE__";

function resolveFocusTab(currentTab: FeedTabFilter, req: WidgetOpenItemEvent): FeedTabFilter {
  if (req.target_tab === "recommended") {
    const isRss = req.platform.toLowerCase() === "rss";
    if (currentTab === "all" && isRss) return "all";
    if (currentTab === "active_search" && !isRss) return "active_search";
    return "recommended";
  }
  return req.target_tab;
}

export const FeedView = memo(function FeedView({
  isActive = true,
  feedDate,
  onChangeFeedDate,
  status = null,
  focusRequest = null,
  onConsumeFocusRequest,
  onAskPiWithFeed,
  onTransferFeedToStudio,
  onTriggerSync,
  onJumpSettings,
  onNotify,
  onRefreshStatus,
  refreshToken,
}: FeedViewProps) {
  const { t } = useI18n();
  const [tab, setTab] = useState<FeedTabFilter>("recommended");
  const [recScope, setRecScope] = useState<RecommendedScope>("today");
  const [query, setQuery] = useState("");
  const [searchResetKey, setSearchResetKey] = useState(0);
  const [autoFallbackNotice, setAutoFallbackNotice] = useState<{
    fromDate: string;
    toDate: string;
  } | null>(null);
  const appliedFocusSeqRef = useRef(0);
  const prevFeedDateRef = useRef(feedDate);
  const isAllUnreadScope = isAllUnreadRecommendedScope(tab, recScope);
  const [session] = useState(() => createReadingFlowSession(createBrowserReadingFlowPorts()));
  const snapshot = useSyncExternalStore(session.subscribe, session.getSnapshot);

  useEffect(() => () => session.dispose(), [session]);

  useEffect(() => {
    if (prevFeedDateRef.current !== feedDate) {
      prevFeedDateRef.current = feedDate;
      setRecScope("today");
    }
  }, [feedDate]);

  useEffect(() => {
    if (autoFallbackNotice && feedDate !== autoFallbackNotice.toDate) {
      setAutoFallbackNotice(null);
    }
  }, [feedDate, autoFallbackNotice]);

  useEffect(() => {
    if (!focusRequest || appliedFocusSeqRef.current === focusRequest.seq) return;
    appliedFocusSeqRef.current = focusRequest.seq;
    const nextTab = resolveFocusTab(tab, focusRequest);
    if (nextTab !== tab) {
      setTab(nextTab);
    }
    if (focusRequest.feed_date) {
      setRecScope("today");
    }
    if (query) {
      setQuery("");
      setSearchResetKey((n) => n + 1);
    }
  }, [focusRequest, tab, query]);

  const handleAutoFallback = useCallback(
    (fromDate: string, toDate: string) => {
      setAutoFallbackNotice({ fromDate, toDate });
      onChangeFeedDate?.(toDate);
    },
    [onChangeFeedDate]
  );

  useEffect(() => {
    session.setCallbacks({
      onRefreshStatus,
      onAutoFallback: handleAutoFallback,
      onConsumeFocusRequest,
    });
  }, [session, onRefreshStatus, handleAutoFallback, onConsumeFocusRequest]);

  const desiredTab = focusRequest ? resolveFocusTab(tab, focusRequest) : tab;
  const childFocusRequest =
    focusRequest &&
    tab === desiredTab &&
    query === "" &&
    (!focusRequest.feed_date || feedDate === focusRequest.feed_date)
      ? focusRequest
      : null;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Filter toolbar */}
      <div
        role="toolbar"
        aria-label={t("feed.toolbar.ariaLabel")}
        className="chrome flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-4 py-2"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border)",
        }}
      >
        <div className="flex items-center gap-2">
          <div className="segmented" role="tablist" aria-label={t("feed.toolbar.tablistAria")}>
            {DAILY_FEED_TABS.map((tabItem) => (
              <button
                key={tabItem.id}
                type="button"
                role="tab"
                aria-selected={tab === tabItem.id}
                onClick={() => setTab(tabItem.id)}
                className="segmented-item"
              >
                {t(tabItem.labelKey)}
              </button>
            ))}
          </div>
        </div>

        <div className="w-[232px]">
          <SearchField
            key={searchResetKey}
            label={
              tab === "bookmarks"
                ? t("feed.search.bookmarks")
                : tab === "all"
                  ? t("feed.search.allRss")
                  : tab === "active_search"
                    ? t("feed.search.activeSearch")
                    : t("feed.search.default")
            }
            onSearch={setQuery}
          />
        </div>
      </div>

      {autoFallbackNotice && tab === "recommended" && !isAllUnreadScope && (() => {
        const parts = t("feed.autoFallback.notice", {
          fromDate: autoFallbackNotice.fromDate,
          toDate: AUTO_FALLBACK_DATE_TOKEN,
        }).split(AUTO_FALLBACK_DATE_TOKEN);
        return (
        <div
          className="chrome flex shrink-0 items-center justify-between gap-2 border-b px-4 py-1 text-[11.5px]"
          style={{
            backgroundColor: "var(--accent-soft)",
            borderColor: "var(--border)",
            color: "var(--ink-secondary)",
          }}
        >
          <span className="truncate">
            {parts[0]}
            <strong className="tabular-nums" style={{ color: "var(--ink)" }}>
              {autoFallbackNotice.toDate}
            </strong>
            {parts.slice(1).join(autoFallbackNotice.toDate)}
          </span>
          <button
            type="button"
            onClick={() => setAutoFallbackNotice(null)}
            className="btn-base btn-ghost btn-sm px-1"
            aria-label={t("common.dismiss")}
          >
            <X size={12} />
          </button>
        </div>
        );
      })()}

      {/* Main content */}
      <Suspense fallback={<div role="status" className="p-4">{t("feed.openingDirectory")}</div>}>
        {tab === "bookmarks" ? (
          <BookmarksPanel
            session={session}
            snapshot={snapshot}
            query={query}
            refreshToken={refreshToken}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            onAskPiWithFeed={onAskPiWithFeed}
            onTransferToStudio={onTransferFeedToStudio}
            onNotify={onNotify}
          />
        ) : tab === "all" ? (
          <RssDirectoryPanel
            key={feedDate}
            session={session}
            snapshot={snapshot}
            feedDate={feedDate}
            dataDir={status?.data_dir}
            query={query}
            refreshToken={refreshToken}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            onAskPiWithFeed={onAskPiWithFeed}
            onTransferToStudio={onTransferFeedToStudio}
            onNotify={onNotify}
          />
        ) : (
          <DailyList
            session={session}
            snapshot={snapshot}
            isActive={isActive}
            feedDate={feedDate}
            onChangeFeedDate={onChangeFeedDate}
            status={status}
            tab={tab}
            recScope={recScope}
            onChangeRecScope={setRecScope}
            query={query}
            onSwitchTab={setTab}
            focusRequest={childFocusRequest}
            refreshToken={refreshToken}
            onAskPiWithFeed={onAskPiWithFeed}
            onTransferFeedToStudio={onTransferFeedToStudio}
            onTriggerSync={onTriggerSync}
            onJumpSettings={onJumpSettings}
            onNotify={onNotify}
          />
        )}
      </Suspense>
    </div>
  );
});
