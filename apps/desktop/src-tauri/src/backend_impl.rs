//! Concrete [`ideadig_agent::IdeaDigToolBackend`] bridging Pi Agent domain tools
//! directly to IdeaDig's local `WikiStore`, `Database`, `SocialConnector`, `WikiUpdater`,
//! and `DocStudioService`.

use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use ideadig_agent::{
    AgentError, CorpusSearchParams, FeedQueryParams, IdeaDigToolBackend, ProfileReadParams,
    SocialReadParams, SocialSearchParams, StudioCreateBlueprintParams, WikiGraphParams,
    WikiHistoryParams, WikiListParams, WikiProposeEvolutionParams, WikiReadParams,
    WikiSearchParams,
};
use ideadig_connectors::SocialConnector;
use ideadig_core::{
    AppPaths, BlueprintRequest, Database, DocStudioService, FeedFilter, StudioProjectRow,
    WikiStore, WikiUpdater, load_interests, load_methodology, load_profile, load_settings,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

/// Structured Wiki evolution proposal captured when Pi calls `wiki_propose_evolution`.
/// Proposals are NEVER written directly to `wiki/`; they await explicit UI confirmation
/// through `pi_confirm_evolution` -> `WikiUpdater`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingEvolutionProposal {
    pub id: String,
    pub target_slug: String,
    pub page_type: Option<String>,
    pub title: Option<String>,
    pub layer: String,
    pub summary: String,
    pub content_markdown: String,
    pub sources: Vec<String>,
    pub confidence: Option<f64>,
    pub created_at: String,
}

/// Direct in-process domain tool backend for `PiAgentHost`.
#[derive(Clone)]
pub struct CoreToolBackend {
    paths: AppPaths,
    db: Arc<Database>,
    wiki_store: Arc<WikiStore>,
    social: Arc<SocialConnector>,
    wiki_updater: Arc<RwLock<WikiUpdater>>,
    doc_studio: Arc<RwLock<DocStudioService>>,
    pending_proposals: Arc<Mutex<Vec<PendingEvolutionProposal>>>,
}

