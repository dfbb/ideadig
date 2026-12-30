import { type Dispatch, type MouseEvent, type RefObject, type SetStateAction, useCallback, useEffect, useRef, useState } from "react";
import type { TranslateFn } from "../../i18n";
import {
  cancelCollectionTask,
  checkChromeBridge,
  checkDitingUpdate,
  clearFetchedActiveSearch,
  clearFetchedFeed,
  clearGeneratedProfileAndWiki,
  getSettings,
  importOpml,
  listJobRuns,
  pauseContentTranslation,
  runColdStart,
  syncSocialBookmarks,
  triggerContentTranslation,
  triggerPlatformLogin,
} from "../../lib/ipc";
import type {
  AppStatus,
  ChromeBridgeDiagnostics,
  CollectionTaskKind,
  ContentTranslationStatus,
  JobRunRecord,
  SettingsConfig,
} from "../../lib/types";
import type { PendingResetAction } from "./CollectionScheduleSubview";
import {
  type CollectionTab,
  selectLatestTranslationStatus,
  type SettingsSubviewId,
} from "./settingsState";

export interface UseCollectionOrchestratorOptions {
  isActive: boolean;
  subview: SettingsSubviewId;
  collectionTab: CollectionTab;
  settings: SettingsConfig | null;
  setSettings: Dispatch<SetStateAction<SettingsConfig | null>>;
  status: AppStatus | null;
  syncing: boolean;
  activeSearchRunning: boolean;
  bookmarkSyncRunning: boolean;
  liveTranslation: ContentTranslationStatus | null;
  switchingDir: boolean;
  tRef: RefObject<TranslateFn>;
  onNotify: (msg: string) => void;
  onBridgeStatusChange?: (connected: boolean) => void;
  onSettingsSaved?: () => void;
  onFetchedFeedCleared?: () => void;
  onProfileWikiCleared?: () => void;
  onTriggerBookmarkSync?: (resetExisting?: boolean) => Promise<void> | void;
}

