use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::{DirEntry, WalkDir};

use crate::error::IngestError;
use crate::parser::{ParsedDocument, detect_format, parse_bytes, sha256_hex};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanReport {
    pub parsed: Vec<ParsedDocument>,
    pub skipped_unsupported: usize,
    pub errors: Vec<(PathBuf, String)>,
}

fn is_hidden(entry: &DirEntry) -> bool {
    entry
        .file_name()
        .to_str()
        .is_some_and(|name| name.starts_with('.'))
}

pub fn scan_directory(
    root: &Path,
    existing_hashes: &HashMap<PathBuf, String>,
) -> Result<ScanReport, IngestError> {
    if !root.exists() {
        return Err(IngestError::Io {
            path: root.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "directory not found"),
        });
    }

    let mut report = ScanReport::default();

    let walker = WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| entry.depth() == 0 || !is_hidden(entry));

    for entry_result in walker {
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(err) => {
                let err_path = err.path().unwrap_or(root).to_path_buf();
                report.errors.push((err_path, err.to_string()));
                continue;
            }
        };

        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.into_path();
        let Some(format) = detect_format(&path) else {
            report.skipped_unsupported += 1;
            continue;
        };

        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                report.errors.push((path, err.to_string()));
                continue;
            }
        };

        let sha256 = sha256_hex(&bytes);
        if existing_hashes.get(&path).is_some_and(|h| h == &sha256) {
            continue;
        }

        match parse_bytes(&path, format, &bytes, sha256) {
            Ok(doc) => report.parsed.push(doc),
            Err(err) => report.errors.push((path, err.to_string())),
        }
    }

    Ok(report)
}

pub fn detect_missing_sources(known_paths: &[PathBuf]) -> Vec<PathBuf> {
    known_paths
        .iter()
        .filter(|path| !path.exists())
        .cloned()
        .collect()
}
