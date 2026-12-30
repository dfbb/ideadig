use std::fs;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use pi::sdk::{
    Config, ContentBlock, Error as PiError, Result as PiResult, TextContent, Tool, ToolFactory,
    ToolOutput, ToolRegistry, ToolUpdate, create_edit_tool, create_ls_tool, create_write_tool,
};
use pi::tools::ToolEffects;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::{
    CorpusSearchParams, FeedQueryParams, IdeaDigToolBackend, ProfileReadParams, SocialReadParams,
    SocialSearchParams, StudioCreateBlueprintParams, TurnContext, TurnPermitScope, WikiGraphParams,
    WikiHistoryParams, WikiListParams, WikiProposeEvolutionParams, WikiReadParams,
    WikiSearchParams,
};
use crate::error::AgentError;
use crate::sandbox::run_sandboxed_pptx_python;
use crate::skills::LoadedSkills;

const MAX_READ_BYTES: u64 = 512 * 1024;
const DEFAULT_SANDBOX_TIMEOUT_SECS: u64 = 60;
const MAX_SANDBOX_TIMEOUT_SECS: u64 = 300;

/// Two-step gate phase for `StudioPptx` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioPptxPhase {
    Outline,
    Build,
    Revise,
}

impl StudioPptxPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outline => "outline",
            Self::Build => "build",
            Self::Revise => "revise",
        }
    }
}

/// Execution mode determining which system prompt and tool set are active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AgentMode {
    WikiChat,
    StudioPptx {
        project_id: String,
        export_dir: PathBuf,
        phase: StudioPptxPhase,
    },
}

/// Known IdeaDig tools that are auto-approved without prompting the user.
pub const KNOWN_IDEADIG_TOOLS: &[&str] = &[
    "wiki_search",
    "wiki_read",
    "wiki_graph",
    "wiki_history",
    "wiki_list",
    "corpus_search",
    "feed_query",
    "profile_read",
    "social_search",
    "social_read",
    "skill_read",
    "wiki_propose_evolution",
    "studio_create_blueprint",
    "studio_read",
    "studio_run_pptx_python",
    "write",
    "edit",
    "ls",
];

#[derive(Debug, Clone, Copy)]
enum DomainOp {
    WikiSearch,
    WikiRead,
    WikiGraph,
    WikiHistory,
    WikiList,
    CorpusSearch,
    FeedQuery,
    ProfileRead,
    SocialSearch,
    SocialRead,
    WikiProposeEvolution,
    StudioCreateBlueprint,
}

