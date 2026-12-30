//! Interest direction generation queue, persona evolution triggers, and background loop.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use ideadig_core::{
    BookmarkSyncSummary, ColdStartOptions, ColdStartResult, LlmPriority, MAX_BOOKMARKS_HARD_CAP,
    NO_INTERESTS_ERROR, PersonaEvolutionReport, SyncProgress, SyncTrigger, TranslationSource,
    load_settings, with_llm_priority,
};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::warn;
use uuid::Uuid;

use super::collection_tracks::wait_cancelled;
use super::{
    AtomicFlagGuard, CancelSlotGuard, InterestGenTrigger, TaskCoordinator, TranslationTrigger,
};
use crate::host_event::{
    HostEventMessage, HostJobKind, InterestGenEventKind, InterestGenerationPayload,
};

impl TaskCoordinator {
    /// Evaluates whether at least 10 new effective interactions accumulated since the active
    /// persona baseline; if so, runs `P27` evolution under the exclusive persona lock and emits
    /// [`HostEventMessage::PersonaEvolved`].
    pub async fn maybe_evolve_persona_now(&self) -> Result<Option<PersonaEvolutionReport>, String> {
        if self.is_storage_migration_running() {
            return Ok(None);
        }
        if self
            .persona_evolve_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(None);
        }
        let _guard = AtomicFlagGuard {
            flag: Arc::clone(&self.persona_evolve_running),
        };
        let report = self
            .interest_domain()
            .maybe_evolve_persona()
            .await
            .map_err(|e| e.to_string())?;
        if let Some(ref evo) = report {
            self.host_event.emit(HostEventMessage::PersonaEvolved {
                version: evo.persona.version,
                trigger_reason: evo.persona.trigger_reason.clone(),
                effective_n_baseline: evo.persona.effective_n_baseline,
            });
        }
        Ok(report)
    }

    /// Runs a manual **兴趣画像** / **个性化评分规则** evolution synchronously under the shared
    /// single-flight persona lock and storage-migration guard, emitting [`HostEventMessage::PersonaEvolved`].
    pub async fn evolve_persona_now(
        &self,
        trigger_reason: &str,
    ) -> Result<PersonaEvolutionReport, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再演化兴趣画像".to_owned());
        }
        if !self.has_interests_ready() {
            return Err(NO_INTERESTS_ERROR.to_owned());
        }
        if self
            .persona_evolve_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("兴趣画像演化正在进行中，请等待完成后重试".to_owned());
        }
        let _guard = AtomicFlagGuard {
            flag: Arc::clone(&self.persona_evolve_running),
        };
        let report = with_llm_priority(
            LlmPriority::Foreground,
            self.interest_domain().evolve_persona_now(trigger_reason),
        )
        .await
        .map_err(|e| e.to_string())?;
        self.host_event.emit(HostEventMessage::PersonaEvolved {
            version: report.persona.version,
            trigger_reason: report.persona.trigger_reason.clone(),
            effective_n_baseline: report.persona.effective_n_baseline,
        });
        Ok(report)
    }

    /// Starts a manual **兴趣画像** / **个性化评分规则** evolution on a background task.
    pub fn start_persona_evolution_background(
        self: &Arc<Self>,
        trigger_reason: String,
    ) -> Result<(), String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再演化兴趣画像".to_owned());
        }
        if !self.has_interests_ready() {
            return Err(NO_INTERESTS_ERROR.to_owned());
        }
        if self
            .persona_evolve_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("兴趣画像演化正在进行中，请等待完成后重试".to_owned());
        }
        let guard = AtomicFlagGuard {
            flag: Arc::clone(&self.persona_evolve_running),
        };
        let coord = Arc::clone(self);
        tokio::spawn(async move {
            let _guard = guard;
            let res = with_llm_priority(
                LlmPriority::Foreground,
                coord.interest_domain().evolve_persona_now(&trigger_reason),
            )
            .await;
            match res {
                Ok(evo) => {
                    coord.host_event.emit(HostEventMessage::PersonaEvolved {
                        version: evo.persona.version,
                        trigger_reason: evo.persona.trigger_reason,
                        effective_n_baseline: evo.persona.effective_n_baseline,
                    });
                }
                Err(err) => {
                    let msg = err.to_string();
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:persona_evolve".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.personaEvolveFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: format!("persona_{}", Uuid::new_v4().simple()),
                        job_kind: HostJobKind::PersonaEvolve,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });
        Ok(())
    }


    pub fn enqueue_interest_generation_if_idle(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> bool {
        if self.is_storage_migration_running() {
            return false;
        }
        let cancel_rx = {
            let mut q = self
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() || q.running {
                return false;
            }
            q.running = true;
            q.queued_count = 0;
            q.last_error = None;
            q.stage = Some(format!("正在生成关注点（{}）", req.reason));
            let (cancel_tx, cancel_rx) = watch::channel(false);
            *self
                .cold_start_cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);
            cancel_rx
        };

        self.emit_interest_event(InterestGenerationPayload {
            kind: InterestGenEventKind::Started,
            stage: "corpus_scan".to_owned(),
            detail: format!("已自动启动关注点生成：{}", req.reason),
            completed: 0,
            total: 1,
            queued_count: 0,
            directions_count: 0,
            nodes_count: 0,
            interests_ready: self.has_interests_ready(),
            error: None,
        });
        let coord = Arc::clone(self);
        tokio::spawn(async move {
            run_interest_generation_loop(coord, req, Vec::new(), cancel_rx).await;
        });
        true
    }

    pub fn enqueue_interest_generation_background(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> bool {
        if self.is_storage_migration_running() {
            warn!(
                reason = %req.reason,
                "skipping background interest generation while storage directory migration is running"
            );
            return false;
        }
        let (spawn_cancel_rx, queued_count) = {
            let mut q = self
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return false;
            }
            if q.running {
                q.queued_count = q.queued_count.saturating_add(1);
                match q.pending.as_mut() {
                    Some(existing) => existing.merge_from(req.clone()),
                    None => q.pending = Some(req.clone()),
                }
                (None, q.queued_count)
            } else {
                q.running = true;
                q.queued_count = 0;
                q.last_error = None;
                q.stage = Some(format!("正在生成关注点（{}）", req.reason));
                let (cancel_tx, cancel_rx) = watch::channel(false);
                *self
                    .cold_start_cancel
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);
                (Some(cancel_rx), 0)
            }
        };

        if let Some(cancel_rx) = spawn_cancel_rx {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Started,
                stage: "corpus_scan".to_owned(),
                detail: format!("已自动启动关注点生成：{}", req.reason),
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
            let coord = Arc::clone(self);
            tokio::spawn(async move {
                run_interest_generation_loop(coord, req, Vec::new(), cancel_rx).await;
            });
            false
        } else {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Queued,
                stage: "interest_queue".to_owned(),
                detail: format!(
                    "关注点生成进行中，已加入后续更新队列（待执行 {queued_count} 项）：{}",
                    req.reason
                ),
                completed: 0,
                total: 1,
                queued_count,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
            true
        }
    }

    pub async fn enqueue_interest_generation_and_wait(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> Result<ColdStartResult, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再执行冷启动/关注点生成".to_owned());
        }
        let (tx, rx) = oneshot::channel();
        let (spawn_tx, queued_count) = {
            let mut q = self
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err("存储目录正在切换中，请稍后再执行冷启动/关注点生成".to_owned());
            }
            if q.running {
                q.queued_count = q.queued_count.saturating_add(1);
                match q.pending.as_mut() {
                    Some(existing) => existing.merge_from(req.clone()),
                    None => q.pending = Some(req.clone()),
                }
                q.waiters.push(tx);
                (None, q.queued_count)
            } else {
                q.running = true;
                q.queued_count = 0;
                q.last_error = None;
                q.stage = Some(format!("正在生成关注点（{}）", req.reason));
                let (cancel_tx, cancel_rx) = watch::channel(false);
                *self
                    .cold_start_cancel
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);
                (Some((tx, cancel_rx)), 0)
            }
        };

        if let Some((tx, cancel_rx)) = spawn_tx {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Started,
                stage: "corpus_scan".to_owned(),
                detail: format!("开始生成关注点：{}", req.reason),
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
            let coord = Arc::clone(self);
            tokio::spawn(async move {
                run_interest_generation_loop(coord, req, vec![tx], cancel_rx).await;
            });
        } else {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Queued,
                stage: "interest_queue".to_owned(),
                detail: format!(
                    "关注点生成进行中，已加入后续更新队列（待执行 {queued_count} 项）：{}",
                    req.reason
                ),
                completed: 0,
                total: 1,
                queued_count,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
        }

        rx.await.map_err(|_| "关注点生成任务已中断".to_owned())?
    }

}

