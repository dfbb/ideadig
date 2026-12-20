use crate::browser::protocol::DaemonCommand;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Inactivity window after which an idle lease is considered abandoned.
pub const SESSION_LEASE_TTL_MS: u64 = 45_000;

/// Machine-readable error code for fast-fail busy responses.
pub const SESSION_BUSY_CODE: &str = "session_busy";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLeaseHolder {
    pub run_id: String,
    pub command: String,
    /// Only populated if an external OpenCLI CLI passed a legacy `run_<pid>_...` runId.
    /// WebCli's `run_w<uuid>` NEVER parses to a PID.
    pub pid: Option<u32>,
    pub started_at: u64,
    pub last_seen_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLeaseSnapshot {
    pub key: String,
    #[serde(flatten)]
    pub holder: SessionLeaseHolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseTouchResult {
    pub granted: bool,
    pub holder: SessionLeaseHolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBusyFailure {
    pub message: String,
    pub error_code: &'static str,
    pub error_hint: String,
    pub status: u16,
}

/// Partition key: `${contextId}\u{241F}${surface}\u{241F}${percent_encoded_session}`.
pub fn session_lease_key(context_id: &str, surface: &str, session: &str) -> String {
    let encoded = percent_encode_component(session);
    format!("{context_id}\u{241F}{surface}\u{241F}{encoded}")
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if is_unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Recover a numeric PID ONLY from external legacy `run_<digits>_...` IDs.
/// `webcli`'s `run_w<uuid>` IDs strictly return `None` and NEVER expose a host PID.
pub fn parse_pid_from_run_id(run_id: &str) -> Option<u32> {
    let rest = run_id.strip_prefix("run_")?;
    let digits_end = rest.find('_')?;
    let digits = &rest[..digits_end];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|&p| p > 0)
}

/// True only for adapter write commands against a persistent site session with a `run_id`.
pub fn is_session_lease_command(cmd: &DaemonCommand) -> bool {
    cmd.surface.as_deref() == Some("adapter")
        && cmd.site_session.as_deref() == Some("persistent")
        && cmd.access.as_deref() == Some("write")
        && cmd.session.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
        && cmd.run_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
}

/// Per-`(context_id, surface, session)` write-lease arbiter.
#[derive(Debug)]
pub struct SessionLeaseRegistry {
    ttl_ms: u64,
    leases: HashMap<String, SessionLeaseHolder>,
}

impl Default for SessionLeaseRegistry {
    fn default() -> Self {
        Self::new(SESSION_LEASE_TTL_MS)
    }
}

impl SessionLeaseRegistry {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            ttl_ms,
            leases: HashMap::new(),
        }
    }

    /// Acquire or refresh the lease for `key`.
    /// A TTL-stale holder whose `has_pending_work(holder.run_id)` returns `true`
    /// is still alive and is NEVER evicted.
    pub fn acquire_or_refresh<F>(
        &mut self,
        key: &str,
        run_id: &str,
        command: &str,
        now_ms: u64,
        has_pending_work: F,
    ) -> LeaseTouchResult
    where
        F: Fn(&str) -> bool,
    {
        if let Some(current) = self.leases.get(key) {
            let alive = now_ms.saturating_sub(current.last_seen_at) <= self.ttl_ms
                || has_pending_work(&current.run_id);
            if alive && current.run_id != run_id {
                return LeaseTouchResult {
                    granted: false,
                    holder: current.clone(),
                };
            }
        }

        let holder = match self.leases.get(key) {
            Some(current) if current.run_id == run_id => SessionLeaseHolder {
                run_id: current.run_id.clone(),
                command: command.to_string(),
                pid: current.pid,
                started_at: current.started_at,
                last_seen_at: now_ms,
            },
            _ => SessionLeaseHolder {
                run_id: run_id.to_string(),
                command: command.to_string(),
                pid: parse_pid_from_run_id(run_id),
                started_at: now_ms,
                last_seen_at: now_ms,
            },
        };
        self.leases.insert(key.to_string(), holder.clone());
        LeaseTouchResult {
            granted: true,
            holder,
        }
    }

    /// Refresh an existing holder's heartbeat (e.g. when an in-flight command settles).
    pub fn heartbeat(&mut self, key: &str, run_id: &str, now_ms: u64) {
        if let Some(current) = self.leases.get_mut(key) {
            if current.run_id == run_id {
                current.last_seen_at = now_ms;
            }
        }
    }

    /// Release every lease held by `run_id` (idempotent).
    pub fn release(&mut self, run_id: &str) {
        self.leases.retain(|_, holder| holder.run_id != run_id);
    }

    /// Active (non-expired) holder for `key`, lazily evicting stale entries.
    pub fn get(&mut self, key: &str, now_ms: u64) -> Option<SessionLeaseHolder> {
        let expired = self
            .leases
            .get(key)
            .map(|h| now_ms.saturating_sub(h.last_seen_at) > self.ttl_ms)?;
        if expired {
            self.leases.remove(key);
            None
        } else {
            self.leases.get(key).cloned()
        }
    }

    /// Read-only snapshot of active holders for `/status`.
    pub fn snapshot<F>(&self, now_ms: u64, has_pending_work: F) -> Vec<SessionLeaseSnapshot>
    where
        F: Fn(&str) -> bool,
    {
        self.leases
            .iter()
            .filter(|(_, holder)| {
                now_ms.saturating_sub(holder.last_seen_at) <= self.ttl_ms
                    || has_pending_work(&holder.run_id)
            })
            .map(|(key, holder)| SessionLeaseSnapshot {
                key: key.clone(),
                holder: holder.clone(),
            })
            .collect()
    }
}

pub fn build_session_busy_failure(
    session: &str,
    holder: &SessionLeaseHolder,
    now_ms: u64,
) -> SessionBusyFailure {
    let held_seconds = now_ms.saturating_sub(holder.started_at) / 1000;
    let (who, stop) = match holder.pid {
        Some(pid) => (
            format!("{} (pid {})", holder.command, pid),
            format!("Wait for it to finish, or stop it with `kill {pid}` if it is stuck."),
        ),
        None => (
            holder.command.clone(),
            "Wait for it to finish, or stop that process if it is stuck.".to_string(),
        ),
    };
    SessionBusyFailure {
        message: format!(
            "Session \"{session}\" is busy: {who} has been driving it for {held_seconds}s."
        ),
        error_code: SESSION_BUSY_CODE,
        error_hint: format!("{stop} Read-only commands are not blocked."),
        status: 409,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::protocol::generate_run_id;

    #[test]
    fn concurrent_run_w_uuid_returns_busy_without_host_pid() {
        let mut reg = SessionLeaseRegistry::default();
        let key = session_lease_key("default", "adapter", "site:chatgpt");
        let run1 = generate_run_id();
        let run2 = generate_run_id();
        let host_pid = std::process::id().to_string();

        assert_eq!(parse_pid_from_run_id(&run1), None);
        assert_eq!(parse_pid_from_run_id(&run2), None);

        let r1 = reg.acquire_or_refresh(&key, &run1, "chatgpt ask", 10_000, |_| false);
        assert!(r1.granted);
        assert_eq!(r1.holder.pid, None);

        // Same run_id refreshes cleanly
        let r1_hb = reg.acquire_or_refresh(&key, &run1, "chatgpt ask", 20_000, |_| false);
        assert!(r1_hb.granted);

        // Concurrent different run_id fails fast with no PID
        let r2 = reg.acquire_or_refresh(&key, &run2, "chatgpt ask", 25_000, |_| false);
        assert!(!r2.granted);

        let failure = build_session_busy_failure("site:chatgpt", &r2.holder, 25_000);
        assert_eq!(failure.error_code, SESSION_BUSY_CODE);
        assert_eq!(failure.status, 409);
        assert!(
            !failure.message.contains("pid"),
            "unexpected pid in message: {}",
            failure.message
        );
        assert!(
            !failure.error_hint.contains("kill "),
            "unexpected kill hint: {}",
            failure.error_hint
        );
        assert!(!failure.message.contains(&host_pid));
        assert!(!failure.error_hint.contains(&host_pid));
    }

    #[test]
    fn inflight_command_is_never_evicted_past_ttl() {
        let mut reg = SessionLeaseRegistry::new(45_000);
        let key = session_lease_key("default", "adapter", "site:chatgpt");
        let run1 = generate_run_id();
        let run2 = generate_run_id();

        assert!(
            reg.acquire_or_refresh(&key, &run1, "chatgpt ask", 1_000, |_| false)
                .granted
        );

        // Past 45s TTL, but run1 still has an in-flight command
        let past_ttl = 1_000 + 120_000;
        let blocked = reg.acquire_or_refresh(&key, &run2, "chatgpt ask", past_ttl, |r| r == run1);
        assert!(!blocked.granted);
        assert_eq!(blocked.holder.run_id, run1);
        assert_eq!(reg.snapshot(past_ttl, |r| r == run1).len(), 1);

        // Once in-flight work finishes and no heartbeat arrived, stale holder can be evicted
        let taken = reg.acquire_or_refresh(&key, &run2, "chatgpt ask", past_ttl, |_| false);
        assert!(taken.granted);
        assert_eq!(taken.holder.run_id, run2);

        // Explicit release frees immediately
        reg.release(&run2);
        assert!(reg.snapshot(past_ttl, |_| false).is_empty());
    }
}