impl DomainOp {
    const fn name(self) -> &'static str {
        match self {
            Self::WikiSearch => "wiki_search",
            Self::WikiRead => "wiki_read",
            Self::WikiGraph => "wiki_graph",
            Self::WikiHistory => "wiki_history",
            Self::WikiList => "wiki_list",
            Self::CorpusSearch => "corpus_search",
            Self::FeedQuery => "feed_query",
            Self::ProfileRead => "profile_read",
            Self::SocialSearch => "social_search",
            Self::SocialRead => "social_read",
            Self::WikiProposeEvolution => "wiki_propose_evolution",
            Self::StudioCreateBlueprint => "studio_create_blueprint",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::WikiSearch => "Wiki Search",
            Self::WikiRead => "Wiki Read",
            Self::WikiGraph => "Wiki Graph",
            Self::WikiHistory => "Wiki History",
            Self::WikiList => "Wiki List",
            Self::CorpusSearch => "Corpus Search",
            Self::FeedQuery => "Feed Query",
            Self::ProfileRead => "Profile Read",
            Self::SocialSearch => "Social Search",
            Self::SocialRead => "Social Read",
            Self::WikiProposeEvolution => "Propose Wiki Evolution",
            Self::StudioCreateBlueprint => "Create Studio Blueprint",
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::WikiSearch => {
                "Search the local LLM Wiki using BM25 full-text search. Read-only."
            }
            Self::WikiRead => {
                "Read a local LLM Wiki page (all 4 cognitive layers and sources) by slug. Read-only."
            }
            Self::WikiGraph => {
                "Inspect the 1-2 hop concept graph around a Wiki page slug. Read-only."
            }
            Self::WikiHistory => {
                "Inspect the Git commit history and diffs for a Wiki page slug. Read-only."
            }
            Self::WikiList => {
                "List local LLM Wiki pages filtered by page type or interest direction. Read-only."
            }
            Self::CorpusSearch => {
                "Search personal historical writings, notes, and style guidelines (FTS5). Read-only."
            }
            Self::FeedQuery => {
                "Query recommended pool, all RSS, active search, high information-gain (>= 0.75), or bookmark views and user feedback (like/点赞, dislike/点踩, not_interested/不感兴趣, disagree/反对, bookmark/收藏, effective_read/有效阅读, read, unread). Read-only."
            }
            Self::ProfileRead => {
                "Read the latest profile.yaml, interests.yaml, and methodology.md. Read-only."
            }
            Self::SocialSearch => {
                "Perform targeted on-demand live social search via read-only webcli connectors."
            }
            Self::SocialRead => {
                "Read a specific social post/article and optional comments via read-only webcli connectors."
            }
            Self::WikiProposeEvolution => {
                "Propose a structured LLM Wiki evolution for explicit user confirmation before persistence."
            }
            Self::StudioCreateBlueprint => {
                "Hand off a refined topic, key points, and evidence refs into a Studio creation blueprint."
            }
        }
    }

    const fn effects(self) -> ToolEffects {
        match self {
            Self::WikiSearch
            | Self::WikiRead
            | Self::WikiGraph
            | Self::WikiHistory
            | Self::WikiList
            | Self::CorpusSearch
            | Self::FeedQuery
            | Self::ProfileRead
            | Self::SocialSearch
            | Self::SocialRead => ToolEffects::read(),
            Self::WikiProposeEvolution | Self::StudioCreateBlueprint => ToolEffects::write(),
        }
    }

    fn parameters(self) -> Value {
        match self {
            Self::WikiSearch => json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Full-text search query" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                    "page_type": { "type": "string" },
                    "direction": { "type": "string" }
                },
                "required": ["query"]
            }),
            Self::WikiRead => json!({
                "type": "object",
                "properties": {
                    "slug": { "type": "string", "description": "Wiki page slug, e.g. claims/local-first-agents" }
                },
                "required": ["slug"]
            }),
            Self::WikiGraph => json!({
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 2 }
                },
                "required": ["slug"]
            }),
            Self::WikiHistory => json!({
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "required": ["slug"]
            }),
            Self::WikiList => json!({
                "type": "object",
                "properties": {
                    "page_type": { "type": "string" },
                    "direction": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }),
            Self::CorpusSearch => json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "required": ["query"]
            }),
            Self::FeedQuery => json!({
                "type": "object",
                "properties": {
                    "item_id": {
                        "type": "string",
                        "description": "Optional exact feed item ID to fetch full article details (including body text and translation)."
                    },
                    "view": {
                        "type": "string",
                        "enum": ["recommended", "all_rss", "active_search", "high_gain", "bookmarks", "all"],
                        "description": "Reading view: recommended (today pool), all_rss, active_search, high_gain (info_gain >= 0.75), bookmarks, or all non-bookmark articles."
                    },
                    "query": { "type": "string" },
                    "status": { "type": "string" },
                    "feedback": {
                        "type": "string",
                        "enum": ["like", "dislike", "not_interested", "disagree", "bookmark", "effective_read", "read", "unread", "all"],
                        "description": "Filter by feedback: like(点赞), dislike(点踩), not_interested(不感兴趣), disagree(反对), bookmark(收藏), effective_read(有效阅读), read, unread, or all."
                    },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }),
            Self::ProfileRead => json!({
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "One of all, profile, interests, methodology"
                    }
                }
            }),
            Self::SocialSearch => json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "platforms": { "type": "array", "items": { "type": "string" } },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 30 }
                },
                "required": ["query"]
            }),
            Self::SocialRead => json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "include_comments": { "type": "boolean" }
                },
                "required": ["url"]
            }),
            Self::WikiProposeEvolution => json!({
                "type": "object",
                "properties": {
                    "target_slug": { "type": "string" },
                    "page_type": { "type": "string" },
                    "title": { "type": "string" },
                    "layer": {
                        "type": "string",
                        "description": "Cognitive layer: FACT, EXT_VIEW, MY_STANCE, or AI_INFERENCE"
                    },
                    "summary": { "type": "string" },
                    "content_markdown": { "type": "string" },
                    "sources": { "type": "array", "items": { "type": "string" } },
                    "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
                },
                "required": ["target_slug", "layer", "summary", "content_markdown"]
            }),
            Self::StudioCreateBlueprint => json!({
                "type": "object",
                "properties": {
                    "topic": { "type": "string" },
                    "output_kind": { "type": "string", "description": "article, report, speech, or ppt" },
                    "target_audience": { "type": "string" },
                    "key_points": { "type": "array", "items": { "type": "string" } },
                    "evidence_refs": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["topic", "output_kind"]
            }),
        }
    }
}

