import { type MouseEvent, useMemo } from "react";
import { Play, RefreshCw, Search, Trash2 } from "lucide-react";
import { useI18n } from "../../i18n";
import type {
  AppStatus,
  ChromeBridgeDiagnostics,
  CollectionTaskKind,
  ContentProfileDto,
  ContentTranslationStatus,
  InterestGenerationEvent,
  JobRunRecord,
  SettingsConfig,
  SyncLogEntry,
  SyncProgressEvent,
} from "../../lib/types";
import {
  type CollectionTab,
  getLocalizedActiveSearchPipelineStages,
  getLocalizedInterestPipelineStages,
  getLocalizedLogStageLabels,
  getLocalizedRssPipelineStages,
  getLocalizedTranslationTierLabels,
} from "./settingsState";
import { ExternalBookmarksCard } from "./collection/ExternalBookmarksCard";
import { LiveSyncLogPanel } from "./collection/LiveSyncLogPanel";
import { PipelineTrackCard } from "./collection/PipelineTrackCard";
import { RssSourcesPanel } from "./collection/RssSourcesPanel";
import { ScheduleJobLogsPanel } from "./collection/ScheduleJobLogsPanel";
import { BACKEND_SYNC_DONE_STAGE, type PendingResetAction } from "./collection/shared";
import { SourcesPanel } from "./collection/SourcesPanel";
import { TranslationQueueCard } from "./collection/TranslationQueueCard";

export type { PendingResetAction };

interface CollectionScheduleSubviewProps {
  activeTab: CollectionTab;
  onTabChange: (tab: CollectionTab) => void;
  refreshToken?: number;
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  contentProfilesList: ContentProfileDto[];
  status?: AppStatus | null;
  chromeDiag: ChromeBridgeDiagnostics | null;
  checkingChrome: boolean;
  checkingDitingUpdate: boolean;
  isInterestRunning: boolean;
  isRssSyncing: boolean;
  isActiveSearching: boolean;
  syncingBookmarks: boolean;
  anyCollectionRunning: boolean;
  switchingDir: boolean;
  clearingFetched: boolean;
  clearingActiveSearch: boolean;
  clearingProfileWiki: boolean;
  cancellingTask: CollectionTaskKind | null;
  liveProgress?: SyncProgressEvent | null;
  liveActiveSearchProgress?: SyncProgressEvent | null;
  liveBookmarkProgress?: SyncProgressEvent | null;
  liveInterestProgress?: InterestGenerationEvent | null;
  translationStatus?: ContentTranslationStatus | null;
  translationActionPending?: boolean;
  translationIdleHint?: boolean;
  syncLogs?: SyncLogEntry[];
  jobRuns: JobRunRecord[];
  loadingJobs: boolean;
  onCommitSettings: (
    next: SettingsConfig,
    opts?: { successMessage?: string; errorMessage?: string }
  ) => Promise<boolean>;
  onScheduleSettingsSave: (next: SettingsConfig) => void;
  onFlushSettingsSave: () => void;
  onRefreshChrome: () => void;
  onCheckDitingUpdate: () => void;
  onPlatformLogin: (platform: string) => void;
  onSyncBookmarksClick: (e: MouseEvent<HTMLButtonElement>) => void;
  onSyncBookmarksContextMenu: (e: MouseEvent<HTMLButtonElement>) => void;
  onColdStartClick: (e: MouseEvent<HTMLButtonElement>) => void;
  onColdStartContextMenu: (e: MouseEvent<HTMLButtonElement>) => void;
  onCancelTask: (task: CollectionTaskKind) => void;
  onRequestReset: (action: PendingResetAction) => void;
  onClearSyncLogs?: () => void;
  onTriggerRssSync?: () => void;
  onTriggerActiveSearch?: () => void;
  onTriggerTranslation?: () => void;
  onPauseTranslation?: () => void;
  onRefreshJobs: () => void;
  onNotify: (msg: string) => void;
}

