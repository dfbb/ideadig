//! Independent background execution tracks for RSS sync, active search, and social bookmarks.

use std::collections::HashSet;
use std::fs;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use ideadig_core::{
    ClearFetchedResult, FilterTrack, JobRunRow, LlmPriority, MAX_BOOKMARKS_HARD_CAP,
    NO_INTERESTS_ERROR, SyncProgress, SyncTrigger, TranslationSource, clear_track_filter_logs,
    load_settings, with_llm_priority,
};
use tokio::sync::{mpsc, watch};
use tracing::warn;
use uuid::Uuid;

use super::{
    CancelSlotGuard, InterestGenTrigger, SyncRuntimeState, SyncStatusResetGuard, TaskCoordinator,
    TranslationTrigger,
};
use crate::host_event::{HostEventMessage, HostJobKind, SyncTrack};

impl TaskCoordinator {
    fn track_status_slot(&self, track: SyncTrack) -> &Arc<Mutex<SyncRuntimeState>> {
        match track {
            SyncTrack::Rss => &self.rss_status,
            SyncTrack::ActiveSearch => &self.active_search_status,
            SyncTrack::Bookmarks => &self.bookmark_sync_status,
        }
    }

    fn try_acquire_track_guard(
        &self,
        track: SyncTrack,
        initial_stage: &str,
        migrating_err: &str,
        busy_err: &str,
    ) -> Result<SyncStatusResetGuard, String> {
        let slot = self.track_status_slot(track);
        let guard = {
            let mut st = slot.lock().unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err(migrating_err.to_owned());
            }
            if st.syncing {
                return Err(busy_err.to_owned());
            }
            st.syncing = true;
            st.sync_stage = Some(initial_stage.to_owned());
            st.sync_progress_pct = Some(0);
            SyncStatusResetGuard {
                status: Arc::clone(slot),
            }
        };
        if self.is_storage_migration_running() {
            drop(guard);
            return Err(migrating_err.to_owned());
        }
        Ok(guard)
    }

    /// Acquires an RAII busy guard on `track` using the same lock discipline as production runs.
    #[doc(hidden)]
    pub fn try_acquire_track_for_test(
        &self,
        track: SyncTrack,
    ) -> Result<SyncStatusResetGuard, String> {
        let (stage, mig_err, busy_err) = match track {
            SyncTrack::Rss => (
                "rss",
                "存储目录正在切换中，请等待切换完成后再开始 RSS 采集",
                "RSS 每日采集正在进行中",
            ),
            SyncTrack::ActiveSearch => (
                "active_search",
                "存储目录正在切换中，请等待切换完成后再开始主动搜索",
                "6 平台主动搜索正在进行中",
            ),
            SyncTrack::Bookmarks => (
                "bookmarks",
                "存储目录正在切换中，请等待切换完成后再抓取社媒收藏",
                "社媒收藏抓取正在进行中",
            ),
        };
        self.try_acquire_track_guard(track, stage, mig_err, busy_err)
    }

    fn spawn_track_progress_forwarder(
        &self,
        track: SyncTrack,
        job_id: String,
        mut rx: mpsc::Receiver<SyncProgress>,
    ) -> tokio::task::JoinHandle<()> {
        let status_clone = Arc::clone(self.track_status_slot(track));
        let host_event = Arc::clone(&self.host_event);
        tokio::spawn(async move {
            while let Some(prog) = rx.recv().await {
                let total = prog.total.max(1);
                let pct = ((prog.current.min(total) * 100) / total) as u32;
                let stage = if track == SyncTrack::Bookmarks && prog.stage == "bookmark_cluster" {
                    "bookmarks".to_owned()
                } else {
                    prog.stage
                };
                {
                    let mut st = status_clone.lock().unwrap_or_else(|p| p.into_inner());
                    st.sync_stage = Some(stage.clone());
                    st.sync_progress_pct = Some(pct);
                }
                host_event.emit(HostEventMessage::SyncProgress {
                    track,
                    job_id: job_id.clone(),
                    stage,
                    detail: prog.message,
                    completed: prog.current as u32,
                    total: prog.total as u32,
                });
            }
        })
    }

    fn clear_track_with_guard<T>(
        &self,
        track: SyncTrack,
        migrating_err: &str,
        busy_err: &str,
        clear_fn: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let guard = self
            .track_status_slot(track)
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if self.is_storage_migration_running() {
            return Err(migrating_err.to_owned());
        }
        if guard.syncing {
            return Err(busy_err.to_owned());
        }
        let result = clear_fn()?;
        drop(guard);
        self.host_event.emit(HostEventMessage::RssFeedCleared);
        Ok(result)
    }

    /// Clears fetched RSS items, RSS cache directory, and RSS filter logs under the track lock,
    /// then emits [`HostEventMessage::RssFeedCleared`] after releasing the lock.
    pub fn clear_rss_track(&self) -> Result<ClearFetchedResult, String> {
        self.clear_track_with_guard(
            SyncTrack::Rss,
            "存储目录正在切换中，请稍后再清除抓取",
            "RSS 采集正在进行中，请等待完成后再清除 RSS 抓取",
            || {
                self.evict_translation_source(TranslationSource::Rss);
                let res = self
                    .db()
                    .clear_fetched_rss_items()
                    .map_err(|e| e.to_string())?;
                let rss_dir = self.paths().rss_dir();
                if rss_dir.exists() {
                    let _ = fs::remove_dir_all(&rss_dir);
                }
                let _ = fs::create_dir_all(&rss_dir);
                clear_track_filter_logs(&self.paths(), FilterTrack::Rss);
                Ok(res)
            },
        )
    }

    /// Clears fetched active-search items and filter logs under the track lock,
    /// then emits [`HostEventMessage::RssFeedCleared`] after releasing the lock.
    pub fn clear_active_search_track(&self) -> Result<usize, String> {
        self.clear_track_with_guard(
            SyncTrack::ActiveSearch,
            "存储目录正在切换中，请稍后再清除主动搜索内容",
            "6 平台主动搜索正在进行中，请等待完成后再清除主动搜索内容",
            || {
                self.evict_translation_source(TranslationSource::ActiveSearch);
                let deleted = self
                    .db()
                    .clear_fetched_active_search_items()
                    .map_err(|e| e.to_string())?;
                clear_track_filter_logs(&self.paths(), FilterTrack::ActiveSearch);
                Ok(deleted)
            },
        )
    }

    /// Starts RSS collection and recommendation pipeline execution on an independent task.
    pub fn start_rss_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        force: bool,
    ) -> Result<String, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始 RSS 采集".to_owned());
        }
        if !self.has_interests_ready() {
            let msg = if self.is_interest_gen_running() {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let guard = self.try_acquire_track_guard(
            SyncTrack::Rss,
            "rss",
            "存储目录正在切换中，请等待切换完成后再开始 RSS 采集",
            "RSS 每日采集正在进行中",
        )?;

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        *self
            .rss_sync_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);

        let job_id = format!("rss_sync_{}", Uuid::new_v4().simple());
        self.host_event.emit(HostEventMessage::SyncProgress {
            track: SyncTrack::Rss,
            job_id: job_id.clone(),
            stage: "rss".to_owned(),
            detail: "已启动独立线程开始 RSS 采集与推荐…".to_owned(),
            completed: 0,
            total: 1,
        });

        let coord = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&coord.rss_sync_cancel),
            };
            let (tx, rx) = mpsc::channel::<SyncProgress>(256);
            let forwarder =
                coord.spawn_track_progress_forwarder(SyncTrack::Rss, task_job_id.clone(), rx);

            let persona_before = coord
                .db()
                .get_active_interest_persona()
                .ok()
                .flatten()
                .map(|r| r.version);
            let svc = coord.daily_sync_service();
            let maybe_result = {
                let exec_fut =
                    with_llm_priority(LlmPriority::Rss, svc.run_rss_sync(trigger, force, Some(tx)));
                tokio::pin!(exec_fut);
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = &mut exec_fut => Some(res),
                }
            };
            if maybe_result.is_none() {
                forwarder.abort();
            }
            let _ = forwarder.await;

            match maybe_result {
                None => {
                    drop(_cancel_guard);
                    let _ = coord
                        .db()
                        .cancel_running_job_runs_by_kind("daily_sync", "用户手动中断");
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Rss,
                        job_id: task_job_id,
                        stage: "cancelled".to_owned(),
                        detail: "已手动中断 RSS 采集".to_owned(),
                        completed: 0,
                        total: 1,
                    });
                }
                Some(Ok(stats)) => {
                    coord.emit_persona_if_changed(persona_before);
                    let now = Utc::now().to_rfc3339();
                    {
                        let mut st = coord.rss_status.lock().unwrap_or_else(|p| p.into_inner());
                        st.last_sync_at = Some(now);
                    }
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Rss,
                        job_id: stats.job_id,
                        stage: "同步完成".to_owned(),
                        detail: format!(
                            "RSS 采集完成：拉取 {} 条，入池 {} 条，深度分析 {} 条",
                            stats.rss_fetched, stats.recommended, stats.summarized
                        ),
                        completed: 1,
                        total: 1,
                    });
                    coord
                        .submit_translation(TranslationTrigger::Collected(TranslationSource::Rss))
                        .await
                        .ok();
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = coord
                        .db()
                        .fail_running_job_runs_by_kind("daily_sync", &msg);
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:daily_sync".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.rssSyncFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Rss,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: format!("RSS 采集失败：{msg}"),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::DailySync,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });

        Ok(job_id)
    }

    /// Starts 6-platform active search on an independent task.
    pub fn start_active_search_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        platforms: Option<Vec<String>>,
    ) -> Result<String, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始主动搜索".to_owned());
        }
        if !self.has_interests_ready() {
            let msg = if self.is_interest_gen_running() {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let settings = load_settings(&self.paths()).map_err(|e| e.to_string())?;
        let allowed_filter: Option<HashSet<String>> = platforms
            .as_ref()
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());
        let active_platforms: Vec<String> = settings
            .enabled_search_platforms
            .iter()
            .filter(|p| {
                allowed_filter
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(&p.to_ascii_lowercase()))
            })
            .cloned()
            .collect();
        if active_platforms.is_empty() {
            return Err("未启用任何主动搜索平台，请先在「6 平台主动搜索开关」勾选平台".to_owned());
        }

        let guard = self.try_acquire_track_guard(
            SyncTrack::ActiveSearch,
            "active_search",
            "存储目录正在切换中，请等待切换完成后再开始主动搜索",
            "6 平台主动搜索正在进行中",
        )?;

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        *self
            .active_search_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);

        let job_id = format!("active_search_{}", Uuid::new_v4().simple());
        self.host_event.emit(HostEventMessage::SyncProgress {
            track: SyncTrack::ActiveSearch,
            job_id: job_id.clone(),
            stage: "active_search".to_owned(),
            detail: format!(
                "已启动独立线程开始 6 平台主动搜索（{}）…",
                active_platforms.join(" / ")
            ),
            completed: 0,
            total: active_platforms.len().max(1) as u32,
        });

        let coord = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&coord.active_search_cancel),
            };
            let (tx, rx) = mpsc::channel::<SyncProgress>(256);
            let forwarder = coord.spawn_track_progress_forwarder(
                SyncTrack::ActiveSearch,
                task_job_id.clone(),
                rx,
            );

            let persona_before = coord
                .db()
                .get_active_interest_persona()
                .ok()
                .flatten()
                .map(|r| r.version);
            let run_started_at = Utc::now();
            let svc = coord.daily_sync_service();
            let maybe_result = {
                let exec_fut = with_llm_priority(
                    LlmPriority::ActiveSearch,
                    svc.run_active_search_sync(trigger, platforms, Some(tx)),
                );
                tokio::pin!(exec_fut);
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = &mut exec_fut => Some(res),
                }
            };
            if maybe_result.is_none() {
                forwarder.abort();
            }
            let _ = forwarder.await;

            match maybe_result {
                None => {
                    drop(_cancel_guard);
                    let _ = coord
                        .db()
                        .cancel_running_job_runs_by_kind("active_search", "用户手动中断");
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::ActiveSearch,
                        job_id: task_job_id,
                        stage: "cancelled".to_owned(),
                        detail: "已手动中断 6 平台主动搜索".to_owned(),
                        completed: 0,
                        total: 1,
                    });
                }
                Some(Ok(stats)) => {
                    coord.emit_persona_if_changed(persona_before);
                    let is_auto_trigger = !matches!(trigger, SyncTrigger::Manual);
                    if stats.chrome_bridge_offline_skipped {
                        let has_recent_run = coord
                            .db()
                            .latest_track_run_timestamp("active_search")
                            .ok()
                            .flatten()
                            .is_some_and(|t| t >= run_started_at);
                        if !has_recent_run {
                            let now_iso = Utc::now().to_rfc3339();
                            let _ = coord.db().upsert_job_run(&JobRunRow {
                                id: task_job_id.clone(),
                                job_kind: "active_search".to_owned(),
                                checkpoint_json: None,
                                started_at: run_started_at.to_rfc3339(),
                                finished_at: Some(now_iso),
                                status: "failed".to_owned(),
                                stats_json: None,
                                error_summary: Some(
                                    "Chrome 扩展桥未连接，无可执行的非浏览器搜索平台".to_owned(),
                                ),
                            });
                        }
                        if is_auto_trigger {
                            let src = crate::i18n::tr(
                                crate::i18n::active_locale(),
                                "shell.anomaly.chromeOffline.source.activeSearch",
                            );
                            coord.record_chrome_bridge_offline_skip(&src);
                        }
                    } else if stats.chrome_bridge_checked_connected {
                        coord.mark_chrome_bridge_connected();
                        coord.set_chrome_unauthenticated_platforms_for_scope(
                            &active_platforms,
                            &stats.unauthenticated_platforms,
                            is_auto_trigger,
                        );
                    }
                    if stats.active_search_all_skipped {
                        let skip_msg = stats.errors.first().cloned().unwrap_or_else(|| {
                            "所有已启用主动搜索平台均因 Chrome 未连接或未登录被跳过".to_owned()
                        });
                        drop(_cancel_guard);
                        drop(_guard);
                        coord.host_event.emit(HostEventMessage::SyncProgress {
                            track: SyncTrack::ActiveSearch,
                            job_id: stats.job_id,
                            stage: "failed".to_owned(),
                            detail: format!("6 平台主动搜索已跳过：{skip_msg}"),
                            completed: 0,
                            total: 1,
                        });
                    } else {
                        let now = Utc::now().to_rfc3339();
                        {
                            let mut st = coord
                                .active_search_status
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            st.last_sync_at = Some(now);
                        }
                        drop(_cancel_guard);
                        drop(_guard);
                        coord.host_event.emit(HostEventMessage::SyncProgress {
                            track: SyncTrack::ActiveSearch,
                            job_id: stats.job_id,
                            stage: "同步完成".to_owned(),
                            detail: format!(
                                "6 平台主动搜索完成：获取 {} 条，入池 {} 条，深度分析 {} 条",
                                stats.search_fetched, stats.recommended, stats.summarized
                            ),
                            completed: 1,
                            total: 1,
                        });
                        let _ = coord
                            .submit_translation(TranslationTrigger::Collected(
                                TranslationSource::ActiveSearch,
                            ))
                            .await;
                    }
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = coord
                        .db()
                        .fail_running_job_runs_by_kind("active_search", &msg);
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:active_search".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.activeSearchFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::ActiveSearch,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: format!("6 平台主动搜索失败：{msg}"),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::ActiveSearch,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });

        Ok(job_id)
    }

    /// Starts 4-platform external bookmark scraping on an independent task.
    /// Bookmarks are fed strictly as strong positive samples into `FeedPoolAndFeedback`
    /// (`LocalInterestModel` + Wiki) and never enter recommendation ranking.
    pub fn start_bookmark_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        reset_existing: bool,
    ) -> Result<(String, String), String> {
        let locale = crate::i18n::active_locale();
        if self.is_storage_migration_running() {
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
        }
        let settings = load_settings(&self.paths()).map_err(|e| e.to_string())?;
        let platforms = settings.enabled_bookmark_platforms.clone();
        if platforms.is_empty() {
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errNoPlatforms"));
        }

        let (guard, cleared_count) = if reset_existing {
            // Canonical lock order: rss_status -> active_search_status -> bookmark_sync_status.
            let rss_st = self.rss_status.lock().unwrap_or_else(|p| p.into_inner());
            let search_st = self
                .active_search_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let mut bm_st = self
                .bookmark_sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
            }
            if bm_st.syncing {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errRunning"));
            }
            if rss_st.syncing || search_st.syncing || self.is_interest_gen_running() {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errBusyOther"));
            }
            self.evict_translation_source(TranslationSource::Bookmarks);
            let cleared = self
                .db()
                .clear_social_bookmarks()
                .map_err(|e| e.to_string())?;
            clear_track_filter_logs(&self.paths(), FilterTrack::Bookmarks);
            bm_st.syncing = true;
            bm_st.sync_stage = Some("bookmarks".to_owned());
            bm_st.sync_progress_pct = Some(0);
            (
                SyncStatusResetGuard {
                    status: Arc::clone(&self.bookmark_sync_status),
                },
                Some(cleared),
            )
        } else {
            (self.try_acquire_bookmark_sync()?, None)
        };
        if self.is_storage_migration_running() {
            drop(guard);
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        *self
            .bookmark_sync_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);

        let job_id = format!("bookmarks_{}", Uuid::new_v4().simple());
        let cap = settings
            .max_bookmarks_per_platform
            .clamp(1, MAX_BOOKMARKS_HARD_CAP);
        let corpus_dirs = settings.corpus_dirs;
        let platforms_joined = platforms.join(" / ");
        let start_detail = if let Some(cleared) = cleared_count {
            let cleared_str = cleared.to_string();
            crate::i18n::tr_args(
                locale,
                "shell.bookmarks.startedReset",
                &[("cleared", &cleared_str), ("platforms", &platforms_joined)],
            )
        } else {
            let cap_str = cap.to_string();
            crate::i18n::tr_args(
                locale,
                "shell.bookmarks.started",
                &[("platforms", &platforms_joined), ("cap", &cap_str)],
            )
        };

        self.host_event.emit(HostEventMessage::SyncProgress {
            track: SyncTrack::Bookmarks,
            job_id: job_id.clone(),
            stage: "bookmarks".to_owned(),
            detail: start_detail.clone(),
            completed: 0,
            total: platforms.len().max(1) as u32,
        });

        let coord = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&coord.bookmark_sync_cancel),
            };
            let started_at = Utc::now().to_rfc3339();
            let _ = coord.db().upsert_job_run(&JobRunRow {
                id: task_job_id.clone(),
                job_kind: "bookmark_sync".to_owned(),
                checkpoint_json: None,
                started_at: started_at.clone(),
                finished_at: None,
                status: "running".to_owned(),
                stats_json: None,
                error_summary: None,
            });

            let (tx, rx) = mpsc::channel::<SyncProgress>(64);
            let forwarder = coord.spawn_track_progress_forwarder(
                SyncTrack::Bookmarks,
                task_job_id.clone(),
                rx,
            );

            let svc = coord.cold_start_service();
            let maybe_summary = {
                let exec_fut = with_llm_priority(
                    LlmPriority::Bookmarks,
                    svc.sync_bookmarks_for_interests_with_progress(&platforms, cap, Some(tx)),
                );
                tokio::pin!(exec_fut);
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = &mut exec_fut => Some(res),
                }
            };
            if maybe_summary.is_none() {
                forwarder.abort();
            }
            let _ = forwarder.await;

            let is_auto_trigger = !matches!(trigger, SyncTrigger::Manual);
            match maybe_summary {
                None => {
                    drop(_cancel_guard);
                    let _ = coord
                        .db()
                        .cancel_running_job_runs_by_kind("bookmark_sync", "用户手动中断");
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id,
                        stage: "cancelled".to_owned(),
                        detail: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.bookmarks.cancelled",
                        ),
                        completed: 0,
                        total: 1,
                    });
                }
                Some(Ok(summary)) if !summary.bridge_connected => {
                    let err_msg = summary
                        .errors
                        .first()
                        .cloned()
                        .unwrap_or_else(|| {
                            crate::i18n::tr(
                                crate::i18n::active_locale(),
                                "shell.bookmarks.chromeOffline",
                            )
                        });
                    let _ = coord.db().upsert_job_run(&JobRunRow {
                        id: task_job_id.clone(),
                        job_kind: "bookmark_sync".to_owned(),
                        checkpoint_json: None,
                        started_at,
                        finished_at: Some(Utc::now().to_rfc3339()),
                        status: "failed".to_owned(),
                        stats_json: None,
                        error_summary: Some(err_msg.clone()),
                    });
                    if is_auto_trigger {
                        let src = crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.chromeOffline.source.bookmarkSync",
                        );
                        coord.record_chrome_bridge_offline_skip(&src);
                    }
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: err_msg.clone(),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::BookmarkSync,
                        message: err_msg,
                        recoverable: true,
                    });
                }
                Some(Ok(summary)) => {
                    coord.mark_chrome_bridge_connected();
                    coord.set_chrome_unauthenticated_platforms_for_scope(
                        &platforms,
                        &summary.unauthenticated_platforms,
                        is_auto_trigger,
                    );

                    let has_synced = !summary.synced_item_ids.is_empty();
                    let interests_ready = coord.has_interests_ready();
                    let mut wiki_committed = 0usize;
                    let mut interest_gen_enqueued = false;

                    if has_synced {
                        let _ = coord.db().set_interest_inputs_dirty(true);
                        let _ = coord
                            .submit_translation(TranslationTrigger::Collected(
                                TranslationSource::Bookmarks,
                            ))
                            .await;
                    }

                    if has_synced && interests_ready {
                        let pool = coord.feed_pool();
                        with_llm_priority(LlmPriority::Bookmarks, async {
                            for item_id in &summary.synced_item_ids {
                                match pool.record_external_bookmark(item_id, Utc::now()) {
                                    Ok(outcome) => {
                                        if let Some(pending) = outcome.pending_wiki {
                                            match pool.run_pending_wiki(pending).await {
                                                Ok(report) => {
                                                    if !report.skipped {
                                                        wiki_committed += 1;
                                                        coord.host_event.emit(
                                                            HostEventMessage::WikiEvolved {
                                                                commit_oid: report.commit_hash,
                                                                summary: report.commit_summary,
                                                                touched_pages: report.touched_slugs,
                                                                trigger_kind: "external_bookmark"
                                                                    .to_owned(),
                                                            },
                                                        );
                                                    }
                                                }
                                                Err(err) => {
                                                    warn!(item_id = %item_id, "external bookmark wiki evolve failed: {err}");
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        warn!(item_id = %item_id, "external bookmark feedback failed: {err}");
                                    }
                                }
                            }
                        })
                        .await;
                    } else if !interests_ready
                        && summary.total_bookmarks > 0
                        && coord.main_llm_usable()
                    {
                        interest_gen_enqueued =
                            coord.enqueue_interest_generation_if_idle(InterestGenTrigger {
                                reason: format!(
                                    "使用已同步的 {} 条社媒收藏生成关注点",
                                    summary.total_bookmarks
                                ),
                                corpus_dirs,
                                include_bookmarks: false,
                                bookmark_platforms: Vec::new(),
                                max_bookmarks_per_platform: cap,
                                resume_incomplete: false,
                                auto_chain_collection: true,
                                skip_wiki_seed: false,
                            });
                    }

                    let platform_breakdown = platforms
                        .iter()
                        .map(|p| {
                            let key = if p.eq_ignore_ascii_case("x") {
                                "twitter"
                            } else {
                                p.as_str()
                            };
                            let count = summary.per_platform_totals.get(key).copied().unwrap_or(0);
                            format!("{key} {count}")
                        })
                        .collect::<Vec<_>>()
                        .join(" / ");
                    let done_detail = if interest_gen_enqueued {
                        format!(
                            "已抓取 {} 条新收藏（累计 {} 条：{}），已自动启动关注点生成",
                            summary.fetched_count, summary.total_bookmarks, platform_breakdown
                        )
                    } else if has_synced {
                        format!(
                            "已增量吸收 {} 条新收藏（Wiki 提交 {} 次，累计 {} 条：{}）",
                            summary.synced_item_ids.len(),
                            wiki_committed,
                            summary.total_bookmarks,
                            platform_breakdown
                        )
                    } else {
                        format!(
                            "社媒收藏抓取完成：无新增（累计 {} 条：{}）",
                            summary.total_bookmarks, platform_breakdown
                        )
                    };

                    let now = Utc::now().to_rfc3339();
                    {
                        let mut st = coord
                            .bookmark_sync_status
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        st.last_sync_at = Some(now.clone());
                    }
                    let _ = coord.db().upsert_job_run(&JobRunRow {
                        id: task_job_id.clone(),
                        job_kind: "bookmark_sync".to_owned(),
                        checkpoint_json: None,
                        started_at,
                        finished_at: Some(now),
                        status: "completed".to_owned(),
                        stats_json: Some(
                            serde_json::json!({
                                "fetched_count": summary.fetched_count,
                                "total_bookmarks": summary.total_bookmarks,
                            })
                            .to_string(),
                        ),
                        error_summary: if summary.errors.is_empty() {
                            None
                        } else {
                            Some(summary.errors.join("; "))
                        },
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id,
                        stage: "同步完成".to_owned(),
                        detail: done_detail,
                        completed: 1,
                        total: 1,
                    });
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = coord.db().upsert_job_run(&JobRunRow {
                        id: task_job_id.clone(),
                        job_kind: "bookmark_sync".to_owned(),
                        checkpoint_json: None,
                        started_at,
                        finished_at: Some(Utc::now().to_rfc3339()),
                        status: "failed".to_owned(),
                        stats_json: None,
                        error_summary: Some(msg.clone()),
                    });
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:bookmark_sync".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.bookmarkSyncFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: format!("社媒收藏抓取失败：{msg}"),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::BookmarkSync,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });

        Ok((job_id, start_detail))
    }

    /// Starts RSS, active search, and bookmark sync concurrently on independent tasks.
    pub fn start_all_collection_tracks_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        force: bool,
        platforms: Option<Vec<String>>,
    ) -> Result<Vec<String>, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始同步".to_owned());
        }
        if !self.has_interests_ready() {
            let msg = if self.is_interest_gen_running() {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let filter_set: Option<HashSet<String>> = platforms
            .as_ref()
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());

        let mut started = Vec::new();
        let mut first_err: Option<String> = None;

        if filter_set.as_ref().is_none_or(|s| s.contains("rss")) {
            match self.start_rss_sync_background(trigger, force) {
                Ok(id) => started.push(id),
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }

        match self.start_active_search_background(trigger, platforms.clone()) {
            Ok(id) => started.push(id),
            Err(err) => {
                first_err.get_or_insert(err);
            }
        }

        if filter_set.is_none() {
            match self.start_bookmark_sync_background(trigger, false) {
                Ok((id, _)) => started.push(id),
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }

        if started.is_empty() {
            return Err(first_err.unwrap_or_else(|| "所有采集任务均已在运行或未启用平台".to_owned()));
        }
        Ok(started)
    }
}

pub(super) async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