pub type ActiveTurnPermitSlot = Arc<Mutex<Option<Arc<dyn TurnPermitScope>>>>;
pub(crate) type ActiveTurnContextSlot = Arc<Mutex<Option<TurnContext>>>;

pub(crate) async fn with_suspended_turn_permit<F, T>(
    slot: &ActiveTurnPermitSlot,
    tokio_handle: tokio::runtime::Handle,
    fut: F,
) -> T
where
    F: Future<Output = T>,
{
    let scope = slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let Some(scope) = scope else {
        return fut.await;
    };
    struct ToolPermitDropGuard(Option<Arc<dyn TurnPermitScope>>);
    impl Drop for ToolPermitDropGuard {
        fn drop(&mut self) {
            if let Some(s) = self.0.take() {
                let _ = s.leave_tool_sync();
            }
        }
    }
    scope.enter_tool();
    let mut guard = ToolPermitDropGuard(Some(Arc::clone(&scope)));
    let out = fut.await;
    guard.0 = None;
    if scope.leave_tool_sync() {
        let scope_for_acq = Arc::clone(&scope);
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio_handle.spawn(async move {
            scope_for_acq.ensure_acquired().await;
            let _ = tx.send(());
        });
        let _ = rx.await;
    }
    out
}

struct DomainTool {
    op: DomainOp,
    backend: Arc<dyn IdeaDigToolBackend>,
    tokio_handle: tokio::runtime::Handle,
    turn_permit_slot: ActiveTurnPermitSlot,
    turn_context_slot: ActiveTurnContextSlot,
}

impl DomainTool {
    fn new(
        op: DomainOp,
        backend: Arc<dyn IdeaDigToolBackend>,
        tokio_handle: tokio::runtime::Handle,
        turn_permit_slot: ActiveTurnPermitSlot,
        turn_context_slot: ActiveTurnContextSlot,
    ) -> Self {
        Self {
            op,
            backend,
            tokio_handle,
            turn_permit_slot,
            turn_context_slot,
        }
    }
}

async fn run_on_tokio<F, T>(handle: &tokio::runtime::Handle, fut: F) -> Result<T, AgentError>
where
    F: Future<Output = Result<T, AgentError>> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    handle.spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.await.map_err(|_| AgentError::HostShutdown)?
}

fn json_tool_output(value: Value, is_error: bool) -> ToolOutput {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    ToolOutput {
        content: vec![ContentBlock::Text(TextContent::new(text))],
        details: Some(value),
        is_error,
    }
}

fn map_tool_err(tool_name: &str, err: AgentError) -> PiError {
    PiError::tool(tool_name, err.to_string())
}

#[async_trait]
impl Tool for DomainTool {
    fn name(&self) -> &str {
        self.op.name()
    }

    fn label(&self) -> &str {
        self.op.label()
    }

    fn description(&self) -> &str {
        self.op.description()
    }

    fn parameters(&self) -> Value {
        self.op.parameters()
    }