async fn run_interest_generation_loop(
    coord: Arc<TaskCoordinator>,
    mut current_req: InterestGenTrigger,
    mut current_waiters: Vec<oneshot::Sender<Result<ColdStartResult, String>>>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut cancel_guard = Some(CancelSlotGuard {
        slot: Arc::clone(&coord.cold_start_cancel),
    });
    let mut pending_auto_chain = false;
    loop {
        let was_ready = coord.has_interests_ready();
        let persona_before = coord
            .db()
            .get_active_interest_persona()
            .ok()
            .flatten()
            .map(|r| r.version);
        let _ = coord.db().set_interest_inputs_dirty(false);
        pending_auto_chain |= current_req.auto_chain_collection;

        let settings = load_settings(&coord.paths()).unwrap_or_default();
        let mut merged_dirs = settings.corpus_dirs.clone();
        for dir in &current_req.corpus_dirs {
            if !merged_dirs.contains(dir) {
                merged_dirs.push(dir.clone());
            }
        }

        let bookmark_platforms = if current_req.include_bookmarks {
            if current_req.bookmark_platforms.is_empty() {
                settings.enabled_bookmark_platforms.clone()
            } else {
                current_req.bookmark_platforms.clone()
            }
        } else {
            Vec::new()
        };

        let max_bm = if current_req.max_bookmarks_per_platform > 0 {
            current_req
                .max_bookmarks_per_platform
                .clamp(1, MAX_BOOKMARKS_HARD_CAP)
        } else {
            settings
                .max_bookmarks_per_platform
                .clamp(1, MAX_BOOKMARKS_HARD_CAP)
        };

        let svc = coord.cold_start_service();
        let resume_job_id = if current_req.resume_incomplete {
            svc.find_best_resumable_job_id().ok().flatten()
        } else {
            None
        };

        let run_priority = if current_req.skip_wiki_seed {
            LlmPriority::WikiUpdater
        } else {
            LlmPriority::Foreground
        };
        let bookmark_platforms_used = bookmark_platforms.clone();
        let bm_report_slot: Mutex<Option<BookmarkSyncSummary>> = Mutex::new(None);
        let opts = ColdStartOptions {
            corpus_dirs: merged_dirs,
            bookmark_platforms,
            max_bookmarks_per_platform: max_bm,
            resume_job_id,
            skip_wiki_seed: current_req.skip_wiki_seed,
            ..Default::default()
        };

        let (prog_tx, mut prog_rx) = mpsc::channel::<SyncProgress>(256);
        let coord_prog = Arc::clone(&coord);
        let prog_forwarder = tokio::spawn(async move {
            while let Some(prog) = prog_rx.recv().await {
                let queued_count = {
                    let mut q = coord_prog
                        .interest_queue
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    q.stage = Some(prog.message.clone());
                    q.queued_count
                };
                coord_prog.emit_interest_event(InterestGenerationPayload {
                    kind: InterestGenEventKind::Progress,
                    stage: prog.stage,
                    detail: prog.message,
                    completed: prog.current as u32,
                    total: prog.total as u32,
                    queued_count,
                    directions_count: 0,
                    nodes_count: 0,
                    interests_ready: coord_prog.has_interests_ready(),
                    error: None,
                });
            }
        });

        let maybe_run_result = {
            let exec_fut = with_llm_priority(
                run_priority,
                svc.run_cold_start_with_progress_and_bookmark_report(
                    opts,
                    Some(prog_tx),
                    Some(&bm_report_slot),
                ),
            );
            tokio::pin!(exec_fut);
            tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => None,
                res = &mut exec_fut => Some(res.map_err(|e| e.to_string())),
            }
        };
        if maybe_run_result.is_none() {
            prog_forwarder.abort();
        }
        let _ = prog_forwarder.await;
        let bm_summary = bm_report_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(bm_summary) = bm_summary {
            if !bm_summary.synced_item_ids.is_empty() {
                let _ = coord
                    .submit_translation(TranslationTrigger::Collected(
                        TranslationSource::Bookmarks,
                    ))
                    .await;
            }
            let notify_auto = current_req.auto_chain_collection;
            if bm_summary.bridge_connected {
                coord.mark_chrome_bridge_connected();
                coord.set_chrome_unauthenticated_platforms_for_scope(
                    &bookmark_platforms_used,
                    &bm_summary.unauthenticated_platforms,
                    notify_auto,
                );
            } else if notify_auto {
                let src = crate::i18n::tr(
                    crate::i18n::active_locale(),
                    "shell.anomaly.chromeOffline.source.initialIcebreakBookmarks",
                );
                coord.record_chrome_bridge_offline_skip(&src);
            }
        }
        coord.emit_total_llm_failure_if_any();

        let Some(run_result) = maybe_run_result else {
            drop(cancel_guard.take());
            let _ = coord.db().set_interest_inputs_dirty(true);
            let _ = coord
                .db()
                .cancel_running_job_runs_by_kind("cold_start", "用户手动中断");
            let queued_waiters = {
                let mut q = coord
                    .interest_queue
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                q.running = false;
                q.pending = None;
                q.queued_count = 0;
                q.stage = None;
                q.last_error = None;
                std::mem::take(&mut q.waiters)
            };
            let cancel_msg = "已手动中断冷启动/关注点生成".to_owned();
            for tx in current_waiters.drain(..).chain(queued_waiters) {
                let _ = tx.send(Err(cancel_msg.clone()));
            }
            coord.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Cancelled,
                stage: "cancelled".to_owned(),
                detail: cancel_msg,
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: coord.has_interests_ready(),
                error: None,
            });
            break;
        };

        if let Ok(ref res) = run_result {
            if res.wiki_commits > 0 {
                let count_str = res.wiki_commits.to_string();
                coord.host_event.emit(HostEventMessage::WikiEvolved {
                    commit_oid: res.job_id.clone(),
                    summary: crate::i18n::tr_args(
                        crate::i18n::active_locale(),
                        "shell.wiki.coldStartEvolved",
                        &[("count", &count_str)],
                    ),
                    touched_pages: Vec::new(),
                    trigger_kind: "cold_start".to_owned(),
                });
            }
            coord.emit_persona_if_changed(persona_before);
        }

        let next_batch = {
            let mut q = coord
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(next_req) = q.pending.take() {
                let next_waiters = std::mem::take(&mut q.waiters);
                q.queued_count = 0;
                q.stage = Some(format!("执行队列中的关注点更新（{}）", next_req.reason));
                Some((next_req, next_waiters))
            } else {
                drop(cancel_guard.take());
                q.running = false;
                q.queued_count = 0;
                q.stage = None;
                match &run_result {
                    Ok(_) => {
                        q.last_completed_at = Some(Utc::now().to_rfc3339());
                        q.last_error = None;
                    }
                    Err(msg) => {
                        q.last_error = Some(msg.clone());
                    }
                }
                None
            }
        };

        for tx in current_waiters.drain(..) {
            let _ = tx.send(run_result.clone());
        }

        if let Some((next_req, next_waiters)) = next_batch {
            coord.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Started,
                stage: "corpus_scan".to_owned(),
                detail: format!(
                    "上一轮完成，开始处理队列中的关注点更新：{}",
                    next_req.reason
                ),
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: coord.has_interests_ready(),
                error: None,
            });
            current_req = next_req;
            current_waiters = next_waiters;
            continue;
        }

        match run_result {
            Ok(res) => {
                let ready = coord.has_interests_ready();
                let locale = crate::i18n::active_locale();
                let detail = if ready {
                    let directions = res.directions_count.to_string();
                    let nodes = res.interest_nodes_count.to_string();
                    if pending_auto_chain {
                        crate::i18n::tr_args(
                            locale,
                            "shell.interests.readyAutoChain",
                            &[("directions", &directions), ("nodes", &nodes)],
                        )
                    } else {
                        crate::i18n::tr_args(
                            locale,
                            "shell.interests.readyManual",
                            &[("directions", &directions), ("nodes", &nodes)],
                        )
                    }
                } else {
                    crate::i18n::tr(locale, "shell.interests.emptyResult")
                };
                coord.emit_interest_event(InterestGenerationPayload {
                    kind: InterestGenEventKind::Completed,
                    stage: "finalize".to_owned(),
                    detail,
                    completed: 1,
                    total: 1,
                    queued_count: 0,
                    directions_count: res.directions_count as u32,
                    nodes_count: res.interest_nodes_count as u32,
                    interests_ready: ready,
                    error: None,
                });
                if pending_auto_chain && ready {
                    let _ = coord.start_rss_sync_background(SyncTrigger::Scheduled, false);
                    let _ = coord.start_active_search_background(SyncTrigger::Scheduled, None);
                }
            }
            Err(msg) => {
                if was_ready {
                    let _ = coord.db().set_interest_inputs_dirty(true);
                }
                coord.host_event.emit(HostEventMessage::AnomalyNotification {
                    dedup_key: "track_failed:cold_start".to_owned(),
                    title: crate::i18n::tr(
                        crate::i18n::active_locale(),
                        "shell.anomaly.coldStartFailed.title",
                    ),
                    body: msg.clone(),
                });
                coord.emit_interest_event(InterestGenerationPayload {
                    kind: InterestGenEventKind::Failed,
                    stage: "interest_gen".to_owned(),
                    detail: msg.clone(),
                    completed: 0,
                    total: 1,
                    queued_count: 0,
                    directions_count: 0,
                    nodes_count: 0,
                    interests_ready: coord.has_interests_ready(),
                    error: Some(msg.clone()),
                });
                coord.host_event.emit(HostEventMessage::JobError {
                    job_id: format!("cold_{}", Uuid::new_v4().simple()),
                    job_kind: HostJobKind::ColdStart,
                    message: msg,
                    recoverable: true,
                });
            }
        }
        break;
    }
}

