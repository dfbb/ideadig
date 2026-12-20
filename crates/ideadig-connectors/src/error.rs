use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConnectorError {
    #[error("OPML parse error: {0}")]
    OpmlParse(String),

    #[error("RSS/Atom parse error for {url}: {message}")]
    FeedParse { url: String, message: String },

    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("HTTP {status} from {url}")]
    HttpStatus { url: String, status: u16 },

    #[error("WebCli error: {0}")]
    WebCli(#[from] webcli::WebCliError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Unsupported platform or operation: {0}")]
    Unsupported(String),

    #[error("Video/audio processing is not supported in v1")]
    NotSupportedInV1,

    #[error("{0}")]
    Other(String),
}