    fn effects(&self) -> ToolEffects {
        self.op.effects()
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        input: Value,
        _on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
    ) -> PiResult<ToolOutput> {
        let backend = Arc::clone(&self.backend);
        let op = self.op;
        let tool_name = op.name();
        let tokio_handle = self.tokio_handle.clone();
        let turn_context_slot = Arc::clone(&self.turn_context_slot);

        let result = with_suspended_turn_permit(&self.turn_permit_slot, tokio_handle.clone(), async move {
            match op {
                DomainOp::WikiSearch => {
                    let req: WikiSearchParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.wiki_search(req).await
                    })
                    .await
                }
                DomainOp::WikiRead => {
                    let req: WikiReadParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.wiki_read(req).await
                    })
                    .await
                }
                DomainOp::WikiGraph => {
                    let req: WikiGraphParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.wiki_graph(req).await
                    })
                    .await
                }
                DomainOp::WikiHistory => {
                    let req: WikiHistoryParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.wiki_history(req).await
                    })
                    .await
                }
                DomainOp::WikiList => {
                    let req: WikiListParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.wiki_list(req).await
                    })
                    .await
                }
                DomainOp::CorpusSearch => {
                    let req: CorpusSearchParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.corpus_search(req).await
                    })
                    .await
                }
                DomainOp::FeedQuery => {
                    let req: FeedQueryParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.feed_query(req).await
                    })
                    .await
                }
                DomainOp::ProfileRead => {
                    let req: ProfileReadParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.profile_read(req).await
                    })
                    .await
                }
                DomainOp::SocialSearch => {
                    let req: SocialSearchParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.social_search(req).await
                    })
                    .await
                }
                DomainOp::SocialRead => {
                    let req: SocialReadParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.social_read(req).await
                    })
                    .await
                }
                DomainOp::WikiProposeEvolution => {
                    let ctx = turn_context_slot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone()
                        .ok_or_else(|| PiError::tool(tool_name, "missing active turn context"))?;
                    let req: WikiProposeEvolutionParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.wiki_propose_evolution(ctx, req).await
                    })
                    .await
                }
                DomainOp::StudioCreateBlueprint => {
                    let req: StudioCreateBlueprintParams = serde_json::from_value(input)
                        .map_err(|e| PiError::validation(format!("{tool_name}: {e}")))?;
                    run_on_tokio(&tokio_handle, async move {
                        backend.studio_create_blueprint(req).await
                    })
                    .await
                }
            }
            .map_err(|err| map_tool_err(tool_name, err))
        })
        .await?;

        Ok(json_tool_output(result, false))
    }
}

#[derive(Clone)]
enum SkillRoots {
    Static(Vec<PathBuf>),
    Shared(Arc<RwLock<LoadedSkills>>),
}

impl SkillRoots {
    fn snapshot(&self) -> Vec<PathBuf> {
        match self {
            Self::Static(roots) => roots.clone(),
            Self::Shared(skills) => skills
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .allowed_roots()
                .to_vec(),
        }
    }
}

/// Strictly allowlisted read-only tool for mounted Skills directories.
pub struct SkillReadTool {
    allowed_roots: SkillRoots,
}

impl SkillReadTool {
    pub fn new(allowed_roots: Vec<PathBuf>) -> Self {
        let canonical_roots = allowed_roots
            .into_iter()
            .filter_map(|p| fs::canonicalize(&p).ok())
            .filter(|p| p.is_dir())
            .collect();
        Self {
            allowed_roots: SkillRoots::Static(canonical_roots),
        }
    }

    pub fn from_shared_skills(loaded_skills: Arc<RwLock<LoadedSkills>>) -> Self {
        Self {
            allowed_roots: SkillRoots::Shared(loaded_skills),
        }
    }

    fn resolve_path(&self, raw: &str) -> PiResult<PathBuf> {
        let roots = self.allowed_roots.snapshot();
        resolve_confined_file(raw, &roots, "skill_read")
    }
}

#[async_trait]
impl Tool for SkillReadTool {
    fn name(&self) -> &str {
        "skill_read"
    }

