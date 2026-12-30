//! Four-tier background content translation queue, backoff state machine, and worker loop.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use free_translate::{CancellationToken, TranslateError};
use ideadig_core::{
    ContentTranslator, QUEUE_CONSECUTIVE_FAILURE_LIMIT, QueueEntry, QueueItemOutcome,
    TranslationQueue, TranslationSource, TranslationTier, UnitItemOutcome, item_translation_need,
    probe_free_translator,
};
use tokio::sync::Notify;
use tracing::warn;
use uuid::Uuid;

use super::TaskCoordinator;
use crate::commands::{
    ContentTranslationEvent, ContentTranslationPhase, ContentTranslationStatus,
    TranslationTierCounts, TranslationTierDto,
};
use crate::host_event::HostEventMessage;

/// Cooldown duration (seconds) after free translation service unavailability.
pub const QUEUE_UNAVAILABLE_BACKOFF_SECS: i64 = 300;
const TRANSLATION_UI_REFRESH_EVERY: usize = 5;
const TRANSLATION_UI_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(3);

/// Trigger reason supplied to [`TaskCoordinator::submit_translation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationTrigger {
    Startup,
    SchedulerTick,
    FreeServiceRecovered,
    Manual,
    Collected(TranslationSource),
}

/// Outcome returned by [`TaskCoordinator::submit_translation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranslationSubmitResult {
    pub pending: u32,
    pub started: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum TranslationPhase {
    #[default]
    Idle,
    Running,
    Backoff {
        until: DateTime<Utc>,
    },
    Paused,
    Done,
}

#[derive(Default)]
pub(super) struct TranslationTrack {
    queue: TranslationQueue,
    phase: TranslationPhase,
    worker_alive: bool,
    worker_gen: u64,
    status_seq: u32,
    evict_gen: [u64; 3],
    unflushed_translated: usize,
    run_id: Option<String>,
    failed_ids: HashSet<String>,
    run_cancel: Option<CancellationToken>,
    unit_cancel: Option<(TranslationSource, CancellationToken)>,
}

pub(super) type TranslationScanGate = (Arc<Notify>, Arc<Barrier>);

fn source_index(source: TranslationSource) -> usize {
    match source {
        TranslationSource::ActiveSearch => 0,
        TranslationSource::Rss => 1,
        TranslationSource::Bookmarks => 2,
    }
}

fn feed_item_source(row: &ideadig_core::FeedItemRow) -> TranslationSource {
    if row.is_bookmark {
        TranslationSource::Bookmarks
    } else if row.platform == "rss" {
        TranslationSource::Rss
    } else {
        TranslationSource::ActiveSearch
    }
}

fn tier_to_dto(tier: TranslationTier) -> TranslationTierDto {
    match tier {
        TranslationTier::ActiveSearch => TranslationTierDto::ActiveSearch,
        TranslationTier::RssPool => TranslationTierDto::RssPool,
        TranslationTier::Bookmarks => TranslationTierDto::Bookmarks,
        TranslationTier::RssRest => TranslationTierDto::RssRest,
    }
}

fn source_label(source: TranslationSource) -> &'static str {
    match source {
        TranslationSource::ActiveSearch => "主动搜索",
        TranslationSource::Rss => "RSS",
        TranslationSource::Bookmarks => "外部收藏",
    }
}

fn format_current_title(first_title: &str, len: usize) -> String {
    if len > 1 {
        format!("《{first_title}》等 {len} 条标题")
    } else {
        first_title.to_owned()
    }
}

fn sum_remaining(rem: &ideadig_core::TierCounts) -> u32 {
    rem.active_search
        .saturating_add(rem.rss_pool)
        .saturating_add(rem.bookmarks)
        .saturating_add(rem.rss_rest)
}

