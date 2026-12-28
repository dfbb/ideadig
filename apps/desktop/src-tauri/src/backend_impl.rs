//! Concrete [`ideadig_agent::IdeaDigToolBackend`] bridging Pi Agent domain tools
//! directly to IdeaDig's local `WikiStore`, `Database`, `SocialConnector`, `WikiUpdater`,
//! and `DocStudioService`.

use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use ideadig_agent::{
    AgentError, CorpusSearchParams, FeedQueryParams, IdeaDigToolBackend, ProfileReadParams,
    SocialReadParams, SocialSearchParams, StudioCreateBlueprintParams, TurnPermitScope,
    WikiGraphParams, WikiHistoryParams, WikiListParams, WikiProposeEvolutionParams, WikiReadParams,
    WikiSearchParams,
};
use ideadig_connectors::SocialConnector;
use ideadig_core::feedback::{FeedPoolAndFeedback, FeedView, FeedViewQuery};
use ideadig_core::{
    AppPaths, BlueprintRequest, Database, DocStudioService, StudioProjectRow,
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
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub turn_id: Option<String>,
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
    paths: Arc<RwLock<AppPaths>>,
    db: Arc<RwLock<Arc<Database>>>,
    wiki_store: Arc<RwLock<Arc<WikiStore>>>,
    social: Arc<RwLock<Arc<SocialConnector>>>,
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
            paths: Arc::new(RwLock::new(paths)),
            db: Arc::new(RwLock::new(db)),
            wiki_store: Arc::new(RwLock::new(wiki_store)),
            social: Arc::new(RwLock::new(social)),
            wiki_updater: Arc::new(RwLock::new(wiki_updater)),
            doc_studio: Arc::new(RwLock::new(doc_studio)),
            pending_proposals: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn paths(&self) -> AppPaths {
        self.paths
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn db(&self) -> Arc<Database> {
        Arc::clone(
            &self
                .db
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn wiki_store(&self) -> Arc<WikiStore> {
        Arc::clone(
            &self
                .wiki_store
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn social(&self) -> Arc<SocialConnector> {
        Arc::clone(
            &self
                .social
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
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

    pub fn update_storage_and_services(
        &self,
        paths: AppPaths,
        db: Arc<Database>,
        wiki_store: Arc<WikiStore>,
        social: Arc<SocialConnector>,
        wiki_updater: WikiUpdater,
        doc_studio: DocStudioService,
    ) {
        *self
            .paths
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = paths;
        *self
            .db
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = db;
        *self
            .wiki_store
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = wiki_store;
        *self
            .social
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = social;
        self.update_services(wiki_updater, doc_studio);
    }

    pub fn wiki_updater(&self) -> WikiUpdater {
        self.wiki_updater
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Associates the latest unbound proposal with the originating `(session_id, turn_id)`
    /// so cross-session confirmations never steal another conversation's proposal.
    pub fn bind_latest_proposal_context(&self, session_id: &str, turn_id: &str) -> Option<PendingEvolutionProposal> {
        let mut guard = self
            .pending_proposals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let idx = guard
            .iter()
            .rposition(|p| p.session_id.is_none())
            .or_else(|| guard.len().checked_sub(1))?;
        let prop = &mut guard[idx];
        prop.session_id = Some(session_id.to_owned());
        prop.turn_id = Some(turn_id.to_owned());
        Some(prop.clone())
    }

    /// Takes the pending evolution proposal belonging to `(session_id, turn_id)` (or the latest
    /// unbound proposal if none were bound yet). Never consumes a proposal tagged with a
    /// different session ID.
    pub fn take_proposal_for_turn(
        &self,
        session_id: &str,
        turn_id: Option<&str>,
    ) -> Option<PendingEvolutionProposal> {
        let mut guard = self
            .pending_proposals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(tid) = turn_id
            && let Some(idx) = guard.iter().rposition(|p| {
                p.session_id.as_deref() == Some(session_id) && p.turn_id.as_deref() == Some(tid)
            })
        {
            return Some(guard.remove(idx));
        }
        if let Some(idx) = guard
            .iter()
            .rposition(|p| p.session_id.as_deref() == Some(session_id))
        {
            return Some(guard.remove(idx));
        }
        if let Some(idx) = guard.iter().rposition(|p| p.session_id.is_none()) {
            return Some(guard.remove(idx));
        }
        None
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

fn parse_feed_view(raw: Option<&str>) -> FeedView {
    match raw.map(str::trim).unwrap_or("").to_ascii_lowercase().as_str() {
        "recommended" => FeedView::Recommended,
        "all_rss" => FeedView::AllRss,
        "active_search" => FeedView::ActiveSearch,
        "high_gain" => FeedView::HighGain,
        "bookmarks" => FeedView::Bookmarks,
        _ => FeedView::AllNonBookmark,
    }
}

struct CoreTurnPermitState {
    active_tools: usize,
    closed: bool,
    permit: Option<ideadig_core::LlmConcurrencyPermit>,
}

struct CoreTurnPermitScope {
    want_local_gpu: bool,
    state: Mutex<CoreTurnPermitState>,
}

impl CoreTurnPermitScope {
    async fn acquire_one(want_local_gpu: bool) -> ideadig_core::LlmConcurrencyPermit {
        if want_local_gpu {
            ideadig_core::with_llm_priority(
                ideadig_core::LlmPriority::Foreground,
                ideadig_core::LocalGpuPriorityLimiter::global().acquire(),
            )
            .await
        } else {
            ideadig_core::LlmConcurrencyLimiter::global()
                .acquire()
                .await
        }
    }
}

#[async_trait]
impl TurnPermitScope for CoreTurnPermitScope {
    fn enter_tool(&self) {
        let dropped = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.active_tools = st.active_tools.saturating_add(1);
            st.permit.take()
        };
        drop(dropped);
    }

    fn leave_tool_sync(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.active_tools = st.active_tools.saturating_sub(1);
        st.active_tools == 0 && !st.closed && st.permit.is_none()
    }

    async fn ensure_acquired(&self) {
        {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if st.closed || st.active_tools > 0 || st.permit.is_some() {
                return;
            }
        }
        let permit = Self::acquire_one(self.want_local_gpu).await;
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !st.closed && st.active_tools == 0 && st.permit.is_none() {
            st.permit = Some(permit);
        }
    }

    fn close(&self) {
        let dropped = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.closed = true;
            st.permit.take()
        };
        drop(dropped);
    }
}

#[async_trait]
impl IdeaDigToolBackend for CoreToolBackend {
    async fn acquire_turn_permit(&self, base_url: &str) -> Arc<dyn TurnPermitScope> {
        let want_local_gpu = ideadig_core::is_loopback_url(base_url);
        let permit = CoreTurnPermitScope::acquire_one(want_local_gpu).await;
        Arc::new(CoreTurnPermitScope {
            want_local_gpu,
            state: Mutex::new(CoreTurnPermitState {
                active_tools: 0,
                closed: false,
                permit: Some(permit),
            }),
        })
    }

    async fn wiki_search(&self, req: WikiSearchParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(10).clamp(1, 50);
        let wiki_store = self.wiki_store();
        let hits = wiki_store
            .search(&req.query, req.page_type.as_deref(), limit)
            .map_err(map_core_err)?;

        let filtered: Vec<Value> = hits
            .into_iter()
            .filter(|hit| match req.direction.as_deref() {
                Some(dir) if !dir.trim().is_empty() => {
                    page_matches_direction(&wiki_store, &hit.slug, dir)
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
        let wiki_store = self.wiki_store();
        let page = wiki_store.read(&req.slug).map_err(map_core_err)?;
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
        let wiki_store = self.wiki_store();
        let snap = wiki_store.graph(root, depth).map_err(map_core_err)?;
        Ok(json!({
            "center": req.slug,
            "node_count": snap.node_count,
            "edge_count": snap.edge_count,
            "graph": snap.graph,
        }))
    }

    async fn wiki_history(&self, req: WikiHistoryParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(10).clamp(1, 50);
        let wiki_store = self.wiki_store();
        let commits = wiki_store
            .history(&req.slug, limit)
            .map_err(map_core_err)?;
        Ok(json!({
            "slug": req.slug,
            "commits": commits,
        }))
    }

    async fn wiki_list(&self, req: WikiListParams) -> Result<Value, AgentError> {
        let limit = req.limit.unwrap_or(100).clamp(1, 200);
        let wiki_store = self.wiki_store();
        let pages = wiki_store
            .list(req.page_type.as_deref(), 1, limit)
            .map_err(map_core_err)?;

        let filtered: Vec<Value> = pages
            .into_iter()
            .filter(|p| match req.direction.as_deref() {
                Some(dir) if !dir.trim().is_empty() => {
                    page_matches_direction(&wiki_store, &p.slug, dir)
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
        let db = self.db();
        let hits = db
            .search_corpus(&req.query, limit)
            .map_err(map_core_err)?;
        Ok(json!({
            "query": req.query,
            "count": hits.len(),
            "hits": hits,
        }))
    }

    async fn feed_query(&self, req: FeedQueryParams) -> Result<Value, AgentError> {
        let db = self.db();
        if let Some(item_id) = req
            .item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(r) = db.get_feed_item(item_id).map_err(map_core_err)? {
                let truncate = |s: &str, max: usize| -> String {
                    let mut chars = s.chars();
                    let head: String = chars.by_ref().take(max).collect();
                    if chars.next().is_some() {
                        format!("{head}…")
                    } else {
                        head
                    }
                };
                let item = json!({
                    "id": r.id,
                    "title": r.title,
                    "translated_title": r.translated_title,
                    "platform": r.platform,
                    "author": r.author,
                    "canonical_url": r.canonical_url,
                    "published_at": r.published_at,
                    "feed_date": r.feed_date,
                    "summary_md": r.summary_md,
                    "summary_one_liner": r.summary_one_liner,
                    "recommend_reason": r.recommend_reason,
                    "profile_id": r.profile_id,
                    "info_gain": r.score_info_gain,
                    "rank_score": r.rank_score,
                    "is_bookmark": r.is_bookmark,
                    "read_state": r.read_state,
                    "raw_text": truncate(&r.raw_text, 12_000),
                    "translated_text": r.translated_text.as_deref().map(|t| truncate(t, 12_000)),
                });
                return Ok(json!({
                    "count": 1,
                    "items": [item],
                }));
            }
            return Ok(json!({
                "count": 0,
                "items": [],
            }));
        }

        let limit = req.limit.unwrap_or(20).clamp(1, 100);
        let feedback = req
            .feedback
            .as_deref()
            .or(req.status.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(str::to_owned);
        let query = FeedViewQuery {
            view: parse_feed_view(req.view.as_deref()),
            feed_date: None,
            platform: None,
            feedback,
            unread_only: false,
            search_query: req.query,
            limit,
            offset: 0,
        };
        let rows = FeedPoolAndFeedback::query_view(&db, &query).map_err(map_core_err)?;

        let items: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "title": r.title,
                    "translated_title": r.translated_title,
                    "platform": r.platform,
                    "author": r.author,
                    "canonical_url": r.canonical_url,
                    "published_at": r.published_at,
                    "feed_date": r.feed_date,
                    "summary_md": r.summary_md,
                    "recommend_reason": r.recommend_reason,
                    "profile_id": r.profile_id,
                    "topics": r.topics,
                    "info_gain": r.info_gain,
                    "rank_score": r.rank_score,
                    "in_pool": r.in_pool,
                    "is_bookmark": r.is_bookmark,
                    "bookmarked_in_app": r.bookmarked_in_app,
                    "read_state": r.read_state,
                    "vote_state": r.vote_state,
                    "effective_read": r.effective_read,
                })
            })
            .collect();

        Ok(json!({
            "count": items.len(),
            "items": items,
        }))
    }

    async fn profile_read(&self, req: ProfileReadParams) -> Result<Value, AgentError> {
        let paths = self.paths();
        let target = req
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("all");

        match target {
            "profile" => {
                let profile = load_profile(&paths).map_err(map_core_err)?;
                Ok(json!({ "profile": profile }))
            }
            "interests" => {
                let interests = load_interests(&paths).map_err(map_core_err)?;
                Ok(json!({ "interests": interests }))
            }
            "methodology" => {
                let methodology = load_methodology(&paths).map_err(map_core_err)?;
                Ok(json!({ "methodology": methodology }))
            }
            _ => {
                let profile = load_profile(&paths).map_err(map_core_err)?;
                let interests = load_interests(&paths).map_err(map_core_err)?;
                let methodology = load_methodology(&paths).map_err(map_core_err)?;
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
        let paths = self.paths();
        let social = self.social();
        let platforms: Vec<String> = match req.platforms {
            Some(list) if !list.is_empty() => list,
            _ => load_settings(&paths)
                .map(|s| s.enabled_search_platforms)
                .unwrap_or_else(|_| vec!["hackernews".to_owned(), "arxiv".to_owned()]),
        };

        let per_platform = (total_limit / platforms.len().max(1)).clamp(3, 15);
        let mut results = Vec::new();
        let mut errors = Vec::new();

        for platform in platforms {
            match social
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
        let social = self.social();
        let content = social
            .hydrate_full_text(&req.url, "")
            .await
            .map_err(|e| AgentError::Backend(format!("social_read failed: {e}")))?;

        let comments = if req.include_comments.unwrap_or(false) {
            social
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
            session_id: None,
            turn_id: None,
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
            self.db()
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

        match ideadig_core::with_llm_priority(
            ideadig_core::LlmPriority::Foreground,
            doc_studio.generate_blueprint(BlueprintRequest {
                topic: req.topic.clone(),
                output_kind: req.output_kind.clone(),
                target_audience: req.target_audience.clone(),
                target_length_words: None,
                extra_instructions: extra,
            }),
        )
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
                self.db()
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
