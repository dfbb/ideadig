//! Anomaly-only native OS notifications with per-key 30-minute cooldown deduplication.
//!
//! Only four anomaly categories may call [`notify_anomaly`]:
//! 1. `model_all_down` — both local primary and external/free fallback LLM failed.
//! 2. `model_degraded_to_free` — configured primary LLM failed and free LLM fallback took over.
//! 3. `chrome_or_auth_skip` — Chrome `19825` bridge offline or enabled social platform logged out.
//! 4. `track_failed` — an entire collection or interest-generation track failed (never user cancel
//!    and never single RSS feed 24h timeout skips).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;
use tracing::warn;

/// Minimum interval between repeated OS notifications sharing the same `dedup_key`.
pub const ANOMALY_COOLDOWN: Duration = Duration::from_secs(1800);

static COOLDOWN_MAP: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Returns `true` and records `now` when `dedup_key` has never fired or its `cooldown` elapsed.
pub fn should_emit_anomaly_with_cooldown(
    map: &mut HashMap<String, Instant>,
    dedup_key: &str,
    now: Instant,
    cooldown: Duration,
) -> bool {
    if let Some(last) = map.get(dedup_key)
        && now.saturating_duration_since(*last) < cooldown
    {
        return false;
    }
    map.insert(dedup_key.to_owned(), now);
    true
}

/// Sends a deduplicated OS notification for one of the 4 allowed anomaly categories.
///
/// Returns `true` when the 30-minute per-key cooldown allowed emission, or `false` when
/// suppressed as a duplicate. Headless callers (unit/integration tests) may pass `app = None`,
/// which records the cooldown and logs a warning without touching the desktop notification daemon.
pub fn notify_anomaly(app: Option<&AppHandle>, dedup_key: &str, title: &str, body: &str) -> bool {
    let allowed = {
        let mut map = COOLDOWN_MAP.lock().unwrap_or_else(|p| p.into_inner());
        should_emit_anomaly_with_cooldown(&mut map, dedup_key, Instant::now(), ANOMALY_COOLDOWN)
    };
    if !allowed {
        return false;
    }

    if let Some(handle) = app {
        if let Err(err) = handle
            .notification()
            .builder()
            .title(title)
            .body(body)
            .show()
        {
            warn!(dedup_key, "failed to show OS anomaly notification: {err}");
        }
    } else {
        warn!(
            dedup_key,
            title, body, "anomaly notification skipped (headless mode without AppHandle)"
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_anomaly_cooldown_deduplicates_within_30_minutes() {
        let mut map = HashMap::new();
        let t0 = Instant::now();

        assert!(should_emit_anomaly_with_cooldown(
            &mut map,
            "chrome_or_auth_skip",
            t0,
            ANOMALY_COOLDOWN
        ));
        assert!(!should_emit_anomaly_with_cooldown(
            &mut map,
            "chrome_or_auth_skip",
            t0 + Duration::from_secs(60),
            ANOMALY_COOLDOWN
        ));
        assert!(!should_emit_anomaly_with_cooldown(
            &mut map,
            "chrome_or_auth_skip",
            t0 + Duration::from_secs(1799),
            ANOMALY_COOLDOWN
        ));
        assert!(should_emit_anomaly_with_cooldown(
            &mut map,
            "model_all_down",
            t0 + Duration::from_secs(60),
            ANOMALY_COOLDOWN
        ));
        assert!(should_emit_anomaly_with_cooldown(
            &mut map,
            "chrome_or_auth_skip",
            t0 + Duration::from_secs(1800),
            ANOMALY_COOLDOWN
        ));
    }

    #[test]
    fn test_notify_anomaly_returns_bool_and_isolates_degraded_from_all_down() {
        let key_degraded = format!("model_degraded_to_free_test_{}", uuid::Uuid::new_v4());
        let key_down = format!("model_all_down_test_{}", uuid::Uuid::new_v4());
        assert!(notify_anomaly(None, &key_degraded, "degraded", "body"));
        assert!(!notify_anomaly(None, &key_degraded, "degraded", "body"));
        assert!(notify_anomaly(None, &key_down, "down", "body"));
        assert!(!notify_anomaly(None, &key_down, "down", "body"));
    }
}
