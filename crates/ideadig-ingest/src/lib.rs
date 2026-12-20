//! Local document ingestion and directory scanning for IdeaDig.

pub mod error;
pub mod parser;
pub mod scanner;

pub use error::IngestError;
pub use parser::{DocFormat, ParsedDocument, parse_file};
pub use scanner::{ScanReport, detect_missing_sources, scan_directory};
