use thiserror::Error;

/// Errors returned by `ideadig-agent`.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Pi SDK error: {0}")]
    Pi(String),

    #[error("Domain backend error: {0}")]
    Backend(String),

    #[error("Invalid configuration: {0}")]
    Config(String),

    #[error("Invalid or disallowed path: {0}")]
    InvalidPath(String),

    #[error("Sandbox rejected execution: {0}")]
    SandboxRejected(String),

    #[error("Sandbox execution timed out after {timeout_secs}s")]
    SandboxTimeout { timeout_secs: u64 },

    #[error("Sandboxed StudioPptx Python execution is unavailable on this platform")]
    SandboxUnavailableOnPlatform,

    #[error("PiAgentHost runtime has shut down")]
    HostShutdown,

    #[error("Session not found: {0}")]
    SessionNotFound(String),
}