impl TranslationTrack {
    fn snapshot(&self) -> ContentTranslationStatus {
        let (phase, backoff_until) = match self.phase {
            TranslationPhase::Idle => (ContentTranslationPhase::Idle, None),
            TranslationPhase::Running => (ContentTranslationPhase::Running, None),
            TranslationPhase::Backoff { until } => {
                (ContentTranslationPhase::Backoff, Some(until.to_rfc3339()))
            }
            TranslationPhase::Paused => (ContentTranslationPhase::Paused, None),
            TranslationPhase::Done => (ContentTranslationPhase::Done, None),
        };
        let stats = self.queue.stats();
        let rem = self.queue.remaining();
        let (active_tier, current_title) = if matches!(self.phase, TranslationPhase::Running) {
            self.queue
                .in_flight()
                .map(|(tier, title, len)| {
                    (
                        Some(tier_to_dto(tier)),
                        Some(format_current_title(title, len)),
                    )
                })
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        ContentTranslationStatus {
            seq: self.status_seq,
            phase,
            run_id: self.run_id.clone(),
            completed: stats.completed,
            total: stats.total,
            succeeded: stats.succeeded,
            failed: stats.failed,
            active_tier,
            current_title,
            remaining: TranslationTierCounts {
                active_search: rem.active_search,
                rss_pool: rem.rss_pool,
                bookmarks: rem.bookmarks,
                rss_rest: rem.rss_rest,
            },
            backoff_until,
        }
    }

    fn take_event_snapshot(&mut self) -> ContentTranslationStatus {
        self.status_seq = self.status_seq.wrapping_add(1);
        self.snapshot()
    }

    fn take_cancels(&mut self) -> Vec<CancellationToken> {
        let mut out = Vec::new();
        if let Some(tok) = self.run_cancel.take() {
            out.push(tok);
        }
        if let Some((_, tok)) = self.unit_cancel.take() {
            out.push(tok);
        }
        out
    }
}


impl TaskCoordinator {
    pub fn translation_snapshot(&self) -> ContentTranslationStatus {
        self.translation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot()
    }

    pub fn pause_translation(&self) -> u32 {
        let (cleared, cancels, flush_feed, snap) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            t.worker_gen = t.worker_gen.wrapping_add(1);
            t.worker_alive = false;
            let queued = sum_remaining(&t.queue.remaining());
            let inflight = t.queue.in_flight().map_or(0, |(_, _, n)| n as u32);
            let cleared = queued.saturating_add(inflight);
            t.queue.clear();
            t.queue.end_run();
            t.phase = TranslationPhase::Paused;
            let flush_feed = t.unflushed_translated > 0 || inflight > 0;
            t.unflushed_translated = 0;
            let cancels = t.take_cancels();
            (cleared, cancels, flush_feed, t.take_event_snapshot())
        };
        for tok in cancels {
            tok.cancel();
        }
        if flush_feed {
            self.host_event.emit(HostEventMessage::FeedTitlesTranslated);
        }
        self.emit_translation_event(
            "tq_paused",
            format!("已中断内容翻译，清空 {cleared} 篇待译"),
            "info",
            snap,
        );
        cleared
    }

