//! Two-step document creation studio (P10 blueprint -> P11 streaming draft -> Markdown/DOCX export).

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use ideadig_export::{ExportMetadata, ExportReference, export_docx, export_markdown};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::config::{load_methodology, load_profile};
use crate::db::{Database, StudioProjectRow};
use crate::error::{CoreError, Result};
use crate::llm::LlmClient;
use crate::paths::AppPaths;
use crate::prompts::{p10_doc_blueprint_generate, p11_doc_draft_write};
use crate::wiki::WikiStore;

const EVIDENCE_EXCERPT_MAX_CHARS: usize = 1200;

/// Request payload for Step 1 (`P10`) blueprint generation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlueprintRequest {
    pub topic: String,
    /// `"article" | "report" | "speech"`
    pub output_kind: String,
    #[serde(default)]
    pub target_audience: Option<String>,
    #[serde(default)]
    pub target_length_words: Option<usize>,
    #[serde(default)]
    pub extra_instructions: Option<String>,
}

/// Editable document blueprint returned by `P10` (`doc_blueprint_generate`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DocumentBlueprint {
    #[serde(default)]
    pub title_candidates: Vec<String>,
    #[serde(default)]
    pub core_thesis: String,
    #[serde(default)]
    pub methodology_lenses: Vec<String>,
    #[serde(default)]
    pub sections: Vec<BlueprintSection>,
    #[serde(default)]
    pub counterarguments_to_address: Vec<BlueprintCounterargument>,
    #[serde(default)]
    pub references: Vec<BlueprintReference>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlueprintSection {
    pub heading: String,
    #[serde(default)]
    pub key_points: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub suggested_table_or_callout: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlueprintCounterargument {
    pub view: String,
    pub response_strategy: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlueprintReference {
    pub ref_id: String,
    pub label: String,
    pub locator: String,
}

/// Supported document export formats for [`DocStudioService::export_document`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioExportFormat {
    Markdown,
    Docx,
}

/// Orchestrates document blueprint assembly, streaming stylized draft generation,
/// and Markdown / pure-Rust DOCX export via `ideadig-export`.
#[derive(Clone)]
pub struct DocStudioService {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    wiki_store: Option<Arc<WikiStore>>,
}

impl DocStudioService {
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        wiki_store: Option<Arc<WikiStore>>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            wiki_store,
        }
    }

    /// Step 1 (`P10`): recalls Wiki + personal corpus evidence and generates an editable
    /// [`DocumentBlueprint`], persisting a new `studio_projects` row.
    pub async fn generate_blueprint(
        &self,
        req: BlueprintRequest,
    ) -> Result<(StudioProjectRow, DocumentBlueprint)> {
        if req.topic.trim().is_empty() {
            return Err(CoreError::InvalidInput(
                "studio blueprint topic must not be empty".to_owned(),
            ));
        }

        let profile = load_profile(&self.paths)?;
        let methodology_md = load_methodology(&self.paths)?;

        let mut wiki_evidence: Vec<Value> = Vec::new();
        if let Some(wiki) = &self.wiki_store {
            let hits = wiki.search(&req.topic, None, 5).unwrap_or_default();
            for (idx, hit) in hits.into_iter().enumerate() {
                let excerpt = wiki
                    .read(&hit.slug)
                    .map(|p| p.body_md.chars().take(EVIDENCE_EXCERPT_MAX_CHARS).collect::<String>())
                    .unwrap_or_else(|_| hit.excerpt.unwrap_or_default());
                wiki_evidence.push(json!({
                    "ref_id": format!("W{}", idx + 1),
                    "slug": hit.slug,
                    "title": hit.title,
                    "excerpt": excerpt,
                }));
            }
        }

        let corpus_hits = self.db.search_corpus(&req.topic, 5)?;
        let corpus_evidence: Vec<Value> = corpus_hits
            .into_iter()
            .enumerate()
            .map(|(idx, hit)| {
                json!({
                    "ref_id": format!("S{}", idx + 1),
                    "doc_id": hit.doc_id,
                    "title": hit.title,
                    "excerpt": hit.snippet,
                })
            })
            .collect();

        let prompt = p10_doc_blueprint_generate(
            &req.topic,
            &req.output_kind,
            req.target_audience.as_deref().unwrap_or("专业读者"),
            req.target_length_words.unwrap_or(2000),
            req.extra_instructions.as_deref().unwrap_or(""),
            &serde_json::to_string_pretty(&profile)?,
            &methodology_md,
            &serde_json::to_string_pretty(&wiki_evidence)?,
            &serde_json::to_string_pretty(&corpus_evidence)?,
        );

        let blueprint: DocumentBlueprint = self.llm.chat_json(&prompt.system, &prompt.user).await?;
        let project = StudioProjectRow {
            id: format!("studio_{}", Uuid::new_v4().simple()),
            topic: req.topic,
            output_kind: req.output_kind,
            pi_session_id: None,
            blueprint_json: Some(serde_json::to_string(&blueprint)?),
            draft_md: None,
            last_export_path: None,
            updated_at: Utc::now().to_rfc3339(),
        };
        self.db.upsert_studio_project(&project)?;

        Ok((project, blueprint))
    }

    /// Step 2 (`P11`): streams a stylized Markdown draft from the user-confirmed blueprint
    /// and persists the completed draft back to `studio_projects`.
    pub async fn generate_draft_stream(
        &self,
        project_id: &str,
        confirmed_blueprint: &DocumentBlueprint,
    ) -> Result<mpsc::Receiver<Result<String>>> {
        let mut project = self
            .db
            .get_studio_project(project_id)?
            .ok_or_else(|| CoreError::NotFound(format!("studio_project {project_id}")))?;

        let profile = load_profile(&self.paths)?;
        let evidence_bank = self.build_evidence_bank(confirmed_blueprint)?;

        let blueprint_json = serde_json::to_string_pretty(confirmed_blueprint)?;
        project.blueprint_json = Some(blueprint_json.clone());
        project.updated_at = Utc::now().to_rfc3339();
        self.db.upsert_studio_project(&project)?;

        let prompt = p11_doc_draft_write(
            &project.output_kind,
            &blueprint_json,
            &serde_json::to_string_pretty(&profile.writing_style)?,
            &serde_json::to_string_pretty(&evidence_bank)?,
        );

        let mut upstream = self.llm.chat_stream(&prompt.system, &prompt.user).await?;
        let (tx, rx) = mpsc::channel(64);
        let db = Arc::clone(&self.db);

        tokio::spawn(async move {
            let mut full_draft = String::new();
            let mut failed = false;
            while let Some(chunk_res) = upstream.recv().await {
                match chunk_res {
                    Ok(chunk) => {
                        full_draft.push_str(&chunk);
                        if tx.send(Ok(chunk)).await.is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        failed = true;
                        let _ = tx.send(Err(err)).await;
                        break;
                    }
                }
            }
            if !failed && !full_draft.trim().is_empty() {
                project.draft_md = Some(full_draft);
                project.updated_at = Utc::now().to_rfc3339();
                if let Err(err) = db.upsert_studio_project(&project) {
                    let _ = tx.send(Err(err)).await;
                }
            }
        });

        Ok(rx)
    }

    /// Exports a project's Markdown draft to `.md` or `.docx` via `ideadig-export`.
    pub fn export_document(
        &self,
        project_id: &str,
        format: StudioExportFormat,
        custom_output_path: Option<PathBuf>,
    ) -> Result<PathBuf> {
        self.paths.ensure_dirs()?;
        let mut project = self
            .db
            .get_studio_project(project_id)?
            .ok_or_else(|| CoreError::NotFound(format!("studio_project {project_id}")))?;

        let draft_md = project.draft_md.as_deref().ok_or_else(|| {
            CoreError::InvalidInput(format!("studio_project {project_id} has no draft_md yet"))
        })?;

        let blueprint: Option<DocumentBlueprint> = project
            .blueprint_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());

        let title = blueprint
            .as_ref()
            .and_then(|bp| bp.title_candidates.first().cloned())
            .unwrap_or_else(|| project.topic.clone());

        let references: Vec<ExportReference> = blueprint
            .as_ref()
            .map(|bp| {
                bp.references
                    .iter()
                    .enumerate()
                    .map(|(i, r)| ExportReference {
                        index: i + 1,
                        label: r.label.clone(),
                        locator: r.locator.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let meta = ExportMetadata {
            title,
            subtitle: blueprint.as_ref().map(|bp| bp.core_thesis.clone()),
            author: None,
            generated_at: Utc::now().to_rfc3339(),
            references,
        };

        let ext = match format {
            StudioExportFormat::Markdown => "md",
            StudioExportFormat::Docx => "docx",
        };
        let output_path = custom_output_path
            .unwrap_or_else(|| self.paths.exports_dir().join(format!("{project_id}.{ext}")));

        let exported = match format {
            StudioExportFormat::Markdown => export_markdown(draft_md, &meta, &output_path)
                .map_err(|e| CoreError::Internal(format!("markdown export failed: {e}")))?,
            StudioExportFormat::Docx => export_docx(draft_md, &meta, &output_path)
                .map_err(|e| CoreError::Internal(format!("docx export failed: {e}")))?,
        };

        project.last_export_path = Some(exported.to_string_lossy().into_owned());
        project.updated_at = Utc::now().to_rfc3339();
        self.db.upsert_studio_project(&project)?;

        Ok(exported)
    }

    fn build_evidence_bank(&self, blueprint: &DocumentBlueprint) -> Result<Vec<Value>> {
        let mut bank = Vec::with_capacity(blueprint.references.len());
        for reference in &blueprint.references {
            let excerpt = if let Some(slug) = reference.locator.strip_prefix("wiki://") {
                self.wiki_store
                    .as_deref()
                    .and_then(|w| w.read(slug).ok())
                    .map(|p| {
                        p.body_md
                            .chars()
                            .take(EVIDENCE_EXCERPT_MAX_CHARS)
                            .collect::<String>()
                    })
                    .unwrap_or_default()
            } else if let Some(doc_id) = reference.locator.strip_prefix("corpus://") {
                self.db
                    .get_corpus_doc(doc_id)?
                    .map(|d| {
                        d.extracted_text
                            .chars()
                            .take(EVIDENCE_EXCERPT_MAX_CHARS)
                            .collect::<String>()
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };

            bank.push(json!({
                "ref_id": reference.ref_id,
                "title": reference.label,
                "locator": reference.locator,
                "full_excerpt": excerpt,
            }));
        }
        Ok(bank)
    }
}
