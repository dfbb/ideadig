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