    pub fn evict_translation_source(&self, source: TranslationSource) -> u32 {
        let (removed, cancel_tok, snap) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            let idx = source_index(source);
            t.evict_gen[idx] = t.evict_gen[idx].wrapping_add(1);
            let removed = t.queue.evict_source(source);
            let cancel_tok = if t.unit_cancel.as_ref().is_some_and(|(s, _)| *s == source) {
                t.unit_cancel.take().map(|(_, tok)| tok)
            } else {
                None
            };
            let snap = (removed > 0 || cancel_tok.is_some()).then(|| t.take_event_snapshot());
            (removed, cancel_tok, snap)
        };
        let cancelled_inflight = cancel_tok.is_some();
        if let Some(tok) = cancel_tok {
            tok.cancel();
        }
        if let Some(snap) = snap {
            let label = source_label(source);
            let detail = if cancelled_inflight {
                format!("{label} 已清除，移出 {removed} 篇待译并取消当前在途单元")
            } else {
                format!("{label} 已清除，移出 {removed} 篇待译")
            };
            self.emit_translation_event("tq_evicted", detail, "info", snap);
        }
        removed
    }

    pub fn cancel_translation_queue(&self) {
        self.cancel_translation_queue_internal(false);
    }

    pub fn cancel_translation_queue_for_migration(&self) {
        self.cancel_translation_queue_internal(true);
    }

    fn cancel_translation_queue_internal(&self, preserve_paused: bool) {
        let (cancels, flush_feed, snap) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            t.worker_gen = t.worker_gen.wrapping_add(1);
            t.worker_alive = false;
            let had_inflight = t.queue.in_flight().is_some();
            t.queue.clear();
            t.queue.end_run();
            if !(preserve_paused && matches!(t.phase, TranslationPhase::Paused)) {
                t.phase = TranslationPhase::Idle;
            }
            let flush_feed = t.unflushed_translated > 0 || had_inflight;
            t.unflushed_translated = 0;
            let cancels = t.take_cancels();
            (cancels, flush_feed, t.take_event_snapshot())
        };
        for tok in cancels {
            tok.cancel();
        }
        if flush_feed {
            self.host_event.emit(HostEventMessage::FeedTitlesTranslated);
        }
        self.emit_translation_event("tq_cancelled", "已取消内容翻译并清空队列".to_owned(), "info", snap);
    }

    pub async fn submit_translation(
        self: &Arc<Self>,
        trigger: TranslationTrigger,
    ) -> Result<TranslationSubmitResult, String> {
        self.submit_translation_inner(trigger, None).await
    }

    pub(super) async fn submit_translation_inner(
        self: &Arc<Self>,
        trigger: TranslationTrigger,
        scheduler_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<TranslationSubmitResult, String> {
        if scheduler_cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Ok(TranslationSubmitResult {
                pending: 0,
                started: false,
            });
        }
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再翻译".to_owned());
        }

        let (gen_before, evict_gen_before, phase_before, stats_before, exclude_ids, tiers, old_cancels) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            if scheduler_cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return Ok(TranslationSubmitResult {
                    pending: 0,
                    started: false,
                });
            }
            let phase_before = t.phase.clone();
            let stats_before = t.queue.stats().clone();
            let mut old_cancels = Vec::new();
            match trigger {
                TranslationTrigger::Startup => {
                    t.worker_gen = t.worker_gen.wrapping_add(1);
                    t.worker_alive = false;
                    old_cancels = t.take_cancels();
                    t.queue = TranslationQueue::default();
                    t.unflushed_translated = 0;
                    t.failed_ids.clear();
                    t.run_id = None;
                    t.phase = TranslationPhase::Idle;
                }
                TranslationTrigger::SchedulerTick => {
                    if matches!(t.phase, TranslationPhase::Paused) {
                        return Ok(TranslationSubmitResult {
                            pending: 0,
                            started: false,
                        });
                    }
                    if let TranslationPhase::Backoff { until } = t.phase {
                        if Utc::now() < until {
                            return Ok(TranslationSubmitResult {
                                pending: sum_remaining(&t.queue.remaining()),
                                started: false,
                            });
                        }
                        t.phase = TranslationPhase::Idle;
                    }
                    if t.worker_alive {
                        return Ok(TranslationSubmitResult {
                            pending: sum_remaining(&t.queue.remaining()),
                            started: false,
                        });
                    }
                }
                TranslationTrigger::FreeServiceRecovered | TranslationTrigger::Manual => {
                    if matches!(
                        t.phase,
                        TranslationPhase::Paused | TranslationPhase::Backoff { .. }
                    ) {
                        t.phase = TranslationPhase::Idle;
                    }
                    t.failed_ids.clear();
                }
                TranslationTrigger::Collected(_) => {
                    if matches!(t.phase, TranslationPhase::Paused) {
                        t.phase = TranslationPhase::Idle;
                    }
                }
            }
            let tiers = match trigger {
                TranslationTrigger::Collected(src) => src.tiers(),
                _ => &TranslationTier::ALL,
            };
            (
                t.worker_gen,
                t.evict_gen,
                phase_before,
                stats_before,
                t.failed_ids.clone(),
                tiers,
                old_cancels,
            )
        };
        for tok in old_cancels {
            tok.cancel();
        }

        let db = self.db();
        let tiers_vec = tiers.to_vec();
        let scan_gate = self
            .translation_scan_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let scanned = tokio::task::spawn_blocking(
            move || -> Result<Vec<(TranslationTier, Vec<QueueEntry>)>, String> {
                let mut out = Vec::with_capacity(tiers_vec.len());
                for tier in tiers_vec {
                    let entries = db
                        .list_untranslated_items(tier, &exclude_ids)
                        .map_err(|e| e.to_string())?;
                    out.push((tier, entries));
                }
                if let Some((entered, release)) = scan_gate {
                    entered.notify_waiters();
                    release.wait();
                }
                Ok(out)
            },
        )
        .await
        .map_err(|e| e.to_string())??;

        let (
            pending,
            spawn_ctx,
            queued_notices,
            emit_run_start,
            emit_idle,
            emit_phase_reset,
            snap,
        ) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            if t.worker_gen != gen_before
                || self.is_storage_migration_running()
                || scheduler_cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return Ok(TranslationSubmitResult {
                    pending: 0,
                    started: false,
                });
            }
            let mut queued_notices = Vec::new();
            for (tier, mut entries) in scanned {
                let src_idx = source_index(tier.source());
                if t.evict_gen[src_idx] != evict_gen_before[src_idx] {
                    continue;
                }
                entries.retain(|e| !t.failed_ids.contains(&e.id));
                if entries.is_empty() {
                    continue;
                }
                let added = t.queue.submit(tier, entries);
                if added > 0 {
                    queued_notices.push((tier, added, sum_remaining(&t.queue.remaining())));
                }
            }
            let pending = sum_remaining(&t.queue.remaining());
            let can_start =
                !matches!(t.phase, TranslationPhase::Backoff { .. } | TranslationPhase::Paused);
            let mut spawn_ctx = None;
            let mut emit_idle = false;
            if pending > 0 && can_start && !t.worker_alive {
                t.queue.begin_run();
                t.run_id = Some(format!("tq_{}", Uuid::new_v4().simple()));
                let run_cancel = CancellationToken::new();
                t.run_cancel = Some(run_cancel.clone());
                t.phase = TranslationPhase::Running;
                t.worker_alive = true;
                spawn_ctx = Some((t.worker_gen, run_cancel));
            } else if pending == 0
                && !t.worker_alive
                && matches!(trigger, TranslationTrigger::Manual)
            {
                emit_idle = true;
            }
            let emit_run_start = spawn_ctx.is_some() && queued_notices.is_empty();
            let emit_phase_reset = (t.phase != phase_before || *t.queue.stats() != stats_before)
                && queued_notices.is_empty()
                && !emit_run_start
                && !emit_idle
                && spawn_ctx.is_none();
            let snap = (!queued_notices.is_empty()
                || emit_run_start
                || emit_idle
                || emit_phase_reset)
                .then(|| t.take_event_snapshot());
            (
                pending,
                spawn_ctx,
                queued_notices,
                emit_run_start,
                emit_idle,
                emit_phase_reset,
                snap,
            )
        };

        if let Some(status) = snap {
            for (tier, added, q_total) in queued_notices {
                self.emit_translation_event(
                    "tq_enqueue",
                    format!(
                        "{}提交 {} 篇待译（P{}），队列共 {} 篇",
                        tier.label(),
                        added,
                        tier as u8,
                        q_total
                    ),
                    "info",
                    status.clone(),
                );
            }
            if emit_run_start {
                self.emit_translation_event(
                    "tq_probe",
                    format!("恢复翻译队列（共 {pending} 篇待译），正在探测免费翻译服务连通性"),
                    "info",
                    status,
                );
            } else if emit_idle {
                self.emit_translation_event("tq_idle", "已全部翻译".to_owned(), "info", status);
            } else if emit_phase_reset {
                self.emit_translation_event(
                    "tq_idle",
                    "已恢复空闲，暂无待译内容".to_owned(),
                    "info",
                    status,
                );
            }
        }

        let started = spawn_ctx.is_some();
        if let Some((my_gen, run_cancel)) = spawn_ctx {
            tokio::spawn(run_translation_worker(Arc::clone(self), my_gen, run_cancel));
        }

        Ok(TranslationSubmitResult { pending, started })
    }

    fn emit_translation_event(
        &self,
        stage: &str,
        detail: String,
        level: &str,
        status: ContentTranslationStatus,
    ) {
        self.host_event
            .emit(HostEventMessage::ContentTranslation(ContentTranslationEvent {
                stage: stage.to_owned(),
                detail,
                level: level.to_owned(),
                status,
            }));
    }

}

