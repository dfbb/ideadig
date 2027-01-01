//! Uploaded document ingestion and watched-directory reconciliation into SQLite & Wiki.

use std::fs;
use std::path::{Path, PathBuf};

use ideadig_ingest::{DocFormat, ParsedDocument, detect_missing_sources, parse_file, scan_directory};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ColdStartService, DOC_MAP_MAX_CHARS};
use crate::db::{CorpusDocRow, Database, NewCorpusDoc};
use crate::error::{CoreError, Result};
use crate::wiki::{WikiCommitReport, WikiEvolveJob, WikiSourcePayload, WikiTriggerKind};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReconcileCorpusReport {
    pub marked_missing: usize,
    pub newly_ingested: usize,
    pub missing_paths: Vec<PathBuf>,
    pub newly_ingested_docs: Vec<CorpusDocRow>,
}


/// Reconciles watched directories against `corpus_docs` without requiring an LLM client:
/// - Marks deleted source files as `status = 'source_missing'` while preserving all Wiki pages/citations.
/// - Incrementally ingests newly added or modified files.
pub fn reconcile_watched_dirs(
    db: &Database,
    watched_dirs: &[PathBuf],
) -> Result<ReconcileCorpusReport> {
    let active_docs = db.list_corpus_docs(Some("active"))?;
    let known_watched_paths: Vec<PathBuf> = active_docs
        .iter()
        .filter(|doc| doc.origin == "watched_dir")
        .map(|doc| PathBuf::from(&doc.path))
        .filter(|path| {
            watched_dirs.is_empty() || watched_dirs.iter().any(|dir| path.starts_with(dir))
        })
        .collect();

    let missing_paths = detect_missing_sources(&known_watched_paths);
    let marked_missing = db.mark_corpus_missing(&missing_paths)?;

    let mut existing_hashes = db.corpus_hash_map()?;
    let mut newly_ingested = 0usize;
    let mut newly_ingested_docs = Vec::new();
    for dir in watched_dirs {
        if !dir.exists() {
            continue;
        }
        let report = scan_directory(dir, &existing_hashes)
            .map_err(|e| CoreError::Internal(format!("reconcile scan failed: {e}")))?;
        for parsed in report.parsed {
            existing_hashes.insert(parsed.path.clone(), parsed.sha256.clone());
            let doc_id = upsert_parsed_doc_in_db(db, &parsed, "watched_dir")?;
            if let Ok(Some(row)) = db.get_corpus_doc(&doc_id) {
                newly_ingested_docs.push(row);
            }
            newly_ingested += 1;
        }
    }

    Ok(ReconcileCorpusReport {
        marked_missing,
        newly_ingested,
        missing_paths,
        newly_ingested_docs,
    })
}

fn upsert_parsed_doc_in_db(db: &Database, doc: &ParsedDocument, origin: &str) -> Result<String> {
    db.upsert_corpus_doc(&NewCorpusDoc {
        id: None,
        path: doc.path.to_string_lossy().into_owned(),
        sha256: doc.sha256.clone(),
        format: doc_format_str(doc.format).to_owned(),
        origin: origin.to_owned(),
        title: doc.title.clone(),
        extracted_text: doc.extracted_text.clone(),
        word_count: doc.word_count,
        ingested_at: None,
        status: Some("active".to_owned()),
    })
}

impl ColdStartService {
    /// and optionally enqueues a `UserUpload` evolution job into `WikiUpdater`.
    pub async fn ingest_uploaded_doc(
        &self,
        source_path: &Path,
    ) -> Result<(CorpusDocRow, Option<WikiCommitReport>)> {
        self.paths.ensure_dirs()?;
        if !source_path.is_file() {
            return Err(CoreError::NotFound(format!(
                "upload file `{}` does not exist",
                source_path.display()
            )));
        }

        let target_path = if source_path.starts_with(self.paths.uploads_dir()) {
            source_path.to_path_buf()
        } else {
            let file_name = source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("upload.md");
            let dest = self
                .paths
                .uploads_dir()
                .join(format!("{}-{file_name}", Uuid::new_v4().simple()));
            fs::copy(source_path, &dest)?;
            dest
        };

        let parsed = parse_file(&target_path)
            .map_err(|e| CoreError::InvalidInput(format!("failed to parse uploaded doc: {e}")))?;
        let doc_id = self.upsert_parsed_doc(&parsed, "uploaded")?;
        let row = self
            .db
            .get_corpus_doc(&doc_id)?
            .ok_or_else(|| CoreError::Internal("uploaded corpus doc missing after upsert".to_owned()))?;

        let wiki_report = if let Some(updater) = &self.wiki_updater {
            let job = WikiEvolveJob {
                trigger_kind: WikiTriggerKind::UserUpload,
                source: WikiSourcePayload {
                    source_id: row.id.clone(),
                    kind: "personal_doc".to_owned(),
                    title: row.title.clone(),
                    locator: format!("corpus://{}", row.id),
                    author: None,
                    content: row.extracted_text.chars().take(DOC_MAP_MAX_CHARS).collect(),
                    user_note: None,
                },
                hint_query: Some(row.title.clone()),
                doc_sha256: Some(row.sha256.clone()),
            };
            Some(updater.enqueue(job).await?)
        } else {
            None
        };

        Ok((row, wiki_report))
    }

    /// Reconciles watched directories against `corpus_docs`:
    /// - Marks deleted source files as `status = 'source_missing'` while preserving all Wiki pages/citations.
    /// - Incrementally ingests newly added or modified files.
    pub fn reconcile_watched_dirs(
        &self,
        watched_dirs: &[PathBuf],
    ) -> Result<ReconcileCorpusReport> {
        reconcile_watched_dirs(&self.db, watched_dirs)
    }

    pub(super) fn upsert_parsed_doc(&self, doc: &ParsedDocument, origin: &str) -> Result<String> {
        upsert_parsed_doc_in_db(&self.db, doc, origin)
    }
}

fn doc_format_str(format: DocFormat) -> &'static str {
    match format {
        DocFormat::Markdown => "markdown",
        DocFormat::Text => "text",
        DocFormat::Docx => "docx",
        DocFormat::Pdf => "pdf",
    }
}
