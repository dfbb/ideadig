//! Daily background scheduler with cron/time matching, startup catch-up detection, and cancellation.

use std::future::Future;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cron::Schedule;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::daily_sync::SyncTrigger;
use crate::db::Database;
use crate::error::{CoreError, Result};

/// Quiet buffer applied after app launch and after system sleep/wake jumps.
pub const STARTUP_WAKE_QUIET_DELAY: Duration = Duration::from_secs(300);
/// Poll interval for the background multi-track orchestrator loop.
pub const ORCHESTRATOR_TICK_INTERVAL: Duration = Duration::from_secs(30);
/// Wall-clock jump between consecutive orchestrator ticks treated as sleep/wake.
pub const SLEEP_WAKE_JUMP_THRESHOLD: ChronoDuration = ChronoDuration::seconds(120);
/// Minimum cooldown between automatic steady-state interest rebuilds.
pub const INTEREST_REBUILD_COOLDOWN: ChronoDuration = ChronoDuration::days(7);

/// Pure state snapshot fed into [`evaluate_orchestrator_tick`] and [`compute_next_scheduled_run`].
#[derive(Debug, Clone)]
pub struct OrchestratorSnapshot {
    pub now: DateTime<Utc>,
    pub in_quiet_window: bool,
    pub storage_migrating: bool,
    pub main_llm_usable: bool,
    pub interests_ready: bool,
    pub can_icebreak: bool,
    pub has_bookmark_platforms: bool,
    pub has_active_search_platforms: bool,
    pub interest_gen_running: bool,
    pub rss_running: bool,
    pub active_search_running: bool,
    pub bookmark_running: bool,
    pub interest_inputs_dirty: bool,
    pub rss_interval_mins: u32,
    pub bookmark_interval_mins: u32,
    pub active_search_schedule_mins: u32,
    pub last_rss_at: Option<DateTime<Utc>>,
    pub last_bookmark_at: Option<DateTime<Utc>>,
    pub last_active_search_at: Option<DateTime<Utc>>,
    pub last_cold_start_at: Option<DateTime<Utc>>,
}

/// Actions selected by [`evaluate_orchestrator_tick`] for a single heartbeat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrchestratorActions {
    pub start_icebreaker: bool,
    pub start_bookmark_sync: bool,
    pub start_interest_rebuild_7d: bool,
    pub start_rss_sync: bool,
    pub start_active_search: bool,
}

fn is_due(now: DateTime<Utc>, last_run_at: Option<DateTime<Utc>>, interval_mins: u32) -> bool {
    interval_mins > 0
        && last_run_at.is_none_or(|t| now - t >= ChronoDuration::minutes(i64::from(interval_mins)))
}

/// Evaluates which background tracks should launch on the current orchestrator tick.
pub fn evaluate_orchestrator_tick(snapshot: &OrchestratorSnapshot) -> OrchestratorActions {
    if snapshot.in_quiet_window || snapshot.storage_migrating {
        return OrchestratorActions::default();
    }

    if !snapshot.interests_ready {
        let start_icebreaker = !snapshot.interest_gen_running
            && snapshot.main_llm_usable
            && snapshot.interest_inputs_dirty
            && snapshot.can_icebreak;
        return OrchestratorActions {
            start_icebreaker,
            ..Default::default()
        };
    }

    let start_bookmark_sync = snapshot.has_bookmark_platforms
        && !snapshot.bookmark_running
        && snapshot.bookmark_interval_mins > 0
        && is_due(
            snapshot.now,
            snapshot.last_bookmark_at,
            snapshot.bookmark_interval_mins,
        );

    let start_interest_rebuild_7d = snapshot.main_llm_usable
        && !snapshot.interest_gen_running
        && snapshot.interest_inputs_dirty
        && snapshot
            .last_cold_start_at
            .is_none_or(|t| snapshot.now - t >= INTEREST_REBUILD_COOLDOWN);

    let start_rss_sync = !snapshot.rss_running
        && snapshot.rss_interval_mins > 0
        && is_due(snapshot.now, snapshot.last_rss_at, snapshot.rss_interval_mins);

    let start_active_search = snapshot.has_active_search_platforms
        && snapshot.main_llm_usable
        && !snapshot.active_search_running
        && !snapshot.interest_gen_running
        && !start_interest_rebuild_7d
        && snapshot.active_search_schedule_mins > 0
        && is_due(
            snapshot.now,
            snapshot.last_active_search_at,
            snapshot.active_search_schedule_mins,
        );

    OrchestratorActions {
        start_icebreaker: false,
        start_bookmark_sync,
        start_interest_rebuild_7d,
        start_rss_sync,
        start_active_search,
    }
}

