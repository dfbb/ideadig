//! Markdown and pure-Rust OOXML DOCX exporters for IdeaDig.

pub mod docx;
pub mod error;
pub mod markdown;

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

pub use crate::docx::export_docx;
pub use crate::error::ExportError;
pub use crate::markdown::export_markdown;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReference {
    pub index: usize,
    pub label: String,
    pub locator: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportMetadata {
    pub title: String,
    pub subtitle: Option<String>,
    pub author: Option<String>,
    pub generated_at: String,
    pub references: Vec<ExportReference>,
}

pub(crate) fn has_reference_section(draft_md: &str) -> bool {
    draft_md.lines().any(|line| {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("##") else {
            return false;
        };
        rest.trim_start_matches('#').trim().starts_with("参考来源")
    })
}

pub(crate) fn write_atomic(output_path: &Path, bytes: &[u8]) -> Result<PathBuf, ExportError> {
    if output_path.as_os_str().is_empty() {
        return Err(ExportError::InvalidPath(output_path.to_path_buf()));
    }

    let parent = match output_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };

    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(|source| ExportError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| ExportError::Io {
        path: output_path.to_path_buf(),
        source,
    })?;

    tmp.write_all(bytes).map_err(|source| ExportError::Io {
        path: output_path.to_path_buf(),
        source,
    })?;

    tmp.as_file().sync_all().map_err(|source| ExportError::Io {
        path: output_path.to_path_buf(),
        source,
    })?;

    tmp.persist(output_path)
        .map_err(|source| ExportError::Persist {
            path: output_path.to_path_buf(),
            source,
        })?;

    Ok(output_path.to_path_buf())
}
