use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Machine-readable error codes from the extension / bridge indicating that
/// the remote browser command may still be running or may already have mutated state.
pub const UNKNOWN_OUTCOME_CODES: &[&str] = &[
    "command_result_unknown",
    "command_lost",
    "result_evicted",
    "chrome_call_timeout",
    "detached_mid_command",
    "cdp_timeout",
    "outcome_unknown",
];

pub fn is_unknown_outcome_code(code: &str) -> bool {
    UNKNOWN_OUTCOME_CODES.contains(&code)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthRecovery {
    pub site: String,
    pub login_url: String,
    pub has_login_command: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrowserConnectKind {
    DaemonUnavailable,
    ExtensionNotConnected,
    ProfileRequired,
    ProfileDisconnected,
    CommandFailed,
    Unknown,
}

#[derive(Debug, Error)]
pub enum WebCliError {
    #[error("authentication required for {domain}: {message}")]
    AuthRequired {
        domain: String,
        message: String,
        recovery: Option<AuthRecovery>,
    },

    #[error("login wall / HTML challenge (HTTP {status}) at {url}")]
    LoginWall {
        status: u16,
        url: String,
        body_preview: String,
    },

    #[error("command '{command}' returned no data")]
    EmptyResult {
        command: String,
        hint: Option<String>,
    },

    #[error("invalid argument: {0}")]
    Argument(String),

    #[error("write command '{site}/{command}' is blocked by AccessPolicy::ReadOnly")]
    WriteDisabled { site: String, command: String },

    #[error("disk access denied for {op} on '{path}'")]
    DiskAccessDenied { path: String, op: String },

    #[error("unsupported capability for '{site}/{command}': {reason}")]
    UnsupportedCapability {
        site: String,
        command: String,
        reason: String,
    },

    #[error("browser connect error ({kind:?}): {message}")]
    BrowserConnect {
        kind: BrowserConnectKind,
        message: String,
        hint: Option<String>,
    },

    #[error("session '{session}' is busy")]
    SessionBusy {
        session: String,
        holder_command: Option<String>,
        hint: Option<String>,
    },

    #[error("{label} timed out after {seconds}s")]
    Timeout {
        label: String,
        seconds: u64,
        outcome_unknown: bool,
    },

    #[error("unknown command outcome ({code}): {message}")]
    UnknownOutcome { code: String, message: String },

    #[error("failed to load adapter '{module_path}': {source}")]
    AdapterLoad {
        module_path: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    #[error("command execution error ({code}): {message}")]
    CommandExecution {
        code: String,
        message: String,
        hint: Option<String>,
    },

    #[error("upstream sync failed: {0}")]
    SyncFailed(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

impl WebCliError {
    /// Returns `true` when the browser-side command may still be running or may have
    /// already taken effect. Callers MUST NOT blindly replay non-idempotent writes.
    pub fn is_outcome_unknown(&self) -> bool {
        match self {
            Self::UnknownOutcome { .. } => true,
            Self::Timeout {
                outcome_unknown: true,
                ..
            } => true,
            Self::CommandExecution { code, .. } => is_unknown_outcome_code(code),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_unknown_classification_matches_all_seven_codes() {
        for code in UNKNOWN_OUTCOME_CODES {
            let err = WebCliError::UnknownOutcome {
                code: (*code).to_string(),
                message: "lost".to_string(),
            };
            assert!(err.is_outcome_unknown(), "expected unknown for {code}");

            let exec = WebCliError::CommandExecution {
                code: (*code).to_string(),
                message: "lost".to_string(),
                hint: None,
            };
            assert!(exec.is_outcome_unknown(), "expected unknown for exec {code}");
        }

        assert!(WebCliError::Timeout {
            label: "cmd".to_string(),
            seconds: 60,
            outcome_unknown: true,
        }
        .is_outcome_unknown());

        assert!(!WebCliError::Timeout {
            label: "cmd".to_string(),
            seconds: 60,
            outcome_unknown: false,
        }
        .is_outcome_unknown());

        assert!(!WebCliError::Argument("bad".to_string()).is_outcome_unknown());
        assert!(!WebCliError::AuthRequired {
            domain: "x.com".to_string(),
            message: "login".to_string(),
            recovery: None,
        }
        .is_outcome_unknown());
        assert!(!WebCliError::SessionBusy {
            session: "s".to_string(),
            holder_command: None,
            hint: None,
        }
        .is_outcome_unknown());
    }
}