impl CoreToolBackend {
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        wiki_store: Arc<WikiStore>,
        social: Arc<SocialConnector>,
        wiki_updater: WikiUpdater,
        doc_studio: DocStudioService,
    ) -> Self {
        Self {
            paths,
            db,
            wiki_store,
            social,
            wiki_updater: Arc::new(RwLock::new(wiki_updater)),
            doc_studio: Arc::new(RwLock::new(doc_studio)),
            pending_proposals: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn update_services(&self, wiki_updater: WikiUpdater, doc_studio: DocStudioService) {
        *self
            .wiki_updater
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = wiki_updater;
        *self
            .doc_studio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = doc_studio;
    }

    pub fn wiki_updater(&self) -> WikiUpdater {
        self.wiki_updater
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Takes the most recent pending evolution proposal (if any) for confirmation handoff.
    pub fn take_latest_proposal(&self) -> Option<PendingEvolutionProposal> {
        let mut guard = self
            .pending_proposals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pop()
    }

    /// Peeks the most recent pending evolution proposal without removing it.
    pub fn latest_proposal(&self) -> Option<PendingEvolutionProposal> {
        let guard = self
            .pending_proposals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.last().cloned()
    }
}

fn map_core_err(err: ideadig_core::CoreError) -> AgentError {
    AgentError::Backend(err.to_string())
}

fn page_matches_direction(store: &WikiStore, slug: &str, direction: &str) -> bool {
    let needle = direction.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    let Ok(page) = store.read(slug) else {
        return false;
    };
    let fm = &page.frontmatter;
    for key in ["directions", "tags"] {
        if let Some(arr) = fm.get(key).and_then(Value::as_array)
            && arr.iter().any(|v| {
                v.as_str()
                    .is_some_and(|s| s.to_lowercase().contains(&needle))
            })
        {
            return true;
        }
    }
    false
}

fn normalize_read_state_filter(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agree" | "agreed" => "agreed".to_owned(),
        "disagree" | "disagreed" => "disagreed".to_owned(),
        "useless" => "useless".to_owned(),
        "read" => "read".to_owned(),
        "unread" => "unread".to_owned(),
        other => other.to_owned(),
    }
}

#[async_trait]
impl IdeaDigToolBackend for CoreToolBackend {
    async fn wiki_search(&self, req: WikiSearchParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(10).clamp(1, 50);
        let hits = self
            .wiki_store
            .search(&req.query, req.page_type.as_deref(), limit)
            .map_err(map_core_err)?;

        let filtered: Vec<Value> = hits
            .into_iter()
            .filter(|hit| match req.direction.as_deref() {
                Some(dir) if !dir.trim().is_empty() => {
                    page_matches_direction(&self.wiki_store, &hit.slug, dir)
                }
                _ => true,
            })
            .map(|hit| {
                json!({
                    "slug": hit.slug,
                    "uri": hit.uri,
                    "title": hit.title,
                    "score": hit.score,
                    "confidence": hit.confidence,
                    "excerpt": hit.excerpt.unwrap_or_default(),
                })
            })
            .collect();

        Ok(json!({
            "query": req.query,
            "count": filtered.len(),
            "hits": filtered,
        }))
    }

    async fn wiki_read(&self, req: WikiReadParams) -> Result<Value, AgentError> {
        let page = self.wiki_store.read(&req.slug).map_err(map_core_err)?;
        Ok(json!({
            "slug": page.slug,
            "title": page.title,
            "page_type": page.page_type,
            "frontmatter": page.frontmatter,
            "body_md": page.body_md,
        }))
    }

    async fn wiki_graph(&self, req: WikiGraphParams) -> Result<Value, AgentError> {
        let root = (!req.slug.trim().is_empty()).then_some(req.slug.as_str());
        let depth = req.depth.map(|d| usize::from(d.clamp(1, 2)));
        let snap = self.wiki_store.graph(root, depth).map_err(map_core_err)?;
        Ok(json!({
            "center": req.slug,
            "node_count": snap.node_count,
            "edge_count": snap.edge_count,
            "graph": snap.graph,
        }))
    }

    async fn wiki_history(&self, req: WikiHistoryParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(10).clamp(1, 50);
        let commits = self
            .wiki_store
            .history(&req.slug, limit)
            .map_err(map_core_err)?;
        Ok(json!({
            "slug": req.slug,
            "commits": commits,
        }))
    }

    async fn wiki_list(&self, req: WikiListParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(100).clamp(1, 200);
        let pages = self
            .wiki_store
            .list(req.page_type.as_deref(), 1, limit)
            .map_err(map_core_err)?;

        let filtered: Vec<Value> = pages
            .into_iter()
            .filter(|p| match req.direction.as_deref() {
                Some(dir) if !dir.trim().is_empty() => {
                    page_matches_direction(&self.wiki_store, &p.slug, dir)
                }
                _ => true,
            })
            .map(|p| {
                json!({
                    "slug": p.slug,
                    "uri": p.uri,
                    "title": p.title,
                    "page_type": p.page_type,
                    "status": p.status,
                    "confidence": p.confidence,
                })
            })
            .collect();

        Ok(json!({
            "count": filtered.len(),
            "pages": filtered,
        }))
    }

    async fn corpus_search(&self, req: CorpusSearchParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(10).clamp(1, 50);
        let hits = self
            .db
            .search_corpus(&req.query, limit)
            .map_err(map_core_err)?;
        Ok(json!({
            "query": req.query,
            "count": hits.len(),
            "hits": hits,
        }))
    }

    async fn feed_query(&self, req: FeedQueryParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(20).clamp(1, 100);
        let read_state = req
            .feedback
            .as_deref()
            .or(req.status.as_deref())
            .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(normalize_read_state_filter);

        let matched_nodes = if let Some(dir_filter) =
            req.direction.as_deref().filter(|s| !s.trim().is_empty())
        {
            let interests = load_interests(&self.paths).map_err(map_core_err)?;
            let needle = dir_filter.trim().to_lowercase();
            let mut nodes: Vec<String> = interests
                .directions
                .iter()
                .filter(|d| {
                    d.id.to_lowercase() == needle || d.name.to_lowercase().contains(&needle)
                })
                .flat_map(|d| d.nodes.iter().map(|n| n.id.clone()))
                .collect();
            nodes.sort();
            nodes.dedup();
            Some(nodes)
        } else {
            None
        };

        let filter = FeedFilter {
            read_state: read_state.clone(),
            exclude_useless: read_state.as_deref() != Some("useless"),
            matched_nodes,
            search_query: req.query.clone(),
            limit: Some(limit),
            ..Default::default()
        };

        let rows = self.db.query_feed(&filter).map_err(map_core_err)?;

        let items: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "title": r.title,
                    "platform": r.platform,
                    "author": r.author,
                    "canonical_url": r.canonical_url,
                    "published_at": r.published_at,
                    "summary_md": r.summary_md,
                    "recommend_reason": r.recommend_reason,
                    "jev_info_gain": r.jev_info_gain,
                    "jev_matched_node": r.jev_matched_node,
                    "is_bookmark": r.is_bookmark,
                    "read_state": r.read_state,
                    "rank_score": r.rank_score,
                })
            })
            .collect();

        Ok(json!({
            "count": items.len(),
            "items": items,
        }))
    }

    async fn profile_read(&self, req: ProfileReadParams) -> Result<Value, AgentError> {
        let target = req
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("all");

        match target {
            "profile" => {
                let profile = load_profile(&self.paths).map_err(map_core_err)?;
                Ok(json!({ "profile": profile }))
            }
            "interests" => {
                let interests = load_interests(&self.paths).map_err(map_core_err)?;
                Ok(json!({ "interests": interests }))
            }
            "methodology" => {
                let methodology = load_methodology(&self.paths).map_err(map_core_err)?;
                Ok(json!({ "methodology": methodology }))
            }
            _ => {
                let profile = load_profile(&self.paths).map_err(map_core_err)?;
                let interests = load_interests(&self.paths).map_err(map_core_err)?;
                let methodology = load_methodology(&self.paths).map_err(map_core_err)?;
                Ok(json!({
                    "profile": profile,
                    "interests": interests,
                    "methodology": methodology,
                }))
            }
        }
    }

    async fn social_search(&self, req: SocialSearchParams) -> Result<Value, AgentError> {
        let total_limit = req.limit.unwrap_or(10).clamp(1, 30);
        let platforms: Vec<String> = match req.platforms {
            Some(list) if !list.is_empty() => list,
            _ => load_settings(&self.paths)
                .map(|s| s.enabled_search_platforms)
                .unwrap_or_else(|_| vec!["hackernews".to_owned(), "arxiv".to_owned()]),
        };

        let per_platform = (total_limit / platforms.len().max(1)).clamp(3, 15);
        let mut results = Vec::new();
        let mut errors = Vec::new();

        for platform in platforms {
            match self
                .social
                .search_platform(&platform, &req.query, per_platform)
                .await
            {
                Ok(items) => {
                    for item in items {
                        results.push(json!({
                            "external_id": item.external_id,
                            "url": item.url,
                            "title": item.title,
                            "author": item.author,
                            "platform": item.platform,
                            "published_at": item.published_at,
                            "snippet": item.content.chars().take(600).collect::<String>(),
                        }));
                    }
                }
                Err(err) => {
                    errors.push(json!({ "platform": platform, "error": err.to_string() }));
                }
            }
        }

        results.truncate(total_limit);
        Ok(json!({
            "query": req.query,
            "count": results.len(),
            "results": results,
            "errors": errors,
        }))
    }

    async fn social_read(&self, req: SocialReadParams) -> Result<Value, AgentError> {
        let content = self
            .social
            .hydrate_full_text(&req.url, "")
            .await
            .map_err(|e| AgentError::Backend(format!("social_read failed: {e}")))?;

        let comments = if req.include_comments.unwrap_or(false) {
            self.social
                .fetch_comments(&req.url, "", 15)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|c| {
                    json!({
                        "author": c.author.unwrap_or_else(|| "anonymous".to_owned()),
                        "content": c.content,
                        "likes": c.likes,
                        "published_at": c.published_at,
                    })
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        Ok(json!({
            "url": req.url,
            "content": content,
            "comments": comments,
        }))
    }

    async fn wiki_propose_evolution(
        &self,
        req: WikiProposeEvolutionParams,
    ) -> Result<Value, AgentError> {
        let proposal = PendingEvolutionProposal {
            id: format!("prop_{}", Uuid::new_v4().simple()),
            target_slug: req.target_slug.clone(),
            page_type: req.page_type.clone(),
            title: req.title.clone(),
            layer: req.layer.clone(),
            summary: req.summary.clone(),
            content_markdown: req.content_markdown.clone(),
            sources: req.sources.clone(),
            confidence: req.confidence,
            created_at: Utc::now().to_rfc3339(),
        };

        {
            let mut guard = self
                .pending_proposals
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.push(proposal.clone());
            if guard.len() > 32 {
                let overflow = guard.len() - 32;
                guard.drain(0..overflow);
            }
        }

        Ok(json!({
            "status": "pending_confirmation",
            "proposal_id": proposal.id,
            "target_slug": proposal.target_slug,
            "layer": proposal.layer,
            "summary": proposal.summary,
            "message": "Proposal recorded for explicit user confirmation via WikiUpdater.",
        }))
    }

    async fn studio_create_blueprint(
        &self,
        req: StudioCreateBlueprintParams,
    ) -> Result<Value, AgentError> {
        if req.output_kind.eq_ignore_ascii_case("ppt") {
            let project = StudioProjectRow {
                id: format!("studio_{}", Uuid::new_v4().simple()),
                topic: req.topic.clone(),
                output_kind: "ppt".to_owned(),
                pi_session_id: None,
                blueprint_json: None,
                draft_md: None,
                last_export_path: None,
                updated_at: Utc::now().to_rfc3339(),
            };
            self.db
                .upsert_studio_project(&project)
                .map_err(map_core_err)?;
            return Ok(json!({
                "status": "created",
                "project_id": project.id,
                "topic": project.topic,
                "output_kind": project.output_kind,
            }));
        }

        let extra = if req.key_points.is_empty() && req.evidence_refs.is_empty() {
            None
        } else {
            Some(format!(
                "Key points: {:?}\nEvidence refs: {:?}",
                req.key_points, req.evidence_refs
            ))
        };

        let doc_studio = self
            .doc_studio
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();

        match doc_studio
            .generate_blueprint(BlueprintRequest {
                topic: req.topic.clone(),
                output_kind: req.output_kind.clone(),
                target_audience: req.target_audience.clone(),
                target_length_words: None,
                extra_instructions: extra,
            })
            .await
        {
            Ok((project, blueprint)) => Ok(json!({
                "status": "created",
                "project_id": project.id,
                "topic": project.topic,
                "output_kind": project.output_kind,
                "core_thesis": blueprint.core_thesis,
            })),
            Err(_) => {
                // Offline fallback: persist project stub so handoff to Studio never drops work.
                let project = StudioProjectRow {
                    id: format!("studio_{}", Uuid::new_v4().simple()),
                    topic: req.topic.clone(),
                    output_kind: req.output_kind.clone(),
                    pi_session_id: None,
                    blueprint_json: None,
                    draft_md: None,
                    last_export_path: None,
                    updated_at: Utc::now().to_rfc3339(),
                };
                self.db
                    .upsert_studio_project(&project)
                    .map_err(map_core_err)?;
                Ok(json!({
                    "status": "created_stub",
                    "project_id": project.id,
                    "topic": project.topic,
                    "output_kind": project.output_kind,
                }))
            }
        }
    }
}
