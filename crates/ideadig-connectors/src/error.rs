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

    #[error("VidCli error: {0}")]
    VidCli(#[from] vidcli::VidCliError),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Unsupported platform or operation: {0}")]
    Unsupported(String),

    #[error("Video/audio processing is not supported in v1")]
    NotSupportedInV1,

    #[error("{0}")]
    Other(String),
}

impl ConnectorError {
    /// Returns true when this error indicates a network/DNS/TCP/TLS connection failure
    /// where the remote host could not be reached.
    pub fn is_host_connect_error(&self) -> bool {
        match self {
            ConnectorError::Http(err) => {
                if err.is_connect() {
                    return true;
                }
                let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
                while let Some(e) = cur {
                    let msg = e.to_string().to_ascii_lowercase();
                    if msg.contains("dns error")
                        || msg.contains("failed to lookup address")
                        || msg.contains("name or service not known")
                        || msg.contains("nodename nor servname")
                        || msg.contains("no such host")
                        || msg.contains("connection refused")
                        || msg.contains("network is unreachable")
                        || msg.contains("host is unreachable")
                        || msg.contains("no route to host")
                        || msg.contains("tcp connect error")
                    {
                        return true;
                    }
                    cur = e.source();
                }
                false
            }
            _ => false,
        }
    }
}
