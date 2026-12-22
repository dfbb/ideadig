use crate::config::Platform;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, VidCliError>;

#[derive(Debug, Error)]
pub enum VidCliError {
    #[error("unsupported site: {0}")]
    UnsupportedSite(String),

    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("[{platform}] authentication required: {message} ({hint})")]
    AuthRequired {
        platform: Platform,
        message: String,
        hint: String,
    },

    #[error("[{platform}] paid content ({kind}): {message}")]
    PaidContent {
        platform: Platform,
        kind: String,
        message: String,
    },

    #[error("CDP connection failed ({}): {message}", endpoint.as_deref().unwrap_or("auto"))]
    CdpConnect {
        endpoint: Option<String>,
        message: String,
    },

    #[error("no audio stream available: {0}")]
    NoAudioStream(String),

    #[error("live stream is not supported for ASR download: {0}")]
    LiveStreamUnsupported(String),

    #[error("embedded QuickJS challenge failed: {0}")]
    JsChallenge(String),

    #[error("download failed: {0}")]
    Download(String),

    #[error("network error{}: {message}", status.map(|s| format!(" (HTTP {s})")).unwrap_or_default())]
    Network {
        status: Option<u16>,
        message: String,
    },

    #[error("media processing failed: {0}")]
    Media(String),

    #[error("subtitle processing failed: {0}")]
    Subtitle(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
