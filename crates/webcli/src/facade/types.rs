use crate::catalog::CatalogSnapshot;
use crate::config::{CallRequest, CallResult, ProfileSelection};
use crate::error::WebCliError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Decoupled execution/discovery contract consumed by the Facade and LLM meta-tools.
/// Implemented by `WebCli` during assembly (Task 9) and mocked in unit tests.
pub trait FacadeCaller: Send + Sync {
    fn call_adapter(
        &self,
        req: CallRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>>;

    fn catalog(&self) -> Arc<CatalogSnapshot>;

    fn auth_status_summary(
        &self,
        sites: Option<Vec<String>>,
        quick: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Value, WebCliError>> + Send + '_>>;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchQuery {
    pub site: String,
    pub keyword: String,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub profile: Option<ProfileSelection>,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

impl SearchQuery {
    pub fn new(site: impl Into<String>, keyword: impl Into<String>) -> Self {
        Self {
            site: site.into(),
            keyword: keyword.into(),
            limit: None,
            sort: None,
            profile: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchItemKind {
    Post,
    User,
    Video,
    Article,
    Topic,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub likes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collects: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shares: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub views: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchItem {
    pub site: String,
    pub id: Option<String>,
    pub locator: String,
    pub kind: SearchItemKind,
    pub title: Option<String>,
    pub snippet: Option<String>,
    pub author: Option<String>,
    pub url: Option<String>,
    pub published_at: Option<String>,
    pub metrics: Metrics,
    pub media: Vec<String>,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub site: String,
    pub keyword: String,
    pub items: Vec<SearchItem>,
    pub raw: Value,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentKind {
    Post,
    Note,
    Video,
    Article,
    Question,
    Answer,
    Thread,
    Topic,
    Subject,
    Web,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReadTarget {
    Url {
        url: String,
        #[serde(default)]
        profile: Option<ProfileSelection>,
    },
    Id {
        site: String,
        id: String,
        #[serde(default)]
        kind: Option<ContentKind>,
        #[serde(default)]
        profile: Option<ProfileSelection>,
        #[serde(default)]
        extra: Map<String, Value>,
    },
}

impl ReadTarget {
    pub fn profile(&self) -> Option<&ProfileSelection> {
        match self {
            Self::Url { profile, .. } => profile.as_ref(),
            Self::Id { profile, .. } => profile.as_ref(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comment {
    pub id: Option<String>,
    pub parent_id: Option<String>,
    pub author: Option<String>,
    pub content: String,
    pub published_at: Option<String>,
    pub likes: Option<i64>,
    pub replies_count: Option<u64>,
    pub replies: Vec<Comment>,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentDetail {
    pub site: String,
    pub id: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub url: Option<String>,
    pub published_at: Option<String>,
    pub markdown: String,
    pub plain_text: String,
    pub media: Vec<String>,
    pub metrics: Metrics,
    pub comments_preview: Vec<Comment>,
    pub source_kind: ContentKind,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CommentsTarget {
    Url { url: String },
    Id { site: String, id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentsQuery {
    pub target: CommentsTarget,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub with_replies: Option<bool>,
    #[serde(default)]
    pub profile: Option<ProfileSelection>,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentsResult {
    pub site: String,
    pub target_id: String,
    pub comments: Vec<Comment>,
    pub raw: Value,
    pub elapsed_ms: u64,
}