    fn label(&self) -> &str {
        "Skill Read"
    }

    fn description(&self) -> &str {
        "Read a SKILL.md or relative reference file strictly inside mounted skills directories. Read-only."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative path under a mounted skills directory (e.g. pptx/SKILL.md)"
                }
            },
            "required": ["path"]
        })
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::read()
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        input: Value,
        _on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
    ) -> PiResult<ToolOutput> {
        let path_str = input
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| PiError::validation("skill_read requires string field 'path'"))?;
        let canonical = self.resolve_path(path_str)?;
        let text = read_bounded_utf8(&canonical, "skill_read")?;
        Ok(ToolOutput {
            content: vec![ContentBlock::Text(TextContent::new(text))],
            details: Some(json!({ "path": canonical.display().to_string() })),
            is_error: false,
        })
    }
}

/// Project-dir-only read tool replacing Pi's built-in `read` in `StudioPptx(Build | Revise)`
/// so `PI_CODING_AGENT_DIR` and host files can never be read.
pub struct StudioReadTool {
    project_root: PathBuf,
}

impl StudioReadTool {
    pub fn new(export_dir: &Path) -> Self {
        let project_root =
            fs::canonicalize(export_dir).unwrap_or_else(|_| export_dir.to_path_buf());
        Self { project_root }
    }
}

#[async_trait]
impl Tool for StudioReadTool {
    fn name(&self) -> &str {
        "studio_read"
    }

    fn label(&self) -> &str {
        "Studio Read"
    }

    fn description(&self) -> &str {
        "Read a file strictly inside the active StudioPptx project export directory. Read-only."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative path inside the active studio-<project_id> export directory"
                },
                "offset": { "type": "integer", "minimum": 1 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 2000 }
            },
            "required": ["path"]
        })
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::read()
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        input: Value,
        _on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
    ) -> PiResult<ToolOutput> {
        let path_str = input
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| PiError::validation("studio_read requires string field 'path'"))?;
        let roots = vec![
            fs::canonicalize(&self.project_root).unwrap_or_else(|_| self.project_root.clone()),
        ];
        let canonical = resolve_confined_file(path_str, &roots, "studio_read")?;
        let full = read_bounded_utf8(&canonical, "studio_read")?;

        let offset = input
            .get("offset")
            .and_then(Value::as_u64)
            .map(|n| usize::try_from(n).unwrap_or(1).saturating_sub(1))
            .unwrap_or(0);
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| usize::try_from(n).unwrap_or(2000));

        let sliced = if offset > 0 || limit.is_some() {
            let lines: Vec<&str> = full.lines().collect();
            let start = offset.min(lines.len());
            let end = limit
                .map(|l| start.saturating_add(l).min(lines.len()))
                .unwrap_or(lines.len());
            lines[start..end].join("\n")
        } else {
            full
        };

        Ok(ToolOutput {
            content: vec![ContentBlock::Text(TextContent::new(sliced))],
            details: Some(json!({ "path": canonical.display().to_string() })),
            is_error: false,
        })
    }
}

/// Sandboxed Python execution tool for `StudioPptx(Build | Revise)`.
pub struct StudioRunPptxPythonTool {
    export_dir: PathBuf,
    python_bin: Option<PathBuf>,
    tokio_handle: tokio::runtime::Handle,
    turn_permit_slot: ActiveTurnPermitSlot,
}

impl StudioRunPptxPythonTool {
    pub fn new(
        export_dir: PathBuf,
        python_bin: Option<PathBuf>,
        tokio_handle: tokio::runtime::Handle,
    ) -> Self {
        Self::with_turn_permit_slot(
            export_dir,
            python_bin,
            tokio_handle,
            Arc::new(Mutex::new(None)),
        )
    }

    pub fn with_turn_permit_slot(
        export_dir: PathBuf,
        python_bin: Option<PathBuf>,
        tokio_handle: tokio::runtime::Handle,
        turn_permit_slot: ActiveTurnPermitSlot,
    ) -> Self {
        Self {
            export_dir,
            python_bin,
            tokio_handle,
            turn_permit_slot,
        }
    }
}