/// Computes the earliest upcoming automatic fire timestamp across enabled tracks,
/// clamped to `>= max(snapshot.now, quiet_until_utc)`.
pub fn compute_next_scheduled_run(
    snapshot: &OrchestratorSnapshot,
    quiet_until_utc: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let earliest = quiet_until_utc.map_or(snapshot.now, |q| q.max(snapshot.now));

    if !snapshot.interests_ready {
        return (snapshot.main_llm_usable
            && snapshot.interest_inputs_dirty
            && snapshot.can_icebreak)
            .then_some(earliest);
    }

    let mut candidates = Vec::with_capacity(4);
    if snapshot.rss_interval_mins > 0 {
        let next = snapshot
            .last_rss_at
            .map_or(snapshot.now, |t| {
                t + ChronoDuration::minutes(i64::from(snapshot.rss_interval_mins))
            })
            .max(earliest);
        candidates.push(next);
    }
    if snapshot.has_bookmark_platforms && snapshot.bookmark_interval_mins > 0 {
        let next = snapshot
            .last_bookmark_at
            .map_or(snapshot.now, |t| {
                t + ChronoDuration::minutes(i64::from(snapshot.bookmark_interval_mins))
            })
            .max(earliest);
        candidates.push(next);
    }
    if snapshot.has_active_search_platforms
        && snapshot.main_llm_usable
        && snapshot.active_search_schedule_mins > 0
    {
        let next = snapshot
            .last_active_search_at
            .map_or(snapshot.now, |t| {
                t + ChronoDuration::minutes(i64::from(snapshot.active_search_schedule_mins))
            })
            .max(earliest);
        candidates.push(next);
    }
    if snapshot.main_llm_usable && snapshot.interest_inputs_dirty {
        let next = snapshot
            .last_cold_start_at
            .map_or(snapshot.now, |t| t + INTEREST_REBUILD_COOLDOWN)
            .max(earliest);
        candidates.push(next);
    }

    candidates.into_iter().min()
}

/// Parses a 6/7-field cron expression or falls back to a `HH:MM` daily time (`"0 <mm> <hh> * * *"`).
pub fn parse_schedule(schedule_cron: &str, daily_time: &str) -> Result<Schedule> {
    let trimmed_cron = schedule_cron.trim();
    if !trimmed_cron.is_empty()
        && let Ok(schedule) = Schedule::from_str(trimmed_cron)
    {
        return Ok(schedule);
    }

    let expr = daily_time_to_cron(daily_time)?;
    Schedule::from_str(&expr)
        .map_err(|e| CoreError::Config(format!("invalid schedule `{expr}`: {e}")))
}

/// Converts `"HH:MM"` into a 6-field UTC cron expression `"0 <mm> <hh> * * *"`.
pub fn daily_time_to_cron(daily_time: &str) -> Result<String> {
    let parts: Vec<&str> = daily_time.trim().split(':').collect();
    if parts.len() != 2 {
        return Err(CoreError::Config(format!(
            "invalid daily_time `{daily_time}`, expected HH:MM"
        )));
    }
    let hour: u32 = parts[0]
        .parse()
        .map_err(|_| CoreError::Config(format!("invalid hour in daily_time `{daily_time}`")))?;
    let minute: u32 = parts[1]
        .parse()
        .map_err(|_| CoreError::Config(format!("invalid minute in daily_time `{daily_time}`")))?;
    if hour > 23 || minute > 59 {
        return Err(CoreError::Config(format!(
            "out-of-range daily_time `{daily_time}`"
        )));
    }
    Ok(format!("0 {minute} {hour} * * *"))
}