export function CollectionScheduleSubview({
  activeTab,
  onTabChange,
  refreshToken = 0,
  settings,
  loadingSettings,
  contentProfilesList,
  status = null,
  chromeDiag,
  checkingChrome,
  checkingDitingUpdate,
  isInterestRunning,
  isRssSyncing,
  isActiveSearching,
  syncingBookmarks,
  anyCollectionRunning,
  switchingDir,
  clearingFetched,
  clearingActiveSearch,
  clearingProfileWiki,
  cancellingTask,
  liveProgress = null,
  liveActiveSearchProgress = null,
  liveBookmarkProgress = null,
  liveInterestProgress = null,
  translationStatus = null,
  translationActionPending = false,
  translationIdleHint = false,
  syncLogs = [],
  jobRuns,
  loadingJobs,
  onCommitSettings,
  onScheduleSettingsSave,
  onFlushSettingsSave,
  onRefreshChrome,
  onCheckDitingUpdate,
  onPlatformLogin,
  onSyncBookmarksClick,
  onSyncBookmarksContextMenu,
  onColdStartClick,
  onColdStartContextMenu,
  onCancelTask,
  onRequestReset,
  onClearSyncLogs,
  onTriggerRssSync,
  onTriggerActiveSearch,
  onTriggerTranslation,
  onPauseTranslation,
  onRefreshJobs,
  onNotify,
}: CollectionScheduleSubviewProps) {
  const { t, formatNumber } = useI18n();
  const rssPipelineStages = useMemo(() => getLocalizedRssPipelineStages(t), [t]);
  const activeSearchPipelineStages = useMemo(() => getLocalizedActiveSearchPipelineStages(t), [t]);
  const interestPipelineStages = useMemo(() => getLocalizedInterestPipelineStages(t), [t]);
  const logStageLabels = useMemo(() => getLocalizedLogStageLabels(t), [t]);
  const translationTierLabels = useMemo(() => getLocalizedTranslationTierLabels(t), [t]);
  const pipelineStageLabelMap = useMemo(
    () =>
      new Map<string, string>(
        [...rssPipelineStages, ...activeSearchPipelineStages, ...interestPipelineStages].map(
          (stage) => [stage.id, stage.label]
        )
      ),
    [rssPipelineStages, activeSearchPipelineStages, interestPipelineStages]
  );

  // Interest track derived state
  const interestRunning = Boolean(status?.interest_gen_running);
  const interestQueued = status?.interest_gen_queued ?? 0;
  const interestFailed = liveInterestProgress?.kind === "failed";
  const interestCancelled = !interestRunning && liveInterestProgress?.kind === "cancelled";
  const interestCompleted =
    !interestRunning &&
    !interestCancelled &&
    (liveInterestProgress?.kind === "completed" || Boolean(status?.interests_ready));
  const interestStageIdx = interestPipelineStages.findIndex(
    (s) => s.id === liveInterestProgress?.stage
  );
  const interestPct = interestFailed || interestCancelled
    ? 0
    : !interestRunning && liveInterestProgress?.kind === "completed"
      ? 100
      : interestStageIdx >= 0
        ? Math.min(
            99,
            Math.round(
              ((interestStageIdx +
                (liveInterestProgress && liveInterestProgress.total > 0
                  ? Math.min(1, liveInterestProgress.completed / liveInterestProgress.total)
                  : 0)) /
                interestPipelineStages.length) *
                100
            )
          )
        : interestRunning
          ? 5
          : status?.interests_ready
            ? 100
            : 0;
  const interestStageName =
    (liveInterestProgress?.stage
      ? pipelineStageLabelMap.get(liveInterestProgress.stage)
      : undefined) ??
    (liveInterestProgress?.stage === "interest_queue"
      ? t("settingsSub.collection.interest.stageQueue")
      : interestRunning
        ? t("settingsSub.collection.interest.stageRunning")
        : interestFailed
          ? t("settingsSub.collection.interest.stageFailed")
          : interestCancelled
            ? t("settingsSub.collection.logStage.cancelled")
            : status?.interests_ready
              ? t("settingsSub.collection.interest.stageReady")
              : t("settingsSub.collection.interest.stagePending"));
  const interestDetailText =
    (liveInterestProgress?.detail ?? status?.interest_gen_stage) ||
    (status?.interests_ready
      ? t("settingsSub.collection.interest.detailReady")
      : t("settingsSub.collection.interest.detailPending"));
  const interestSeenStages = new Set(
    syncLogs
      .filter(
        (l) =>
          l.category === "interest_gen" ||
          l.job_id === "interest_gen" ||
          interestPipelineStages.some((s) => s.id === l.stage)
      )
      .map((l) => l.stage)
  );
  const interestBadge =
    interestRunning && liveInterestProgress && liveInterestProgress.total > 0
      ? `${liveInterestProgress.completed}/${liveInterestProgress.total} (${interestPct}%)`
      : interestRunning
        ? `${interestPct}%`
        : interestFailed
          ? t("settingsSub.collection.jobStatus.failed")
          : interestCancelled
            ? t("settingsSub.collection.logStage.cancelled")
            : status?.interests_ready
              ? t("settingsSub.collection.interest.badgeReady")
              : t("settingsSub.collection.interest.badgePending");

  // RSS track derived state
  const rssFailed = liveProgress?.stage === "failed";
  const rssCancelled = !isRssSyncing && liveProgress?.stage === "cancelled";
  const rssDone = !isRssSyncing && liveProgress?.stage === BACKEND_SYNC_DONE_STAGE;
  const rssPct =
    rssFailed || rssCancelled
      ? 0
      : liveProgress && liveProgress.total > 0
        ? Math.min(100, Math.round((liveProgress.completed / liveProgress.total) * 100))
        : isRssSyncing
          ? status?.sync_progress_pct ?? 0
          : rssDone
            ? 100
            : 0;
  const rssStageName = liveProgress?.stage
    ? logStageLabels[liveProgress.stage] ?? liveProgress.stage
    : isRssSyncing
      ? t("settingsSub.collection.rssProgress.starting")
      : t("settingsSub.collection.status.waiting");
  const rssSeenStages = new Set(
    syncLogs.filter((l) => l.category === "daily_sync").map((l) => l.stage)
  );
  const rssBadge =
    isRssSyncing && liveProgress && liveProgress.total > 0
      ? `${liveProgress.completed}/${liveProgress.total} (${rssPct}%)`
      : isRssSyncing
        ? `${rssPct}%`
        : rssFailed
          ? t("settingsSub.collection.jobStatus.failed")
          : rssCancelled
            ? t("settingsSub.collection.logStage.cancelled")
            : rssDone
              ? t("settingsSub.collection.jobStatus.succeeded")
              : t("settingsSub.collection.status.idle");

  // Active search track derived state
  const searchFailed = liveActiveSearchProgress?.stage === "failed";
  const searchCancelled = !isActiveSearching && liveActiveSearchProgress?.stage === "cancelled";
  const searchDone =
    !isActiveSearching && liveActiveSearchProgress?.stage === BACKEND_SYNC_DONE_STAGE;
  const searchPct =
    searchFailed || searchCancelled
      ? 0
      : liveActiveSearchProgress && liveActiveSearchProgress.total > 0
        ? Math.min(
            100,
            Math.round((liveActiveSearchProgress.completed / liveActiveSearchProgress.total) * 100)
          )
        : isActiveSearching
          ? status?.active_search_progress_pct ?? 0
          : searchDone
            ? 100
            : 0;
  const searchStageName = liveActiveSearchProgress?.stage
    ? logStageLabels[liveActiveSearchProgress.stage] ?? liveActiveSearchProgress.stage
    : isActiveSearching
      ? t("settingsSub.collection.searchProgress.starting")
      : t("settingsSub.collection.status.waiting");
  const searchSeenStages = new Set(
    syncLogs.filter((l) => l.category === "active_search").map((l) => l.stage)
  );
  const searchBadge =
    isActiveSearching && liveActiveSearchProgress && liveActiveSearchProgress.total > 0
      ? `${liveActiveSearchProgress.completed}/${liveActiveSearchProgress.total} (${searchPct}%)`
      : isActiveSearching
        ? `${searchPct}%`
        : searchFailed
          ? t("settingsSub.collection.jobStatus.failed")
          : searchCancelled
            ? t("settingsSub.collection.logStage.cancelled")
            : searchDone
              ? t("settingsSub.collection.jobStatus.succeeded")
              : t("settingsSub.collection.status.idle");

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label={t("settingsSub.collection.tabs.ariaLabel")}>
          {(
            [
              ["rss", t("settingsSub.collection.tabs.rss")],
              ["sources", t("settingsSub.collection.tabs.sources")],
              ["progress", t("settingsSub.collection.tabs.progress")],
              ["schedule", t("settingsSub.collection.tabs.schedule")],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={activeTab === id}
              onClick={() => onTabChange(id)}
              className="segmented-item"
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      {activeTab === "rss" && (
        <RssSourcesPanel
          contentProfilesList={contentProfilesList}
          refreshToken={refreshToken}
          onNotify={onNotify}
        />
      )}

      {activeTab === "sources" && (
        <SourcesPanel
          settings={settings}
          loadingSettings={loadingSettings}
          contentProfilesList={contentProfilesList}
          status={status}
          chromeDiag={chromeDiag}
          checkingChrome={checkingChrome}
          checkingDitingUpdate={checkingDitingUpdate}
          syncingBookmarks={syncingBookmarks}
          onCommitSettings={onCommitSettings}
          onScheduleSettingsSave={onScheduleSettingsSave}
          onFlushSettingsSave={onFlushSettingsSave}
          onRefreshChrome={onRefreshChrome}
          onCheckDitingUpdate={onCheckDitingUpdate}
          onPlatformLogin={onPlatformLogin}
          onSyncBookmarksClick={onSyncBookmarksClick}
          onSyncBookmarksContextMenu={onSyncBookmarksContextMenu}
          onNotify={onNotify}
        />
      )}

      {activeTab === "progress" && (
        <div className="space-y-5">
          <PipelineTrackCard
            title={t("settingsSub.collection.interest.title")}
            subtitle={t("settingsSub.collection.interest.subtitle")}
            primaryAction={
              <button
                type="button"
                disabled={isInterestRunning || clearingProfileWiki || switchingDir || !settings}
                onClick={onColdStartClick}
                onContextMenu={onColdStartContextMenu}
                title={t("settingsSub.collection.interest.coldStartTooltip")}
                className="btn-base btn-primary btn-sm"
              >
                <Play size={12} className={isInterestRunning ? "animate-pulse" : ""} />
                <span>
                  {isInterestRunning
                    ? t("settingsSub.collection.interest.running")
                    : t("settingsSub.collection.interest.start")}
                </span>
              </button>
            }
            secondaryAction={
              <button
                type="button"
                disabled={anyCollectionRunning || clearingProfileWiki || switchingDir}
                onClick={() => onRequestReset("clear_profile_wiki")}
                title={t("settingsSub.collection.interest.clearTooltip")}
                className="btn-base btn-secondary btn-sm"
              >
                <Trash2 size={12} />
                <span>
                  {clearingProfileWiki
                    ? t("settingsSub.collection.status.clearing")
                    : t("settingsSub.collection.interest.clear")}
                </span>
              </button>
            }
            isRunning={interestRunning}
            isFailed={interestFailed}
            isCancelled={interestCancelled}
            isCompleted={interestCompleted}
            cancelDisabled={cancellingTask === "cold_start"}
            onCancel={() => onCancelTask("cold_start")}
            stageName={interestStageName}
            badgeText={
              interestQueued > 0
                ? t("settingsSub.collection.interest.queuedBadge", {
                    count: formatNumber(interestQueued),
                  })
                : null
            }
            detailText={interestDetailText}
            statusBadge={interestBadge}
            progressPct={interestPct}
            stages={interestPipelineStages}
            activeStage={interestRunning ? liveInterestProgress?.stage : null}
            seenStages={interestSeenStages}
          />

          <PipelineTrackCard
            title={t("settingsSub.collection.rssProgress.title")}
            subtitle={t("settingsSub.collection.rssProgress.subtitle")}
            primaryAction={
              onTriggerRssSync ? (
                <button
                  type="button"
                  disabled={Boolean(isRssSyncing || clearingFetched || clearingProfileWiki || switchingDir)}
                  onClick={onTriggerRssSync}
                  className="btn-base btn-primary btn-sm"
                >
                  <RefreshCw size={12} className={isRssSyncing ? "animate-spin" : ""} />
                  <span>
                    {isRssSyncing
                      ? t("settingsSub.collection.rssProgress.running")
                      : t("settingsSub.collection.rssProgress.start")}
                  </span>
                </button>
              ) : null
            }
            secondaryAction={
              <button
                type="button"
                disabled={Boolean(isRssSyncing || switchingDir || clearingFetched || clearingProfileWiki)}
                onClick={() => onRequestReset("fetched_feed")}
                className="btn-base btn-secondary btn-sm"
              >
                <Trash2 size={12} />
                <span>
                  {clearingFetched
                    ? t("settingsSub.collection.status.clearing")
                    : t("settingsSub.collection.progress.clearFetched")}
                </span>
              </button>
            }
            isRunning={isRssSyncing}
            isFailed={rssFailed}
            isCancelled={rssCancelled}
            isCompleted={rssDone}
            cancelDisabled={cancellingTask === "rss_sync"}
            onCancel={() => onCancelTask("rss_sync")}
            stageName={rssStageName}
            detailText={liveProgress?.detail}
            statusBadge={rssBadge}
            progressPct={rssPct}
            stages={rssPipelineStages}
            activeStage={isRssSyncing ? liveProgress?.stage : null}
            seenStages={rssSeenStages}
          />

          <PipelineTrackCard
            title={t("settingsSub.collection.searchProgress.title")}
            subtitle={t("settingsSub.collection.searchProgress.subtitle")}
            primaryAction={
              onTriggerActiveSearch ? (
                <button
                  type="button"
                  disabled={Boolean(isActiveSearching || clearingActiveSearch || clearingProfileWiki || switchingDir)}
                  onClick={onTriggerActiveSearch}
                  className="btn-base btn-primary btn-sm"
                >
                  <Search size={12} className={isActiveSearching ? "animate-pulse" : ""} />
                  <span>
                    {isActiveSearching
                      ? t("settingsSub.collection.searchProgress.running")
                      : t("settingsSub.collection.searchProgress.start")}
                  </span>
                </button>
              ) : null
            }
            secondaryAction={
              <button
                type="button"
                disabled={Boolean(isActiveSearching || switchingDir || clearingActiveSearch || clearingProfileWiki)}
                onClick={() => onRequestReset("fetched_active_search")}
                className="btn-base btn-secondary btn-sm"
              >
                <Trash2 size={12} />
                <span>
                  {clearingActiveSearch
                    ? t("settingsSub.collection.status.clearing")
                    : t("settingsSub.collection.progress.clearFetched")}
                </span>
              </button>
            }
            isRunning={isActiveSearching}
            isFailed={searchFailed}
            isCancelled={searchCancelled}
            isCompleted={searchDone}
            cancelDisabled={cancellingTask === "active_search"}
            onCancel={() => onCancelTask("active_search")}
            stageName={searchStageName}
            detailText={liveActiveSearchProgress?.detail}
            statusBadge={searchBadge}
            progressPct={searchPct}
            stages={activeSearchPipelineStages}
            activeStage={isActiveSearching ? liveActiveSearchProgress?.stage : null}
            seenStages={searchSeenStages}
          />

          <ExternalBookmarksCard
            status={status}
            syncingBookmarks={syncingBookmarks}
            anyCollectionRunning={anyCollectionRunning}
            switchingDir={switchingDir}
            liveBookmarkProgress={liveBookmarkProgress}
            logStageLabels={logStageLabels}
            onSyncBookmarksClick={onSyncBookmarksClick}
            onSyncBookmarksContextMenu={onSyncBookmarksContextMenu}
            onRequestReset={onRequestReset}
          />

          <TranslationQueueCard
            translationStatus={translationStatus}
            translationActionPending={translationActionPending}
            translationIdleHint={translationIdleHint}
            switchingDir={switchingDir}
            translationTierLabels={translationTierLabels}
            onTriggerTranslation={onTriggerTranslation}
            onPauseTranslation={onPauseTranslation}
          />

          <LiveSyncLogPanel
            syncLogs={syncLogs}
            logStageLabels={logStageLabels}
            onClearSyncLogs={onClearSyncLogs}
          />
        </div>
      )}

      {activeTab === "schedule" && (
        <ScheduleJobLogsPanel
          settings={settings}
          loadingSettings={loadingSettings}
          jobRuns={jobRuns}
          loadingJobs={loadingJobs}
          onCommitSettings={onCommitSettings}
          onRefreshJobs={onRefreshJobs}
        />
      )}
    </div>
  );
}