#[async_trait]
impl Tool for StudioRunPptxPythonTool {
    fn name(&self) -> &str {
        "studio_run_pptx_python"
    }

    fn label(&self) -> &str {
        "Run Sandboxed PPTX Python"
    }

    fn description(&self) -> &str {
        "Execute a .py script inside the isolated StudioPptx export directory under OS sandbox (no network, cleared env, write access limited to project export dir)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "script_path": {
                    "type": "string",
                    "description": "Relative .py script path inside the studio project directory (e.g. build_deck.py)"
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 300
                }
            },
            "required": ["script_path"]
        })
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::process().union(ToolEffects::write())
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        input: Value,
        _on_update: Option<Box<dyn Fn(ToolUpdate) + Send + Sync>>,
    ) -> PiResult<ToolOutput> {
        let script_path = input
            .get("script_path")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                PiError::validation("studio_run_pptx_python requires string field 'script_path'")
            })?
            .to_string();
        let timeout_secs = input
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_SANDBOX_TIMEOUT_SECS)
            .clamp(1, MAX_SANDBOX_TIMEOUT_SECS);

        let export_dir = self.export_dir.clone();
        let python_bin = self.python_bin.clone();
        let tokio_handle = self.tokio_handle.clone();
        let exec = with_suspended_turn_permit(&self.turn_permit_slot, tokio_handle.clone(), async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            tokio_handle.spawn_blocking(move || {
                let res = run_sandboxed_pptx_python(
                    &export_dir,
                    &script_path,
                    python_bin.as_deref(),
                    Duration::from_secs(timeout_secs),
                );
                let _ = tx.send(res);
            });

            rx.await
                .map_err(|_| PiError::tool("studio_run_pptx_python", "Sandbox worker canceled"))?
                .map_err(|err| PiError::tool("studio_run_pptx_python", err.to_string()))
        })
        .await?;

        let is_error = exec.exit_code != 0;
        let payload = serde_json::to_value(&exec)
            .map_err(|err| PiError::tool("studio_run_pptx_python", err.to_string()))?;
        Ok(json_tool_output(payload, is_error))
    }
}

fn resolve_confined_file(
    raw: &str,
    allowed_roots: &[PathBuf],
    tool_name: &str,
) -> PiResult<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(PiError::validation(format!(
            "{tool_name}: path must be non-empty and contain no NUL bytes"
        )));
    }
    if allowed_roots.is_empty() {
        return Err(PiError::validation(format!(
            "{tool_name}: no allowed roots configured"
        )));
    }

    let req_path = Path::new(trimmed);
    for component in req_path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(PiError::validation(format!(
                "{tool_name}: path traversal ('..') is forbidden: {trimmed}"
            )));
        }
    }

    if req_path.is_absolute() {
        let canonical = fs::canonicalize(req_path).map_err(|err| {
            PiError::validation(format!("{tool_name}: cannot resolve path '{trimmed}': {err}"))
        })?;
        if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
            return Err(PiError::validation(format!(
                "{tool_name}: path escapes allowed directories: {trimmed}"
            )));
        }
        if !canonical.is_file() {
            return Err(PiError::validation(format!(
                "{tool_name}: path is not a regular file: {trimmed}"
            )));
        }
        return Ok(canonical);
    }

    for root in allowed_roots {
        let candidate = root.join(req_path);
        if candidate.exists() {
            let canonical = fs::canonicalize(&candidate).map_err(|err| {
                PiError::validation(format!(
                    "{tool_name}: cannot resolve path '{trimmed}': {err}"
                ))
            })?;
            if !canonical.starts_with(root) {
                return Err(PiError::validation(format!(
                    "{tool_name}: symlink escapes allowed directory: {trimmed}"
                )));
            }
            if !canonical.is_file() {
                return Err(PiError::validation(format!(
                    "{tool_name}: path is not a regular file: {trimmed}"
                )));
            }
            return Ok(canonical);
        }
    }

    Err(PiError::validation(format!(
        "{tool_name}: file not found inside allowed directories: {trimmed}"
    )))
}

