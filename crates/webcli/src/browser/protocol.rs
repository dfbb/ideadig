use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DAEMON_HOST: &str = "127.0.0.1";
pub const DEFAULT_DAEMON_PORT: u16 = 19825;
pub const DAEMON_VERSION: &str = "2.1.0";
pub const MIN_COMPATIBLE_DAEMON_VERSION: &str = "2.1.0";
pub const MIN_JOURNAL_EXTENSION_VERSION: &str = "1.0.22";
pub const DEFAULT_CONTEXT_ID: &str = "default";

/// 1 MiB cap on HTTP `/command` request bodies.
pub const MAX_COMMAND_BODY_BYTES: usize = 1024 * 1024;

/// 128 MiB cap on WebSocket messages & frames (>= 100 MiB for large screenshots/captures).
pub const MAX_WS_MESSAGE_BYTES: usize = 128 * 1024 * 1024;

pub const COMMAND_RESULT_UNKNOWN_CODE: &str = "command_result_unknown";
pub const COMMAND_RESULT_UNKNOWN_HINT: &str = "Inspect the browser/session state before retrying. Do not blindly retry write commands such as navigate, click, type, or eval.";
pub const PROFILE_DISCONNECTED_HINT: &str = "Open that Chrome profile and make sure the OpenCLI extension is enabled, or choose another profile with opencli profile use <name>.";

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Generate a unique command ID (`cmd_w<uuid>`) that NEVER exposes or parses as a numeric host PID.
pub fn generate_cmd_id() -> String {
    format!("cmd_w{}", uuid::Uuid::new_v4().simple())
}

/// Generate a unique logical run ID (`run_w<uuid>`) that NEVER exposes or parses as a numeric host PID.
pub fn generate_run_id() -> String {
    format!("run_w{}", uuid::Uuid::new_v4().simple())
}

/// Compare two `major.minor.patch` version strings (ignoring optional leading `v` and prerelease suffix).
pub fn version_at_least(version: Option<&str>, min: &str) -> bool {
    let Some(raw) = version else {
        return false;
    };
    let parse_triple = |s: &str| -> Option<[u64; 3]> {
        let core = s.trim().trim_start_matches('v').split('-').next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        Some([major, minor, patch])
    };
    let (Some(a), Some(b)) = (parse_triple(raw), parse_triple(min)) else {
        return false;
    };
    a >= b
}

/// Returns `true` when the connected Chrome Extension supports the idempotent command journal (`>= 1.0.22`).
/// Mirrors `supportsCommandJournal` in `3rd/OpenCLI/src/browser/daemon-client.ts`.
pub fn supports_command_journal(ext_ver: Option<&str>, compat_range: Option<&str>) -> bool {
    let has_compat = compat_range.map(|s| !s.trim().is_empty()).unwrap_or(false);
    has_compat && version_at_least(ext_ver, MIN_JOURNAL_EXTENSION_VERSION)
}

/// Returns `true` when an external daemon reports a version compatible with this client (`>= 2.1.0`).
pub fn is_daemon_version_compatible(daemon_ver: Option<&str>) -> bool {
    let Some(raw) = daemon_ver else {
        return false;
    };
    let clean = raw.trim().trim_start_matches('v');
    match (
        semver::Version::parse(clean),
        semver::Version::parse(MIN_COMPATIBLE_DAEMON_VERSION),
    ) {
        (Ok(v), Ok(min)) => v >= min,
        _ => version_at_least(Some(raw), MIN_COMPATIBLE_DAEMON_VERSION),
    }
}