fn enter_translation_backoff(coord: &TaskCoordinator, my_gen: u64, err_msg: &str) {
    let maybe_ev = {
        let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
        if t.worker_gen != my_gen {
            return;
        }
        let until = Utc::now() + ChronoDuration::seconds(QUEUE_UNAVAILABLE_BACKOFF_SECS);
        t.queue.end_run();
        t.phase = TranslationPhase::Backoff { until };
        t.worker_alive = false;
        t.run_cancel = None;
        t.unit_cancel = None;
        let flush_feed = t.unflushed_translated > 0;
        t.unflushed_translated = 0;
        let detail = format!(
            "免费翻译服务不可用（{err_msg}），冷却至 {}（5 分钟后重试）",
            until.with_timezone(&Local).format("%H:%M")
        );
        Some((detail, flush_feed, t.take_event_snapshot()))
    };
    if let Some((detail, flush_feed, snap)) = maybe_ev {
        if flush_feed {
            coord.host_event.emit(HostEventMessage::FeedTitlesTranslated);
        }
        coord.emit_translation_event("tq_backoff", detail, "warn", snap);
    }
}

async fn run_translation_worker(
    coord: Arc<TaskCoordinator>,
    my_gen: u64,
    run_cancel: CancellationToken,
) {
    let initial_ft = Arc::clone(
        &coord
            .free_translator
            .read()
            .unwrap_or_else(|p| p.into_inner()),
    );
    match probe_free_translator(&initial_ft, Some(run_cancel.clone())).await {
        Ok(()) => {
            let snap = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    return;
                }
                t.take_event_snapshot()
            };
            coord.emit_translation_event(
                "tq_probe",
                "免费翻译服务连通性正常".to_owned(),
                "info",
                snap,
            );
        }
        Err(TranslateError::Cancelled) => return,
        Err(err) => {
            let err_msg = err.to_string();
            let probe_snap = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    return;
                }
                t.take_event_snapshot()
            };
            coord.emit_translation_event(
                "tq_probe",
                format!("免费翻译服务连通性探测失败：{err_msg}"),
                "warn",
                probe_snap,
            );
            enter_translation_backoff(&coord, my_gen, &err_msg);
            return;
        }
    }

    let mut consecutive_failed_units: usize = 0;
    let mut last_feed_emit = Instant::now();

    loop {
        let (unit, unit_cancel, start_ev) = {
            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
            if t.worker_gen != my_gen {
                return;
            }
            let Some(unit) = t.queue.next_unit() else {
                t.queue.end_run();
                t.phase = TranslationPhase::Done;
                t.worker_alive = false;
                t.run_cancel = None;
                t.unit_cancel = None;
                let flush_feed = t.unflushed_translated > 0;
                t.unflushed_translated = 0;
                let stats = t.queue.stats().clone();
                let snap = t.take_event_snapshot();
                drop(t);
                if flush_feed {
                    coord.host_event.emit(HostEventMessage::FeedTitlesTranslated);
                }
                coord.emit_translation_event(
                    "tq_completed",
                    format!("本轮完成：成功 {}，失败 {}", stats.succeeded, stats.failed),
                    "info",
                    snap,
                );
                return;
            };
            let unit_cancel = run_cancel.child_token();
            t.unit_cancel = Some((unit.tier.source(), unit_cancel.clone()));
            let start_ev = if let Some(prev) = unit.preempted_from {
                (
                    "tq_preempt",
                    format!("[{}] 插队，暂停 [{}]", unit.tier.label(), prev.label()),
                    t.take_event_snapshot(),
                )
            } else {
                let label = format_current_title(&unit.entries[0].title, unit.entries.len());
                (
                    "tq_start",
                    format!("[{}] 开始翻译：{label}", unit.tier.label()),
                    t.take_event_snapshot(),
                )
            };
            (unit, unit_cancel, start_ev)
        };
        coord.emit_translation_event(start_ev.0, start_ev.1, "info", start_ev.2);

        let db = coord.db();
        let reread_db = Arc::clone(&db);
        let ids: Vec<String> = unit.entries.iter().map(|e| e.id.clone()).collect();
        let reread_rows = match tokio::task::spawn_blocking(move || {
            ids.into_iter()
                .map(|id| {
                    let row = reread_db.get_feed_item(&id).ok().flatten();
                    (id, row)
                })
                .collect::<Vec<_>>()
        })
        .await
        {
            Ok(rows) => rows,
            Err(err) => {
                warn!("translation worker reread task panicked: {err}");
                Vec::new()
            }
        };

        let is_title_only_batch = unit.entries[0].title_only;
        let expected_source = unit.tier.source();
        let mut title_only_rows = Vec::new();
        let mut body_rows = Vec::new();
        let mut outcome_map: HashMap<String, QueueItemOutcome> = HashMap::new();
        for (id, maybe_row) in reread_rows {
            match maybe_row {
                Some(row) if feed_item_source(&row) == expected_source => {
                    let need = item_translation_need(&row);
                    if need.needs_body {
                        body_rows.push(row);
                    } else if need.needs_title {
                        title_only_rows.push(row);
                    } else {
                        outcome_map.insert(id, QueueItemOutcome::Skipped);
                    }
                }
                _ => {
                    outcome_map.insert(id, QueueItemOutcome::Skipped);
                }
            }
        }

        let mut cancelled_in_unit = unit_cancel.is_cancelled();
        if !cancelled_in_unit && (!title_only_rows.is_empty() || !body_rows.is_empty()) {
            let ft = Arc::clone(
                &coord
                    .free_translator
                    .read()
                    .unwrap_or_else(|p| p.into_inner()),
            );
            let translator = ContentTranslator::free_only(ft);
            if !title_only_rows.is_empty() {
                for (id, out) in translator
                    .translate_queue_titles(&db, &title_only_rows, unit_cancel.clone())
                    .await
                {
                    if matches!(out, QueueItemOutcome::Cancelled) {
                        cancelled_in_unit = true;
                        break;
                    }
                    outcome_map.insert(id, out);
                }
            }
            if !cancelled_in_unit {
                for row in &body_rows {
                    let out = translator
                        .translate_queue_body(&db, row, unit_cancel.clone())
                        .await;
                    if matches!(out, QueueItemOutcome::Cancelled) {
                        cancelled_in_unit = true;
                        break;
                    }
                    outcome_map.insert(row.id.clone(), out);
                }
            }
        }

        if cancelled_in_unit || unit_cancel.is_cancelled() {
            let should_exit = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    true
                } else {
                    t.unit_cancel = None;
                    t.queue.abort_unit();
                    false
                }
            };
            if should_exit {
                return;
            }
            continue;
        }

        let mut unit_outcomes = Vec::with_capacity(unit.entries.len());
        let mut unit_translated = 0usize;
        let mut unit_failed = 0usize;
        let mut unit_skipped = 0usize;
        let mut first_err: Option<String> = None;
        let mut new_failed_ids = Vec::new();
        for entry in &unit.entries {
            match outcome_map
                .remove(&entry.id)
                .unwrap_or(QueueItemOutcome::Skipped)
            {
                QueueItemOutcome::Translated => {
                    unit_outcomes.push(UnitItemOutcome::Translated);
                    unit_translated += 1;
                }
                QueueItemOutcome::Failed(msg) => {
                    unit_outcomes.push(UnitItemOutcome::Failed);
                    unit_failed += 1;
                    new_failed_ids.push(entry.id.clone());
                    if first_err.is_none() {
                        first_err = Some(msg);
                    }
                }
                QueueItemOutcome::Skipped => {
                    unit_outcomes.push(UnitItemOutcome::Skipped);
                    unit_skipped += 1;
                }
                QueueItemOutcome::Cancelled => {
                    cancelled_in_unit = true;
                    break;
                }
            }
        }
        if cancelled_in_unit {
            let should_exit = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    true
                } else {
                    t.unit_cancel = None;
                    t.queue.abort_unit();
                    false
                }
            };
            if should_exit {
                return;
            }
            continue;
        }

        let (emit_feed_refresh, snap) = {
            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
            if t.worker_gen != my_gen {
                return;
            }
            t.unit_cancel = None;
            t.queue.finish_unit(&unit_outcomes);
            for fid in new_failed_ids {
                t.failed_ids.insert(fid);
            }
            t.unflushed_translated += unit_translated;
            let emit_feed_refresh = t.unflushed_translated >= TRANSLATION_UI_REFRESH_EVERY
                || (t.unflushed_translated > 0
                    && last_feed_emit.elapsed() >= TRANSLATION_UI_REFRESH_MIN_INTERVAL);
            if emit_feed_refresh {
                t.unflushed_translated = 0;
            }
            let snap = if unit_translated > 0 || unit_failed > 0 {
                Some(t.take_event_snapshot())
            } else {
                None
            };
            (emit_feed_refresh, snap)
        };

        if let Some(snap) = snap {
            if unit_translated > 0 {
                if is_title_only_batch {
                    coord.emit_translation_event(
                        "tq_titles",
                        format!(
                            "[{}] 标题批完成：成功 {} / 失败 {} / 跳过 {}",
                            unit.tier.label(),
                            unit_translated,
                            unit_failed,
                            unit_skipped
                        ),
                        "info",
                        snap.clone(),
                    );
                } else {
                    coord.emit_translation_event(
                        "tq_item",
                        format!("[{}] 已完成《{}》", unit.tier.label(), unit.entries[0].title),
                        "info",
                        snap.clone(),
                    );
                }
            }
            if unit_failed > 0 {
                coord.emit_translation_event(
                    "tq_failed",
                    format!(
                        "[{}] 翻译失败 {} 条：{}",
                        unit.tier.label(),
                        unit_failed,
                        first_err.unwrap_or_default()
                    ),
                    "warn",
                    snap,
                );
            }
        }
        if emit_feed_refresh {
            coord.host_event.emit(HostEventMessage::FeedTitlesTranslated);
            last_feed_emit = Instant::now();
        }

        if unit_failed > 0 && unit_translated == 0 {
            consecutive_failed_units += 1;
            if consecutive_failed_units >= QUEUE_CONSECUTIVE_FAILURE_LIMIT {
                let ft = Arc::clone(
                    &coord
                        .free_translator
                        .read()
                        .unwrap_or_else(|p| p.into_inner()),
                );
                match probe_free_translator(&ft, Some(run_cancel.clone())).await {
                    Ok(()) => {
                        let probe_snap = {
                            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                            if t.worker_gen != my_gen {
                                return;
                            }
                            t.take_event_snapshot()
                        };
                        coord.emit_translation_event(
                            "tq_probe",
                            "连续失败后复探免费翻译服务连通性正常".to_owned(),
                            "info",
                            probe_snap,
                        );
                        consecutive_failed_units = 0;
                    }
                    Err(TranslateError::Cancelled) => return,
                    Err(err) => {
                        let err_msg = err.to_string();
                        let probe_snap = {
                            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                            if t.worker_gen != my_gen {
                                return;
                            }
                            t.take_event_snapshot()
                        };
                        coord.emit_translation_event(
                            "tq_probe",
                            format!("连续失败后复探免费翻译服务失败：{err_msg}"),
                            "warn",
                            probe_snap,
                        );
                        enter_translation_backoff(&coord, my_gen, &err_msg);
                        return;
                    }
                }
            }
        } else {
            consecutive_failed_units = 0;
        }
    }
}