fn read_bounded_utf8(path: &Path, tool_name: &str) -> PiResult<String> {
    let meta = fs::metadata(path).map_err(|err| PiError::tool(tool_name, err.to_string()))?;
    if meta.len() > MAX_READ_BYTES {
        return Err(PiError::validation(format!(
            "{tool_name}: file exceeds {MAX_READ_BYTES} byte safety limit"
        )));
    }
    fs::read_to_string(path).map_err(|err| PiError::tool(tool_name, err.to_string()))
}

fn build_read_only_tools_with_roots(
    backend: Arc<dyn IdeaDigToolBackend>,
    tokio_handle: tokio::runtime::Handle,
    skill_roots: SkillRoots,
    turn_permit_slot: ActiveTurnPermitSlot,
    turn_context_slot: ActiveTurnContextSlot,
) -> Vec<Box<dyn Tool>> {
    let ops = [
        DomainOp::WikiSearch,
        DomainOp::WikiRead,
        DomainOp::WikiGraph,
        DomainOp::WikiHistory,
        DomainOp::WikiList,
        DomainOp::CorpusSearch,
        DomainOp::FeedQuery,
        DomainOp::ProfileRead,
        DomainOp::SocialSearch,
        DomainOp::SocialRead,
    ];
    let mut tools: Vec<Box<dyn Tool>> = ops
        .into_iter()
        .map(|op| {
            Box::new(DomainTool::new(
                op,
                Arc::clone(&backend),
                tokio_handle.clone(),
                Arc::clone(&turn_permit_slot),
                Arc::clone(&turn_context_slot),
            )) as Box<dyn Tool>
        })
        .collect();
    let skill_tool = match skill_roots {
        SkillRoots::Static(roots) => SkillReadTool::new(roots),
        SkillRoots::Shared(shared) => SkillReadTool::from_shared_skills(shared),
    };
    tools.push(Box::new(skill_tool));
    tools
}

/// Instantiates all 10 read-only IdeaDig domain tools + `skill_read`.
pub fn build_read_only_tools(
    backend: Arc<dyn IdeaDigToolBackend>,
    tokio_handle: tokio::runtime::Handle,
    skill_roots: Vec<PathBuf>,
) -> Vec<Box<dyn Tool>> {
    build_read_only_tools_with_roots(
        backend,
        tokio_handle,
        SkillRoots::Static(skill_roots),
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(None)),
    )
}

fn build_tool_registry_with_roots(
    mode: &AgentMode,
    backend: Arc<dyn IdeaDigToolBackend>,
    tokio_handle: tokio::runtime::Handle,
    skill_roots: SkillRoots,
    python_bin: Option<PathBuf>,
    turn_permit_slot: ActiveTurnPermitSlot,
    turn_context_slot: ActiveTurnContextSlot,
    config: Option<&Config>,
) -> ToolRegistry {
    let mut registry = ToolRegistry::without_builtins(config);

    let read_only = build_read_only_tools_with_roots(
        Arc::clone(&backend),
        tokio_handle.clone(),
        skill_roots,
        Arc::clone(&turn_permit_slot),
        Arc::clone(&turn_context_slot),
    );
    registry.extend(read_only);

    match mode {
        AgentMode::WikiChat => {
            registry.push(Box::new(DomainTool::new(
                DomainOp::WikiProposeEvolution,
                Arc::clone(&backend),
                tokio_handle.clone(),
                Arc::clone(&turn_permit_slot),
                Arc::clone(&turn_context_slot),
            )));
            registry.push(Box::new(DomainTool::new(
                DomainOp::StudioCreateBlueprint,
                backend,
                tokio_handle,
                turn_permit_slot,
                turn_context_slot,
            )));
        }
        AgentMode::StudioPptx {
            phase: StudioPptxPhase::Outline,
            ..
        } => {
            // Strict P13 two-step read-only gate: no file mutation or script execution tools.
        }
        AgentMode::StudioPptx {
            export_dir,
            phase: StudioPptxPhase::Build | StudioPptxPhase::Revise,
            ..
        } => {
            registry.push(Box::new(StudioReadTool::new(export_dir)));
            registry.push(create_write_tool(export_dir));
            registry.push(create_edit_tool(export_dir));
            registry.push(create_ls_tool(export_dir));
            registry.push(Box::new(StudioRunPptxPythonTool::with_turn_permit_slot(
                export_dir.clone(),
                python_bin,
                tokio_handle,
                turn_permit_slot,
            )));
        }
    }

    registry
}

