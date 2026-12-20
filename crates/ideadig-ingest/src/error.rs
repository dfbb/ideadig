use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum IngestError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("unsupported document format: {0}")]
    UnsupportedFormat(PathBuf),

    #[error("failed to parse DOCX {path}: {message}")]
    DocxParse { path: PathBuf, message: String },

    #[error("failed to parse PDF {path}: {message}")]
    PdfParse { path: PathBuf, message: String },
}