/// Computes the next scheduled UTC instant strictly after `after`.
pub fn next_run_after(
    schedule_cron: &str,
    daily_time: &str,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>> {
    let schedule = parse_schedule(schedule_cron, daily_time)?;
    schedule
        .after(&after)
        .next()
        .ok_or_else(|| CoreError::Config("schedule produced no upcoming fire time".to_owned()))
}

/// Finds the most recent scheduled slot at or before `now` within the last 48 hours.
pub fn most_recent_slot(
    schedule_cron: &str,
    daily_time: &str,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>> {
    let schedule = parse_schedule(schedule_cron, daily_time)?;
    let window_start = now - ChronoDuration::hours(48);
    let mut latest = None;
    for ts in schedule.after(&window_start) {
        if ts > now {
            break;
        }
        latest = Some(ts);
    }
    Ok(latest)
}

/// Returns `true` if a scheduled slot elapsed before `now` with no completed `daily_sync`
/// recorded since that slot (indicating a startup catch-up sync is needed).
pub fn needs_catch_up(
    db: &Database,
    schedule_cron: &str,
    daily_time: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let Some(last_slot) = most_recent_slot(schedule_cron, daily_time, now)? else {
        return Ok(false);
    };

    let runs = db.list_job_runs(Some("daily_sync"), 20)?;
    let covered = runs.iter().any(|run| {
        if run.status != "completed" {
            return false;
        }
        DateTime::parse_from_rfc3339(&run.started_at)
            .map(|dt| dt.with_timezone(&Utc) >= last_slot)
            .unwrap_or(false)
    });

    Ok(!covered)
}

/// Cancellation handle for a running [`DailyScheduler`].
#[derive(Debug, Clone)]
pub struct SchedulerHandle {
    cancel_tx: watch::Sender<bool>,
}

impl SchedulerHandle {
    /// Signals the scheduler loop to exit cleanly.
    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel_tx.borrow()
    }
}

/// Background daily sync scheduler supporting cron schedules, startup catch-up, and cancellation.
pub struct DailyScheduler {
    schedule_cron: String,
    daily_time: String,
    db: Arc<Database>,
}

impl DailyScheduler {
    pub fn new(
        schedule_cron: impl Into<String>,
        daily_time: impl Into<String>,
        db: Arc<Database>,
    ) -> Result<Self> {
        let schedule_cron = schedule_cron.into();
        let daily_time = daily_time.into();
        // Validate eagerly so invalid config fails fast.
        let _ = parse_schedule(&schedule_cron, &daily_time)?;
        Ok(Self {
            schedule_cron,
            daily_time,
            db,
        })
    }

    /// Computes the next fire timestamp after `now`.
    pub fn next_fire_time(&self, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
        next_run_after(&self.schedule_cron, &self.daily_time, now)
    }

    /// Checks whether a startup catch-up run is needed right now.
    pub fn check_catch_up(&self, now: DateTime<Utc>) -> Result<bool> {
        needs_catch_up(&self.db, &self.schedule_cron, &self.daily_time, now)
    }

    /// Spawns the scheduler loop onto the current Tokio runtime.
    pub fn spawn<F, Fut>(self, on_trigger: F) -> SchedulerHandle
    where
        F: Fn(SyncTrigger) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let on_trigger = Arc::new(on_trigger);

        tokio::spawn(async move {
            match self.check_catch_up(Utc::now()) {
                Ok(true) => {
                    info!("daily scheduler detected missed slot; triggering startup catch-up");
                    if !*cancel_rx.borrow() {
                        (on_trigger)(SyncTrigger::CatchUp).await;
                    }
                }
                Ok(false) => {}
                Err(err) => warn!("daily scheduler catch-up check failed: {err}"),
            }

            loop {
                if *cancel_rx.borrow() {
                    break;
                }

                let now = Utc::now();
                let next = match self.next_fire_time(now) {
                    Ok(dt) => dt,
                    Err(err) => {
                        warn!("daily scheduler could not compute next run: {err}");
                        break;
                    }
                };

                let wait_ms = (next - now).num_milliseconds().max(500) as u64;
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                        info!(scheduled_for = %next.to_rfc3339(), "daily scheduler firing");
                        (on_trigger)(SyncTrigger::Scheduled).await;
                    }
                    res = cancel_rx.changed() => {
                        if res.is_err() || *cancel_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        SchedulerHandle { cancel_tx }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .expect("rfc3339")
            .with_timezone(&Utc)
    }

    fn base_snapshot(now: DateTime<Utc>) -> OrchestratorSnapshot {
        OrchestratorSnapshot {
            now,
            in_quiet_window: false,
            storage_migrating: false,
            main_llm_usable: true,
            interests_ready: true,
            can_icebreak: true,
            has_bookmark_platforms: true,
            has_active_search_platforms: true,
            interest_gen_running: false,
            rss_running: false,
            active_search_running: false,
            bookmark_running: false,
            interest_inputs_dirty: false,
            rss_interval_mins: 60,
            bookmark_interval_mins: 240,
            active_search_schedule_mins: 720,
            last_rss_at: Some(now - ChronoDuration::minutes(10)),
            last_bookmark_at: Some(now - ChronoDuration::minutes(10)),
            last_active_search_at: Some(now - ChronoDuration::minutes(10)),
            last_cold_start_at: Some(now - ChronoDuration::days(1)),
        }
    }

    #[test]
    fn test_orchestrator_tick_phase_a_and_b_gates_and_no_30s_retry_storm() {
        let now = ts("2026-12-22T12:00:00Z");

        // Quiet window blocks both Phase A and Phase B.
        let mut s = base_snapshot(now);
        s.in_quiet_window = true;
        s.interests_ready = false;
        s.interest_inputs_dirty = true;
        assert_eq!(evaluate_orchestrator_tick(&s), OrchestratorActions::default());

        s.interests_ready = true;
        s.last_rss_at = None;
        s.last_bookmark_at = None;
        s.last_active_search_at = None;
        s.last_cold_start_at = None;
        assert_eq!(evaluate_orchestrator_tick(&s), OrchestratorActions::default());

        // Phase A icebreaker requires !interests_ready && main_llm_usable && dirty && can_icebreak.
        let mut phase_a = base_snapshot(now);
        phase_a.interests_ready = false;
        phase_a.interest_inputs_dirty = true;
        phase_a.can_icebreak = false;
        assert!(!evaluate_orchestrator_tick(&phase_a).start_icebreaker);
        assert_eq!(compute_next_scheduled_run(&phase_a, None), None);

        phase_a.can_icebreak = true;
        let a_actions = evaluate_orchestrator_tick(&phase_a);
        assert!(a_actions.start_icebreaker);
        assert!(!a_actions.start_rss_sync);
        assert!(!a_actions.start_bookmark_sync);
        assert!(!a_actions.start_active_search);
        assert!(!a_actions.start_interest_rebuild_7d);

        // Phase B: 7d rebuild requires >= 7d AND dirty == true.
        let mut s = base_snapshot(now);
        s.last_cold_start_at = Some(now - ChronoDuration::days(8));
        s.interest_inputs_dirty = false;
        assert!(!evaluate_orchestrator_tick(&s).start_interest_rebuild_7d);

        s.last_cold_start_at = Some(now - ChronoDuration::days(6));
        s.interest_inputs_dirty = true;
        assert!(!evaluate_orchestrator_tick(&s).start_interest_rebuild_7d);

        s.last_cold_start_at = Some(now - ChronoDuration::days(7));
        s.last_active_search_at = Some(now - ChronoDuration::hours(13));
        let b_actions = evaluate_orchestrator_tick(&s);
        assert!(b_actions.start_interest_rebuild_7d);
        assert!(!b_actions.start_active_search);

        // Active search also defers while interest_gen_running == true.
        s.last_cold_start_at = Some(now - ChronoDuration::days(1));
        s.interest_inputs_dirty = false;
        s.interest_gen_running = true;
        assert!(!evaluate_orchestrator_tick(&s).start_active_search);
        s.interest_gen_running = false;
        assert!(evaluate_orchestrator_tick(&s).start_active_search);

        // Manual ("0") tracks produce no next run when no rebuild is pending.
        let mut manual = base_snapshot(now);
        manual.rss_interval_mins = 0;
        manual.bookmark_interval_mins = 0;
        manual.active_search_schedule_mins = 0;
        manual.interest_inputs_dirty = false;
        assert_eq!(compute_next_scheduled_run(&manual, None), None);

        // compute_next_scheduled_run clamps to quiet_until_utc.
        let quiet_until = now + ChronoDuration::minutes(5);
        manual.rss_interval_mins = 60;
        manual.last_rss_at = None;
        assert_eq!(
            compute_next_scheduled_run(&manual, Some(quiet_until)),
            Some(quiet_until)
        );
        manual.last_rss_at = Some(now - ChronoDuration::minutes(30));
        assert_eq!(
            compute_next_scheduled_run(&manual, Some(quiet_until)),
            Some(now + ChronoDuration::minutes(30))
        );
    }
}