/// Builds the mode-gated `ToolRegistry` for IdeaDig.
///
/// - `WikiChat`: `ToolRegistry::without_builtins` + read-only domain tools + `skill_read` +
///   `wiki_propose_evolution` + `studio_create_blueprint` (NO `bash`/`read`/`write`/`edit`/`ls`).
/// - `StudioPptx(Outline)`: read-only domain tools + `skill_read` ONLY (NO write/edit/`studio_run_pptx_python`).
/// - `StudioPptx(Build | Revise)`: read-only domain tools + `skill_read` + project-dir-only
///   `studio_read` (NEVER Pi's built-in `read`) + cwd-locked `write`/`edit`/`ls` +
///   `studio_run_pptx_python` (NEVER `bash`).
pub fn build_tool_registry(
    mode: &AgentMode,
    backend: Arc<dyn IdeaDigToolBackend>,
    tokio_handle: tokio::runtime::Handle,
    skill_roots: Vec<PathBuf>,
    python_bin: Option<PathBuf>,
    config: Option<&Config>,
) -> ToolRegistry {
    build_tool_registry_with_roots(
        mode,
        backend,
        tokio_handle,
        SkillRoots::Static(skill_roots),
        python_bin,
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(None)),
        config,
    )
}

/// `pi::sdk::ToolFactory` wiring IdeaDig's mode-gated [`ToolRegistry`] into `create_agent_session`.
pub struct IdeaDigToolFactory {
    mode: AgentMode,
    backend: Arc<dyn IdeaDigToolBackend>,
    tokio_handle: tokio::runtime::Handle,
    skill_roots: SkillRoots,
    python_bin: Option<PathBuf>,
    turn_permit_slot: ActiveTurnPermitSlot,
    turn_context_slot: ActiveTurnContextSlot,
}

impl IdeaDigToolFactory {
    pub fn new(
        mode: AgentMode,
        backend: Arc<dyn IdeaDigToolBackend>,
        tokio_handle: tokio::runtime::Handle,
        skill_roots: Vec<PathBuf>,
        python_bin: Option<PathBuf>,
    ) -> Self {
        Self {
            mode,
            backend,
            tokio_handle,
            skill_roots: SkillRoots::Static(skill_roots),
            python_bin,
            turn_permit_slot: Arc::new(Mutex::new(None)),
            turn_context_slot: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_shared_skills(
        mode: AgentMode,
        backend: Arc<dyn IdeaDigToolBackend>,
        tokio_handle: tokio::runtime::Handle,
        loaded_skills: Arc<RwLock<LoadedSkills>>,
        python_bin: Option<PathBuf>,
        turn_permit_slot: ActiveTurnPermitSlot,
    ) -> Self {
        Self {
            mode,
            backend,
            tokio_handle,
            skill_roots: SkillRoots::Shared(loaded_skills),
            python_bin,
            turn_permit_slot,
            turn_context_slot: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn with_turn_context_slot(
        mut self,
        turn_context_slot: ActiveTurnContextSlot,
    ) -> Self {
        self.turn_context_slot = turn_context_slot;
        self
    }
}

impl ToolFactory for IdeaDigToolFactory {
    fn create_tool_registry(&self, _enabled: &[&str], _cwd: &Path, config: &Config) -> ToolRegistry {
        build_tool_registry_with_roots(
            &self.mode,
            Arc::clone(&self.backend),
            self.tokio_handle.clone(),
            self.skill_roots.clone(),
            self.python_bin.clone(),
            Arc::clone(&self.turn_permit_slot),
            Arc::clone(&self.turn_context_slot),
            Some(config),
        )
    }
}
