use crate::error::ConnectorError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VideoMetadata {
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub duration_secs: Option<u64>,
    pub description: String,
}

#[async_trait]
pub trait VideoConnector: Send + Sync {
    async fn fetch_metadata(&self, url: &str) -> Result<VideoMetadata, ConnectorError>;
    async fn fetch_transcript(&self, url: &str) -> Result<String, ConnectorError>;
}

#[async_trait]
pub trait AudioTranscriber: Send + Sync {
    async fn transcribe(&self, audio_path: &Path) -> Result<String, ConnectorError>;
}

/// v1 placeholder connector — audio/video download and ASR are intentionally disabled in v1.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopVideoConnector;

#[async_trait]
impl VideoConnector for NoopVideoConnector {
    async fn fetch_metadata(&self, _url: &str) -> Result<VideoMetadata, ConnectorError> {
        Err(ConnectorError::NotSupportedInV1)
    }

    async fn fetch_transcript(&self, _url: &str) -> Result<String, ConnectorError> {
        Err(ConnectorError::NotSupportedInV1)
    }
}

#[async_trait]
impl AudioTranscriber for NoopVideoConnector {
    async fn transcribe(&self, _audio_path: &Path) -> Result<String, ConnectorError> {
        Err(ConnectorError::NotSupportedInV1)
    }
}