export function useCollectionOrchestrator({
  isActive,
  subview,
  collectionTab,
  settings,
  setSettings,
  status,
  syncing,
  activeSearchRunning,
  bookmarkSyncRunning,
  liveTranslation,
  switchingDir,
  tRef,
  onNotify,
  onBridgeStatusChange,
  onSettingsSaved,
  onFetchedFeedCleared,
  onProfileWikiCleared,
  onTriggerBookmarkSync,
}: UseCollectionOrchestratorOptions) {
  const [chromeDiag, setChromeDiag] = useState<ChromeBridgeDiagnostics | null>(null);
  const [jobRuns, setJobRuns] = useState<JobRunRecord[]>([]);
  const [loadingJobs, setLoadingJobs] = useState(false);
  const [jobsLoaded, setJobsLoaded] = useState(false);
  const [checkingChrome, setCheckingChrome] = useState(false);
  const [checkingDitingUpdate, setCheckingDitingUpdate] = useState(false);
  const [coldStarting, setColdStarting] = useState(false);
  const [startingBookmarkSync, setStartingBookmarkSync] = useState(false);
  const [clearingFetched, setClearingFetched] = useState(false);
  const [clearingActiveSearch, setClearingActiveSearch] = useState(false);
  const [clearingProfileWiki, setClearingProfileWiki] = useState(false);
  const [cancellingTask, setCancellingTask] = useState<CollectionTaskKind | null>(null);
  const [pendingResetAction, setPendingResetAction] = useState<PendingResetAction | null>(null);
  const [translationActionPending, setTranslationActionPending] = useState(false);
  const [translationIdleHint, setTranslationIdleHint] = useState(false);
  const translationIdleTimerRef = useRef<number | null>(null);
  const chromeCheckSeq = useRef(0);

  useEffect(() => {
    return () => {
      if (translationIdleTimerRef.current !== null) {
        window.clearTimeout(translationIdleTimerRef.current);
      }
    };
  }, []);

  const translationStatus = selectLatestTranslationStatus(
    status?.content_translation ?? null,
    liveTranslation
  );

  const isInterestRunning = coldStarting || Boolean(status?.interest_gen_running);
  const isRssSyncing = syncing || Boolean(status?.syncing);
  const isActiveSearching = activeSearchRunning || Boolean(status?.active_search_running);
  const syncingBookmarks =
    startingBookmarkSync || bookmarkSyncRunning || Boolean(status?.bookmark_sync_running);
  const anyCollectionRunning = Boolean(
    isInterestRunning || isRssSyncing || isActiveSearching || syncingBookmarks || switchingDir
  );

  const runChromeCheck = useCallback(async () => {
    const seq = ++chromeCheckSeq.current;
    setCheckingChrome(true);
    try {
      const diag = await checkChromeBridge();
      if (seq !== chromeCheckSeq.current) return;
      setChromeDiag(diag);
      onBridgeStatusChange?.(diag.connected);
    } catch (err) {
      if (seq === chromeCheckSeq.current) {
        onNotify(tRef.current("settingsCore.notify.checkChromeFailed", { error: String(err) }));
      }
    } finally {
      if (seq === chromeCheckSeq.current) setCheckingChrome(false);
    }
  }, [onBridgeStatusChange, onNotify, tRef]);

  useEffect(() => {
    if (!isActive || subview !== "collection" || collectionTab !== "sources") return;
    void runChromeCheck();
    return () => {
      ++chromeCheckSeq.current;
    };
  }, [isActive, subview, collectionTab, runChromeCheck]);

  useEffect(() => {
    if (subview !== "collection" || collectionTab !== "schedule" || jobsLoaded) return;
    let cancelled = false;
    setLoadingJobs(true);
    listJobRuns(25)
      .then((runs) => {
        if (!cancelled) {
          setJobRuns(runs);
          setJobsLoaded(true);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          onNotify(tRef.current("settingsCore.notify.loadJobsFailed", { error: String(err) }));
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingJobs(false);
      });
    return () => {
      cancelled = true;
    };
  }, [subview, collectionTab, jobsLoaded, onNotify, tRef]);

  const handleOpmlFile = async (file: File) => {
    try {
      const xml = await file.text();
      const res = await importOpml({ opml_xml: xml });
      const fresh = await getSettings();
      setSettings((prev) => (prev ? { ...prev, rss_feeds: fresh.rss_feeds } : fresh));
      onNotify(
        tRef.current("settingsCore.notify.opmlImported", {
          imported: res.imported_count,
          total: res.total_feeds,
        })
      );
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.opmlImportFailed", { error: String(err) }));
    }
  };

  const handleCheckDitingUpdate = async () => {
    if (checkingDitingUpdate) return;
    setCheckingDitingUpdate(true);
    try {
      const res = await checkDitingUpdate({ apply: true });
      onNotify(res.message);
      await runChromeCheck();
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.ditingUpdateFailed", { error: String(err) }));
    } finally {
      setCheckingDitingUpdate(false);
    }
  };

  const handleRefreshJobs = async () => {
    setLoadingJobs(true);
    try {
      setJobRuns(await listJobRuns(25));
      setJobsLoaded(true);
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.refreshJobsFailed", { error: String(err) }));
    } finally {
      setLoadingJobs(false);
    }
  };

  const handlePlatformLogin = async (platform: string) => {
    try {
      const res = await triggerPlatformLogin({ platform });
      onNotify(res.message);
      const diag = await checkChromeBridge();
      setChromeDiag(diag);
      onBridgeStatusChange?.(diag.connected);
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.platformLoginFailed", { error: String(err) }));
    }
  };

  const handleCancelTask = async (task: CollectionTaskKind) => {
    if (cancellingTask === task) return;
    setCancellingTask(task);
    try {
      const res = await cancelCollectionTask({ task });
      onNotify(res.message);
      onSettingsSaved?.();
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.cancelTaskFailed", { error: String(err) }));
    } finally {
      setCancellingTask((prev) => (prev === task ? null : prev));
    }
  };

  const handleColdStart = async (resetExisting = false) => {
    if (!settings || coldStarting) return;
    setColdStarting(true);
    try {
      const res = await runColdStart({
        corpus_dirs: settings.corpus_dirs,
        include_bookmarks: true,
        bookmark_platforms: settings.bookmark_platforms
          .filter((p) => p.enabled)
          .map((p) => p.platform),
        max_bookmarks_per_platform: Math.min(500, settings.max_bookmarks_per_platform),
        reset_existing: resetExisting,
      });
      onNotify(
        tRef.current(
          resetExisting
            ? "settingsCore.notify.coldStartResetDone"
            : "settingsCore.notify.coldStartDone",
          {
            docs: res.ingested_docs,
            bookmarks: res.bookmark_items,
            wikiPages: res.wiki_pages_created,
          }
        )
      );
      const [runs, freshSettings] = await Promise.all([
        listJobRuns(25),
        getSettings().catch(() => null),
      ]);
      setJobRuns(runs);
      if (freshSettings) {
        setSettings((prev) =>
          prev
            ? {
                ...prev,
                bookmark_platform_stats: freshSettings.bookmark_platform_stats,
                corpus_dirs: freshSettings.corpus_dirs,
              }
            : freshSettings
        );
      }
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.coldStartFailed", { error: String(err) }));
    } finally {
      setColdStarting(false);
    }
  };

  const handleSyncBookmarks = async (resetExisting = false) => {
    if (syncingBookmarks) return;
    setStartingBookmarkSync(true);
    try {
      if (onTriggerBookmarkSync) {
        await onTriggerBookmarkSync(resetExisting);
      } else {
        const res = await syncSocialBookmarks(resetExisting ? { reset_existing: true } : undefined);
        onNotify(res.message);
      }
    } catch (err) {
      onNotify(tRef.current("app.bookmarkSyncStartFailed", { error: String(err) }));
    } finally {
      setStartingBookmarkSync(false);
    }
  };

  const handleTriggerTranslation = useCallback(async () => {
    if (translationActionPending || translationStatus?.phase === "running" || switchingDir) {
      return;
    }
    setTranslationActionPending(true);
    try {
      const res = await triggerContentTranslation();
      onNotify(res.message);
      if (translationIdleTimerRef.current !== null) {
        window.clearTimeout(translationIdleTimerRef.current);
        translationIdleTimerRef.current = null;
      }
      if (res.pending === 0) {
        setTranslationIdleHint(true);
        translationIdleTimerRef.current = window.setTimeout(() => {
          setTranslationIdleHint(false);
          translationIdleTimerRef.current = null;
        }, 3000);
      } else {
        setTranslationIdleHint(false);
      }
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.translationStartFailed", { error: String(err) }));
    } finally {
      setTranslationActionPending(false);
    }
  }, [translationActionPending, translationStatus?.phase, switchingDir, onNotify, tRef]);

  const handlePauseTranslation = useCallback(async () => {
    if (translationActionPending) return;
    setTranslationActionPending(true);
    try {
      const res = await pauseContentTranslation();
      onNotify(res.message);
    } catch (err) {
      onNotify(tRef.current("settingsCore.notify.translationPauseFailed", { error: String(err) }));
    } finally {
      setTranslationActionPending(false);
    }
  }, [translationActionPending, onNotify, tRef]);

  const openResetIfIdle = (e: MouseEvent<HTMLButtonElement>, action: PendingResetAction) => {
    e.preventDefault();
    e.stopPropagation();
    if (
      syncingBookmarks ||
      coldStarting ||
      isRssSyncing ||
      isActiveSearching ||
      status?.interest_gen_running
    ) {
      return;
    }
    setPendingResetAction(action);
  };

  const handleConfirmResetAction = async () => {
    const action = pendingResetAction;
    if (!action) return;
    setPendingResetAction(null);
    if (action === "bookmarks") {
      await handleSyncBookmarks(true);
    } else if (action === "fetched_feed") {
      if (clearingFetched || isRssSyncing || switchingDir) return;
      setClearingFetched(true);
      try {
        const res = await clearFetchedFeed();
        setSettings((prev) =>
          prev
            ? {
                ...prev,
                rss_feeds: prev.rss_feeds.map((f) => ({
                  ...f,
                  last_sync_at: null,
                  last_error: null,
                })),
              }
            : prev
        );
        onFetchedFeedCleared?.();
        onNotify(
          tRef.current("settingsCore.notify.rssCleared", {
            items: res.deleted_items,
            sources: res.reset_rss_sources,
          })
        );
      } catch (err) {
        onNotify(tRef.current("settingsCore.notify.rssClearFailed", { error: String(err) }));
      } finally {
        setClearingFetched(false);
      }
    } else if (action === "fetched_active_search") {
      if (clearingActiveSearch || isActiveSearching || switchingDir) return;
      setClearingActiveSearch(true);
      try {
        const res = await clearFetchedActiveSearch();
        onFetchedFeedCleared?.();
        onNotify(
          tRef.current("settingsCore.notify.activeSearchCleared", { items: res.deleted_items })
        );
      } catch (err) {
        onNotify(
          tRef.current("settingsCore.notify.activeSearchClearFailed", { error: String(err) })
        );
      } finally {
        setClearingActiveSearch(false);
      }
    } else if (action === "clear_profile_wiki") {
      if (clearingProfileWiki || anyCollectionRunning) return;
      setClearingProfileWiki(true);
      try {
        const res = await clearGeneratedProfileAndWiki();
        if (onProfileWikiCleared) onProfileWikiCleared();
        else onFetchedFeedCleared?.();
        onNotify(
          tRef.current("settingsCore.notify.profileWikiCleared", {
            docs: res.cleared_watched_docs,
            keywords: res.preserved_custom_keywords,
          })
        );
      } catch (err) {
        onNotify(tRef.current("settingsCore.notify.clearFailed", { error: String(err) }));
      } finally {
        setClearingProfileWiki(false);
      }
    } else {
      await handleColdStart(true);
    }
  };

  return {
    chromeDiag,
    jobRuns,
    setJobRuns,
    loadingJobs,
    setJobsLoaded,
    checkingChrome,
    checkingDitingUpdate,
    coldStarting,
    clearingFetched,
    clearingActiveSearch,
    clearingProfileWiki,
    cancellingTask,
    pendingResetAction,
    setPendingResetAction,
    translationActionPending,
    translationIdleHint,
    translationStatus,
    isInterestRunning,
    isRssSyncing,
    isActiveSearching,
    syncingBookmarks,
    anyCollectionRunning,
    runChromeCheck,
    handleOpmlFile,
    handleCheckDitingUpdate,
    handleRefreshJobs,
    handlePlatformLogin,
    handleCancelTask,
    handleColdStart,
    handleSyncBookmarks,
    handleTriggerTranslation,
    handlePauseTranslation,
    openResetIfIdle,
    handleConfirmResetAction,
  };
}
