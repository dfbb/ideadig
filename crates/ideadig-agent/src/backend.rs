use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AgentError;

/// Host-injected session and turn identity bound to each Pi Agent invocation.
/// Never read from LLM tool JSON arguments.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TurnContext {
    pub session_id: String,
    pub turn_id: String,
}

/// Scoped concurrency/GPU-priority permit held during a Pi Agent provider request
/// and temporarily released while executing local tools or waiting on user approval
/// (preventing self-deadlock when a tool such as `studio_create_blueprint` invokes `LlmClient`
/// while the active pool limit is `1`).
#[async_trait]
pub trait TurnPermitScope: Send + Sync {
    /// Marks entry into a tool/approval execution and immediately drops any currently held permit.
    fn enter_tool(&self);
    /// Marks completion of a tool/approval execution and returns `true` when all in-flight tools
    /// have finished and the turn is still open so the permit should be re-acquired.
    fn leave_tool_sync(&self) -> bool;
    /// Re-acquires the turn permit if `active_tools == 0` and the turn has not closed.
    async fn ensure_acquired(&self);
    /// Closes the turn scope permanently and drops any held permit.
    fn close(&self);
}

struct NoopTurnPermitScope;

#[async_trait]
impl TurnPermitScope for NoopTurnPermitScope {
    fn enter_tool(&self) {}
    fn leave_tool_sync(&self) -> bool {
        false
    }
    async fn ensure_acquired(&self) {}
    fn close(&self) {}
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSearchParams {
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub page_type: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiReadParams {
    pub slug: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiGraphParams {
    pub slug: String,
    #[serde(default)]
    pub depth: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiHistoryParams {
    pub slug: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiListParams {
    #[serde(default)]
    pub page_type: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusSearchParams {
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedQueryParams {
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub feedback: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileReadParams {
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocialSearchParams {
    pub query: String,
    #[serde(default)]
    pub platforms: Option<Vec<String>>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocialReadParams {
    pub url: String,
    #[serde(default)]
    pub include_comments: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiProposeEvolutionParams {
    pub target_slug: String,
    #[serde(default)]
    pub page_type: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    pub layer: String,
    pub summary: String,
    pub content_markdown: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioCreateBlueprintParams {
    pub topic: String,
    pub output_kind: String,
    #[serde(default)]
    pub target_audience: Option<String>,
    #[serde(default)]
    pub key_points: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

/// Domain backend bridging Pi Agent domain tools to IdeaDig's local stores and connectors.
#[async_trait]
pub trait IdeaDigToolBackend: Send + Sync {
    async fn wiki_search(&self, req: WikiSearchParams) -> Result<Value, AgentError>;
    async fn wiki_read(&self, req: WikiReadParams) -> Result<Value, AgentError>;
    async fn wiki_graph(&self, req: WikiGraphParams) -> Result<Value, AgentError>;
    async fn wiki_history(&self, req: WikiHistoryParams) -> Result<Value, AgentError>;
    async fn wiki_list(&self, req: WikiListParams) -> Result<Value, AgentError>;
    async fn corpus_search(&self, req: CorpusSearchParams) -> Result<Value, AgentError>;
    async fn feed_query(&self, req: FeedQueryParams) -> Result<Value, AgentError>;
    async fn profile_read(&self, req: ProfileReadParams) -> Result<Value, AgentError>;
    async fn social_search(&self, req: SocialSearchParams) -> Result<Value, AgentError>;
    async fn social_read(&self, req: SocialReadParams) -> Result<Value, AgentError>;
    async fn wiki_propose_evolution(
        &self,
        ctx: TurnContext,
        req: WikiProposeEvolutionParams,
    ) -> Result<Value, AgentError>;
    async fn studio_create_blueprint(
        &self,
        req: StudioCreateBlueprintParams,
    ) -> Result<Value, AgentError>;

    /// Acquires a scoped concurrency/GPU-priority permit for a foreground Pi Agent turn
    /// against `base_url` (suspended during tool execution and closed when the turn finishes).
    async fn acquire_turn_permit(&self, _base_url: &str) -> Arc<dyn TurnPermitScope> {
        Arc::new(NoopTurnPermitScope)
    }
}