/// Error codes guaranteed to have occurred before the command reached the extension.
pub fn is_pre_dispatch_error(code: Option<&str>) -> bool {
    matches!(
        code,
        Some("extension_not_connected" | "profile_disconnected")
    )
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonCommand {
    pub id: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_context_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    // slot-acquire fields
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_size: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    // file-input / CDP fields inspected by FsPolicy & DirectCdp
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdp_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdp_params: Option<Value>,
    /// All other action-specific fields preserved verbatim on the wire.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonResult {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
}

impl DaemonResult {
    pub fn ok(id: impl Into<String>, data: Option<Value>, page: Option<String>) -> Self {
        Self {
            id: id.into(),
            ok: true,
            data,
            error: None,
            error_code: None,
            error_hint: None,
            page,
        }
    }

    pub fn err(
        id: impl Into<String>,
        error_code: impl Into<String>,
        error: impl Into<String>,
        error_hint: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            ok: false,
            data: None,
            error: Some(error.into()),
            error_code: Some(error_code.into()),
            error_hint,
            page: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserProfileStatus {
    pub context_id: String,
    pub extension_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_compat_range: Option<String>,
    #[serde(default)]
    pub pending: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    pub ok: bool,
    /// Always `None` (omitted from JSON) when served by `EmbeddedBridge` so external
    /// OpenCLI clients never see or kill the host agent PID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default)]
    pub uptime: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_version: Option<String>,
    #[serde(default)]
    pub extension_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_compat_range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    #[serde(default)]
    pub profile_required: bool,
    #[serde(default)]
    pub profile_disconnected: bool,
    #[serde(default)]
    pub profiles: Vec<BrowserProfileStatus>,
    #[serde(default)]
    pub pending: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_leases: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub site_slots: Vec<Value>,
    #[serde(default)]
    pub command_result_unknown: u64,
    #[serde(default)]
    pub port: u16,
}

/// Wire message sent from Chrome Extension -> Bridge over `/ext` WebSocket.
///
/// Handles both typed control messages (`type: "hello" | "log" | "ping"`) and
/// untagged command result frames `{ id, ok, data?, error?, errorCode?, errorHint?, page? }`
/// which do NOT carry a `type` field.
#[derive(Debug, Clone)]
pub enum ExtensionMessage {
    Hello {
        context_id: Option<String>,
        version: Option<String>,
        compat_range: Option<String>,
    },
    Log {
        level: String,
        msg: String,
        ts: Option<u64>,
    },
    Ping,
    Result(DaemonResult),
}

impl<'de> Deserialize<'de> for ExtensionMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let val = Value::deserialize(deserializer)?;
        let obj = val
            .as_object()
            .ok_or_else(|| serde::de::Error::custom("expected JSON object for ExtensionMessage"))?;

        if let Some(msg_type) = obj.get("type").and_then(Value::as_str) {
            match msg_type {
                "hello" => {
                    return Ok(Self::Hello {
                        context_id: obj
                            .get("contextId")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        version: obj
                            .get("version")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        compat_range: obj
                            .get("compatRange")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
                "log" => {
                    return Ok(Self::Log {
                        level: obj
                            .get("level")
                            .and_then(Value::as_str)
                            .unwrap_or("info")
                            .to_string(),
                        msg: obj
                            .get("msg")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        ts: obj.get("ts").and_then(Value::as_u64),
                    });
                }
                "ping" => return Ok(Self::Ping),
                _ => {}
            }
        }

        let result: DaemonResult =
            serde_json::from_value(val).map_err(serde::de::Error::custom)?;
        Ok(Self::Result(result))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileRouteErrorCode {
    ExtensionNotConnected,
    ProfileRequired,
    ProfileDisconnected,
}

impl ProfileRouteErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ExtensionNotConnected => "extension_not_connected",
            Self::ProfileRequired => "profile_required",
            Self::ProfileDisconnected => "profile_disconnected",
        }
    }

    pub fn http_status(&self) -> u16 {
        match self {
            Self::ProfileRequired => 409,
            Self::ExtensionNotConnected | Self::ProfileDisconnected => 503,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileRouteResult {
    Matched {
        context_id: String,
        fallback_from: Option<String>,
    },
    Failed {
        error_code: ProfileRouteErrorCode,
        error: String,
        error_hint: Option<String>,
    },
}

/// Arbitrate which connected extension profile handles a command.
/// Mirrors `resolveProfileRoute` in `3rd/OpenCLI/src/daemon-utils.ts`.
pub fn resolve_profile_route(
    requested_context_id: Option<&str>,
    preferred_context_id: Option<&str>,
    connected_context_ids: &[String],
) -> ProfileRouteResult {
    let requested = requested_context_id.map(str::trim).filter(|s| !s.is_empty());
    let preferred = preferred_context_id.map(str::trim).filter(|s| !s.is_empty());

    if let Some(req) = requested {
        if connected_context_ids.iter().any(|c| c == req) {
            return ProfileRouteResult::Matched {
                context_id: req.to_string(),
                fallback_from: None,
            };
        }
        return ProfileRouteResult::Failed {
            error_code: ProfileRouteErrorCode::ProfileDisconnected,
            error: format!("Browser profile \"{req}\" is not connected."),
            error_hint: Some(PROFILE_DISCONNECTED_HINT.to_string()),
        };
    }

    if let Some(pref) = preferred {
        if connected_context_ids.iter().any(|c| c == pref) {
            return ProfileRouteResult::Matched {
                context_id: pref.to_string(),
                fallback_from: None,
            };
        }
    }

    if connected_context_ids.len() == 1 {
        return ProfileRouteResult::Matched {
            context_id: connected_context_ids[0].clone(),
            fallback_from: preferred.map(str::to_string),
        };
    }

    if connected_context_ids.len() > 1 {
        let (error, hint) = match preferred {
            Some(pref) => (
                format!("Default browser profile \"{pref}\" is not connected and multiple profiles are available; choose one with --profile."),
                "Run opencli profile list, then update the stale default with opencli profile use <name> or pass --profile <name>.",
            ),
            None => (
                "Multiple Browser Bridge profiles are connected; choose one with --profile.".to_string(),
                "Run opencli profile list, then use opencli --profile <name> ... or opencli profile use <name>.",
            ),
        };
        return ProfileRouteResult::Failed {
            error_code: ProfileRouteErrorCode::ProfileRequired,
            error,
            error_hint: Some(hint.to_string()),
        };
    }

    ProfileRouteResult::Failed {
        error_code: ProfileRouteErrorCode::ExtensionNotConnected,
        error: "Extension not connected. Please install the opencli Browser Bridge extension."
            .to_string(),
        error_hint: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_command_journal_boundaries() {
        assert!(supports_command_journal(Some("1.0.22"), Some(">=2.1.0")));
        assert!(supports_command_journal(Some("1.0.28"), Some(">=2.1.0")));
        assert!(supports_command_journal(Some("v1.1.0"), Some(">=2.1.0")));
        assert!(!supports_command_journal(Some("1.0.21"), Some(">=2.1.0")));
        assert!(!supports_command_journal(Some("1.0.28"), None));
        assert!(!supports_command_journal(Some("1.0.28"), Some("")));
        assert!(!supports_command_journal(None, Some(">=2.1.0")));
    }

    #[test]
    fn daemon_version_compatibility_check() {
        assert!(is_daemon_version_compatible(Some("2.1.0")));
        assert!(is_daemon_version_compatible(Some("2.2.3")));
        assert!(is_daemon_version_compatible(Some("v2.1.0")));
        assert!(!is_daemon_version_compatible(Some("2.0.9")));
        assert!(!is_daemon_version_compatible(Some("1.9.0")));
        assert!(!is_daemon_version_compatible(None));
    }

    #[test]
    fn extension_message_parses_typed_and_untagged_result_frames() {
        let hello: ExtensionMessage = serde_json::from_str(
            r#"{"type":"hello","contextId":"work","version":"1.0.28","compatRange":">=2.1.0"}"#,
        )
        .unwrap();
        assert!(matches!(
            hello,
            ExtensionMessage::Hello {
                context_id: Some(ref c),
                version: Some(ref v),
                compat_range: Some(ref r),
            } if c == "work" && v == "1.0.28" && r == ">=2.1.0"
        ));

        let ping: ExtensionMessage = serde_json::from_str(r#"{"type":"ping"}"#).unwrap();
        assert!(matches!(ping, ExtensionMessage::Ping));

        let log_msg: ExtensionMessage =
            serde_json::from_str(r#"{"type":"log","level":"warn","msg":"hi","ts":42}"#).unwrap();
        assert!(matches!(
            log_msg,
            ExtensionMessage::Log { ref level, ref msg, ts: Some(42) } if level == "warn" && msg == "hi"
        ));

        // Untagged result frame WITHOUT `type` field
        let res: ExtensionMessage = serde_json::from_str(
            r#"{"id":"cmd_w123","ok":true,"data":{"title":"Hello"},"page":"target-1"}"#,
        )
        .unwrap();
        match res {
            ExtensionMessage::Result(r) => {
                assert_eq!(r.id, "cmd_w123");
                assert!(r.ok);
                assert_eq!(r.page.as_deref(), Some("target-1"));
                assert_eq!(r.data.unwrap()["title"], "Hello");
            }
            other => panic!("expected Result, got {other:?}"),
        }
    }

    #[test]
    fn resolve_profile_route_handles_strict_preferred_and_multi_profile() {
        let one = vec!["work".to_string()];
        let two = vec!["work".to_string(), "personal".to_string()];

        assert_eq!(
            resolve_profile_route(Some("work"), None, &two),
            ProfileRouteResult::Matched {
                context_id: "work".to_string(),
                fallback_from: None
            }
        );
        assert!(matches!(
            resolve_profile_route(Some("missing"), None, &one),
            ProfileRouteResult::Failed {
                error_code: ProfileRouteErrorCode::ProfileDisconnected,
                ..
            }
        ));
        assert_eq!(
            resolve_profile_route(None, Some("stale"), &one),
            ProfileRouteResult::Matched {
                context_id: "work".to_string(),
                fallback_from: Some("stale".to_string())
            }
        );
        assert!(matches!(
            resolve_profile_route(None, None, &two),
            ProfileRouteResult::Failed {
                error_code: ProfileRouteErrorCode::ProfileRequired,
                ..
            }
        ));
        assert!(matches!(
            resolve_profile_route(None, None, &[]),
            ProfileRouteResult::Failed {
                error_code: ProfileRouteErrorCode::ExtensionNotConnected,
                ..
            }
        ));
    }

    #[test]
    fn daemon_status_omits_pid_when_none() {
        let status = DaemonStatus {
            ok: true,
            pid: None,
            uptime: 1.5,
            daemon_version: Some(DAEMON_VERSION.to_string()),
            extension_connected: false,
            extension_version: None,
            extension_compat_range: None,
            context_id: None,
            profile_required: false,
            profile_disconnected: false,
            profiles: vec![],
            pending: 0,
            session_leases: vec![],
            site_slots: vec![],
            command_result_unknown: 0,
            port: DEFAULT_DAEMON_PORT,
        };
        let val = serde_json::to_value(&status).unwrap();
        assert!(val.get("pid").is_none());
        assert_eq!(val["daemonVersion"], "2.1.0");
    }
}
