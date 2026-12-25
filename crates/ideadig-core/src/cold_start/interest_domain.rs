//! `InterestDomain` deep module (C4): owns weight-free **兴趣方向** skeleton management,
//! dynamic search-node scoring, cold-start & upgrade bootstrap, and versioned **兴趣画像** /
//! **个性化评分规则** evolution without ever reading `profile.yaml` (**用户立场**).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::{
    Direction, InterestNode, InterestsConfig, NO_INTERESTS_ERROR, PendingInterestCandidate,
    load_interests, load_settings, update_interests,
};
use crate::content_profile::ContentProfileCatalog;
use crate::db::{
    ArticleRow, Database, FeedbackItemStateRow, InterestPersonaVersionRow,
    MAX_RETAINED_VERSION_SNAPSHOTS, ProfileScoringRuleVersionRow,
};
use crate::error::{CoreError, Result};
use crate::llm::LlmClient;
use crate::local_ranker::{LocalInterestModel, ScoredInterestNode};
use crate::paths::AppPaths;
use crate::prompts::{
    P27EvolveInput, P27FeedbackItem, P27InterestProfile, P27ProfileTarget,
    p27_interest_profile_evolve, parse_p27_response,
};

pub const PERSONA_EVOLVE_MIN_INTERACTIONS: u64 = 10;

const OPAQUE_DEFAULT_WEIGHT: f64 = 0.75;
const MAX_P27_FEEDBACK_ITEMS: usize = 40;
const MAX_P27_CORPUS_SUMMARIES: usize = 12;
const MAX_P27_BOOKMARKS: usize = 20;
const CORPUS_SUMMARY_MAX_CHARS: usize = 300;

/// Weight-free representation of a single interest node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterestNodeSkeleton {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
}

/// Weight-free representation of a single **兴趣方向**.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectionSkeleton {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub nodes: Vec<InterestNodeSkeleton>,
}

/// Weight-free representation of a pending candidate awaiting promotion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCandidateSkeleton {
    pub id: String,
    #[serde(default)]
    pub suggested_direction_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub source_item_id: Option<String>,
    #[serde(default)]
    pub created_at: String,
}

/// Complete weight-free **兴趣方向** skeleton persisted in `interests.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterestsSkeleton {
    #[serde(default)]
    pub custom_keywords: Vec<InterestNodeSkeleton>,
    #[serde(default)]
    pub directions: Vec<DirectionSkeleton>,
    #[serde(default)]
    pub pending_candidates: Vec<PendingCandidateSkeleton>,
}

impl InterestsSkeleton {
    pub fn has_interest_nodes(&self) -> bool {
        !self.custom_keywords.is_empty() || self.directions.iter().any(|dir| !dir.nodes.is_empty())
    }
}

impl From<&InterestNode> for InterestNodeSkeleton {
    fn from(n: &InterestNode) -> Self {
        Self {
            id: n.id.clone(),
            name: n.name.clone(),
            description: n.description.clone(),
            source: n.source.clone(),
        }
    }
}

impl From<&Direction> for DirectionSkeleton {
    fn from(d: &Direction) -> Self {
        Self {
            id: d.id.clone(),
            name: d.name.clone(),
            description: d.description.clone(),
            nodes: d.nodes.iter().map(InterestNodeSkeleton::from).collect(),
        }
    }
}

impl From<&PendingInterestCandidate> for PendingCandidateSkeleton {
    fn from(c: &PendingInterestCandidate) -> Self {
        Self {
            id: c.id.clone(),
            suggested_direction_id: c.suggested_direction_id.clone(),
            name: c.name.clone(),
            description: c.description.clone(),
            reason: c.reason.clone(),
            source_item_id: c.source_item_id.clone(),
            created_at: c.created_at.clone(),
        }
    }
}

impl From<&InterestsConfig> for InterestsSkeleton {
    fn from(cfg: &InterestsConfig) -> Self {
        Self {
            custom_keywords: cfg
                .custom_keywords
                .iter()
                .map(InterestNodeSkeleton::from)
                .collect(),
            directions: cfg.directions.iter().map(DirectionSkeleton::from).collect(),
            pending_candidates: cfg
                .pending_candidates
                .iter()
                .map(PendingCandidateSkeleton::from)
                .collect(),
        }
    }
}

fn require_non_empty<'a>(value: &'a str, label: &str) -> Result<&'a str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidInput(format!("{label} 不能为空")));
    }
    Ok(trimmed)
}

/// Line classification produced by [`InterestDomain::diff_persona_versions`] and
/// [`InterestDomain::diff_profile_rule_versions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Unchanged,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextDiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionDiff {
    pub from_version: i64,
    pub to_version: i64,
    pub lines: Vec<TextDiffLine>,
}

/// Result returned by periodic or manual `P27` evolution runs.
#[derive(Debug, Clone)]
pub struct PersonaEvolutionReport {
    pub persona: InterestPersonaVersionRow,
    pub profile_rules: Vec<ProfileScoringRuleVersionRow>,
    pub effective_n_baseline: u64,
    pub feedback_items_count: usize,
}

/// Result returned by bootstrap checks before cold-start completion or daily sync.
#[derive(Debug, Clone)]
pub struct BootstrapReport {
    pub model_bootstrapped: bool,
    pub persona_bootstrapped: bool,
    pub persona: Option<InterestPersonaVersionRow>,
    pub profile_rules: Vec<ProfileScoringRuleVersionRow>,
}

/// Deep module isolating all recommendation-side interest state from `profile.yaml`.
#[derive(Clone)]
pub struct InterestDomain {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    local_model: Arc<LocalInterestModel>,
    profile_catalog: Arc<ContentProfileCatalog>,
}

impl InterestDomain {
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        local_model: Arc<LocalInterestModel>,
        profile_catalog: Arc<ContentProfileCatalog>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            local_model,
            profile_catalog,
        }
    }

    /// Loads the current weight-free **兴趣方向** skeleton from `interests.yaml`.
    pub fn skeleton(&self) -> Result<InterestsSkeleton> {
        let cfg = load_interests(&self.paths)?;
        Ok(InterestsSkeleton::from(&cfg))
    }

    /// Replaces `directions` and `custom_keywords` while preserving `pending_candidates`
    /// and any legacy opaque `weight` fields untouched.
    pub fn replace_skeleton(&self, next: InterestsSkeleton) -> Result<InterestsSkeleton> {
        update_interests(&self.paths, |existing| {
            let dir_weights: HashMap<&str, f64> = existing
                .directions
                .iter()
                .map(|d| (d.id.as_str(), d.weight))
                .collect();
            let existing_nodes: HashMap<&str, &InterestNode> = existing
                .all_nodes()
                .into_iter()
                .map(|n| (n.id.as_str(), n))
                .collect();

            let map_node = |n: &InterestNodeSkeleton, force_user: bool| -> InterestNode {
                let prev = existing_nodes.get(n.id.as_str()).copied();
                let is_new_or_renamed = match prev {
                    None => true,
                    Some(old) => old.name.trim() != n.name.trim(),
                };
                let source = if force_user || is_new_or_renamed {
                    "user".to_owned()
                } else if n.source.trim().is_empty() {
                    prev.map(|old| old.source.clone())
                        .unwrap_or_else(|| "seed".to_owned())
                } else {
                    n.source.trim().to_owned()
                };
                let description = if n.description.trim().is_empty() {
                    prev.map(|old| old.description.clone()).unwrap_or_default()
                } else {
                    n.description.trim().to_owned()
                };
                InterestNode {
                    id: n.id.clone(),
                    name: n.name.trim().to_owned(),
                    description,
                    weight: prev.map(|old| old.weight).unwrap_or(OPAQUE_DEFAULT_WEIGHT),
                    source,
                }
            };

            let updated = InterestsConfig {
                custom_keywords: next
                    .custom_keywords
                    .iter()
                    .map(|n| map_node(n, true))
                    .collect(),
                directions: next
                    .directions
                    .iter()
                    .map(|d| Direction {
                        id: d.id.clone(),
                        name: d.name.trim().to_owned(),
                        description: d.description.trim().to_owned(),
                        weight: dir_weights
                            .get(d.id.as_str())
                            .copied()
                            .unwrap_or(OPAQUE_DEFAULT_WEIGHT),
                        nodes: d.nodes.iter().map(|n| map_node(n, false)).collect(),
                    })
                    .collect(),
                pending_candidates: existing.pending_candidates.clone(),
            };
            *existing = updated;
            (true, InterestsSkeleton::from(&*existing))
        })
    }

    pub fn add_direction(&self, name: &str, description: &str) -> Result<InterestsSkeleton> {
        let name = require_non_empty(name, "兴趣方向名称")?;
        let description = description.trim();
        update_interests(&self.paths, |cfg| {
            cfg.directions.push(Direction {
                id: format!("dir_{}", Uuid::new_v4().simple()),
                name: name.to_owned(),
                description: description.to_owned(),
                weight: OPAQUE_DEFAULT_WEIGHT,
                nodes: Vec::new(),
            });
            (true, InterestsSkeleton::from(&*cfg))
        })
    }

    pub fn update_direction(
        &self,
        direction_id: &str,
        name: &str,
        description: &str,
    ) -> Result<InterestsSkeleton> {
        let name = require_non_empty(name, "兴趣方向名称")?;
        let description = description.trim();
        update_interests(&self.paths, |cfg| {
            let Some(dir) = cfg.directions.iter_mut().find(|d| d.id == direction_id) else {
                return (
                    false,
                    Err(CoreError::NotFound(format!("direction {direction_id}"))),
                );
            };
            dir.name = name.to_owned();
            dir.description = description.to_owned();
            (true, Ok(InterestsSkeleton::from(&*cfg)))
        })?
    }

    pub fn delete_direction(&self, direction_id: &str) -> Result<InterestsSkeleton> {
        update_interests(&self.paths, |cfg| {
            let before = cfg.directions.len();
            cfg.directions.retain(|d| d.id != direction_id);
            if cfg.directions.len() == before {
                return (
                    false,
                    Err(CoreError::NotFound(format!("direction {direction_id}"))),
                );
            }
            (true, Ok(InterestsSkeleton::from(&*cfg)))
        })?
    }

    pub fn add_node(
        &self,
        direction_id: Option<&str>,
        name: &str,
        description: &str,
        source: &str,
    ) -> Result<InterestsSkeleton> {
        let name = require_non_empty(name, "兴趣节点名称")?;
        let description = description.trim();
        let node_source = if source.trim().is_empty() {
            "user"
        } else {
            source.trim()
        };
        update_interests(&self.paths, |cfg| {
            let node = InterestNode {
                id: format!("node_{}", Uuid::new_v4().simple()),
                name: name.to_owned(),
                description: description.to_owned(),
                weight: OPAQUE_DEFAULT_WEIGHT,
                source: node_source.to_owned(),
            };
            if let Some(dir_id) = direction_id {
                let Some(dir) = cfg.directions.iter_mut().find(|d| d.id == dir_id) else {
                    return (
                        false,
                        Err(CoreError::NotFound(format!("direction {dir_id}"))),
                    );
                };
                dir.nodes.push(node);
            } else {
                cfg.custom_keywords.push(node);
            }
            (true, Ok(InterestsSkeleton::from(&*cfg)))
        })?
    }

    pub fn update_node(
        &self,
        node_id: &str,
        name: &str,
        description: &str,
    ) -> Result<InterestsSkeleton> {
        let name = require_non_empty(name, "兴趣节点名称")?;
        let description = description.trim();
        update_interests(&self.paths, |cfg| {
            let Some(node) = cfg.find_node_mut(node_id) else {
                return (false, Err(CoreError::NotFound(format!("node {node_id}"))));
            };
            if node.name.trim() != name {
                node.source = "user".to_owned();
            }
            node.name = name.to_owned();
            node.description = description.to_owned();
            (true, Ok(InterestsSkeleton::from(&*cfg)))
        })?
    }

    pub fn delete_node(&self, node_id: &str) -> Result<InterestsSkeleton> {
        update_interests(&self.paths, |cfg| {
            let mut removed = false;
            let before_kw = cfg.custom_keywords.len();
            cfg.custom_keywords.retain(|n| n.id != node_id);
            if cfg.custom_keywords.len() != before_kw {
                removed = true;
            }
            for dir in &mut cfg.directions {
                let before = dir.nodes.len();
                dir.nodes.retain(|n| n.id != node_id);
                if dir.nodes.len() != before {
                    removed = true;
                }
            }
            if !removed {
                return (false, Err(CoreError::NotFound(format!("node {node_id}"))));
            }
            (true, Ok(InterestsSkeleton::from(&*cfg)))
        })?
    }

    /// Accepts or rejects a pending candidate, promoting accepted entries with `source = "discovered"`.
    pub fn accept_candidate(
        &self,
        candidate_id: &str,
        accept: bool,
        direction_id: Option<&str>,
    ) -> Result<InterestsSkeleton> {
        update_interests(&self.paths, |cfg| {
            let Some(pos) = cfg
                .pending_candidates
                .iter()
                .position(|c| c.id == candidate_id)
            else {
                return (
                    false,
                    Err(CoreError::NotFound(format!("candidate {candidate_id}"))),
                );
            };
            let cand = cfg.pending_candidates.remove(pos);
            if accept {
                let target_dir_id = direction_id.or(cand.suggested_direction_id.as_deref());
                let target_idx = target_dir_id
                    .and_then(|id| cfg.directions.iter().position(|d| d.id == id))
                    .or_else(|| (!cfg.directions.is_empty()).then_some(0));
                let new_node = InterestNode {
                    id: format!("node_{}", Uuid::new_v4().simple()),
                    name: cand.name,
                    description: cand.description,
                    weight: OPAQUE_DEFAULT_WEIGHT,
                    source: "discovered".to_owned(),
                };
                if let Some(idx) = target_idx {
                    cfg.directions[idx].nodes.push(new_node);
                } else {
                    cfg.directions.push(Direction {
                        id: "dir_general".to_owned(),
                        name: "新发现方向".to_owned(),
                        description: String::new(),
                        weight: OPAQUE_DEFAULT_WEIGHT,
                        nodes: vec![new_node],
                    });
                }
            }
            (true, Ok(InterestsSkeleton::from(&*cfg)))
        })?
    }

    /// Ranks all interest nodes and custom keywords via `LocalInterestModel` (ignoring legacy
    /// `weight` fields and `profile.yaml`), returning up to `limit` entries for `P03` planning.
    pub fn rank_nodes_for_search(&self, limit: usize) -> Result<Vec<ScoredInterestNode>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let interests = load_interests(&self.paths)?;
        let mut ranked = self.local_model.rank_interest_nodes(&self.db, &interests)?;
        ranked.truncate(limit);
        Ok(ranked)
    }

    /// Enforces `NO_INTERESTS_ERROR` before sync and auto-bootstraps empty local model /
    /// persona tables (e.g. upgraded users after `PRAGMA user_version` reset) from
    /// **兴趣方向**, active `corpus_docs`, and preserved **外部收藏**.
    pub async fn ensure_bootstrapped_for_sync(&self) -> Result<BootstrapReport> {
        self.bootstrap_inner(false, "bootstrap_v1").await
    }

    /// Initializes the Rocchio prototype (including ingested docs & external bookmarks) and
    /// creates the initial v1 **兴趣画像** and per-profile **个性化评分规则** after cold start.
    pub async fn bootstrap_after_cold_start(&self) -> Result<BootstrapReport> {
        self.bootstrap_inner(true, "cold_start").await
    }

    async fn bootstrap_inner(
        &self,
        force_model_retrain: bool,
        trigger_reason: &str,
    ) -> Result<BootstrapReport> {
        let interests = load_interests(&self.paths)?;
        if !interests.has_interest_nodes() {
            return Err(CoreError::InvalidInput(NO_INTERESTS_ERROR.to_owned()));
        }

        let need_model = force_model_retrain || self.db.load_local_model_state()?.is_none();
        let persona_missing = self.db.get_active_interest_persona()?.is_none();

        if need_model {
            let settings = load_settings(&self.paths).unwrap_or_default();
            self.local_model.full_retrain(
                &self.db,
                &interests,
                &settings.recommendation.feedback_weights,
                Utc::now(),
            )?;
        }

        let (persona_bootstrapped, persona, profile_rules) = if persona_missing {
            let (p, rules, _, _) = self
                .evolve_persona_inner(&interests, None, trigger_reason)
                .await?;
            (true, Some(p), rules)
        } else {
            (false, None, Vec::new())
        };

        Ok(BootstrapReport {
            model_bootstrapped: need_model,
            persona_bootstrapped,
            persona,
            profile_rules,
        })
    }

    /// Number of distinct effective interactions (`n`) accumulated since the active persona's baseline.
    pub fn effective_interactions_since_active(&self) -> Result<u64> {
        let current_n = self.db.count_effective_interactions_since(None)?;
        let baseline = self
            .db
            .get_active_interest_persona()?
            .map(|p| p.effective_n_baseline)
            .unwrap_or(0);
        Ok(current_n.saturating_sub(baseline))
    }

    /// Automatically runs `P27` when no active persona exists or when at least 10 new effective
    /// interactions have accumulated since the active version's baseline.
    pub async fn maybe_evolve_persona(&self) -> Result<Option<PersonaEvolutionReport>> {
        let interests = load_interests(&self.paths)?;
        if !interests.has_interest_nodes() {
            return Err(CoreError::InvalidInput(NO_INTERESTS_ERROR.to_owned()));
        }
        let active = self.db.get_active_interest_persona()?;
        let (previous, trigger_reason) = match &active {
            None => (None, "bootstrap_v1"),
            Some(row) => {
                let current_n = self.db.count_effective_interactions_since(None)?;
                if current_n.saturating_sub(row.effective_n_baseline)
                    < PERSONA_EVOLVE_MIN_INTERACTIONS
                {
                    return Ok(None);
                }
                (Some(row), "auto_threshold")
            }
        };
        let (persona, profile_rules, effective_n_baseline, feedback_items_count) = self
            .evolve_persona_inner(&interests, previous, trigger_reason)
            .await?;
        Ok(Some(PersonaEvolutionReport {
            persona,
            profile_rules,
            effective_n_baseline,
            feedback_items_count,
        }))
    }

    /// Manually triggers a `P27` evolution regardless of the 10-interaction threshold.
    pub async fn evolve_persona_now(&self, trigger_reason: &str) -> Result<PersonaEvolutionReport> {
        let interests = load_interests(&self.paths)?;
        if !interests.has_interest_nodes() {
            return Err(CoreError::InvalidInput(NO_INTERESTS_ERROR.to_owned()));
        }
        let active = self.db.get_active_interest_persona()?;
        let reason = if trigger_reason.trim().is_empty() {
            "manual"
        } else {
            trigger_reason.trim()
        };
        let (persona, profile_rules, effective_n_baseline, feedback_items_count) = self
            .evolve_persona_inner(&interests, active.as_ref(), reason)
            .await?;
        Ok(PersonaEvolutionReport {
            persona,
            profile_rules,
            effective_n_baseline,
            feedback_items_count,
        })
    }

    pub fn active_persona(&self) -> Result<Option<InterestPersonaVersionRow>> {
        self.db.get_active_interest_persona()
    }

    pub fn list_persona_versions(&self, limit: usize) -> Result<Vec<InterestPersonaVersionRow>> {
        self.db.list_interest_persona_versions(limit)
    }

    pub fn diff_persona_versions(&self, from_version: i64, to_version: i64) -> Result<VersionDiff> {
        let versions = self
            .db
            .list_interest_persona_versions(MAX_RETAINED_VERSION_SNAPSHOTS)?;
        let from = versions
            .iter()
            .find(|v| v.version == from_version)
            .ok_or_else(|| {
                CoreError::NotFound(format!("interest_persona_version {from_version}"))
            })?;
        let to = versions
            .iter()
            .find(|v| v.version == to_version)
            .ok_or_else(|| {
                CoreError::NotFound(format!("interest_persona_version {to_version}"))
            })?;
        Ok(VersionDiff {
            from_version,
            to_version,
            lines: compute_line_diff(&from.content_md, &to.content_md),
        })
    }

    /// Atomically activates an existing **兴趣画像** version. Only affects future articles.
    pub fn rollback_persona(&self, version: i64) -> Result<InterestPersonaVersionRow> {
        self.db.activate_interest_persona_version(version)
    }

    pub fn active_profile_rule(
        &self,
        profile_id: &str,
    ) -> Result<Option<ProfileScoringRuleVersionRow>> {
        self.db.get_active_profile_scoring_rule(profile_id)
    }

    pub fn list_profile_rule_versions(
        &self,
        profile_id: &str,
        limit: usize,
    ) -> Result<Vec<ProfileScoringRuleVersionRow>> {
        self.db
            .list_profile_scoring_rule_versions(profile_id, limit)
    }

    pub fn diff_profile_rule_versions(
        &self,
        profile_id: &str,
        from_version: i64,
        to_version: i64,
    ) -> Result<VersionDiff> {
        let versions = self
            .db
            .list_profile_scoring_rule_versions(profile_id, MAX_RETAINED_VERSION_SNAPSHOTS)?;
        let from = versions
            .iter()
            .find(|v| v.version == from_version)
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "profile_scoring_rule {profile_id} v{from_version}"
                ))
            })?;
        let to = versions
            .iter()
            .find(|v| v.version == to_version)
            .ok_or_else(|| {
                CoreError::NotFound(format!("profile_scoring_rule {profile_id} v{to_version}"))
            })?;
        Ok(VersionDiff {
            from_version,
            to_version,
            lines: compute_line_diff(&from.rules_md, &to.rules_md),
        })
    }

    /// Atomically activates an existing **个性化评分规则** version. Only affects future articles.
    pub fn rollback_profile_rule(
        &self,
        profile_id: &str,
        version: i64,
    ) -> Result<ProfileScoringRuleVersionRow> {
        self.db
            .activate_profile_scoring_rule_version(profile_id, version)
    }

    pub(super) async fn evolve_persona_inner(
        &self,
        interests: &InterestsConfig,
        previous: Option<&InterestPersonaVersionRow>,
        trigger_reason: &str,
    ) -> Result<(
        InterestPersonaVersionRow,
        Vec<ProfileScoringRuleVersionRow>,
        u64,
        usize,
    )> {
        let skeleton = InterestsSkeleton::from(interests);
        let interest_directions_yaml = serde_yaml::to_string(&skeleton)
            .map_err(|e| CoreError::Config(format!("failed to serialize interest skeleton: {e}")))?;

        let profiles = self.collect_enabled_p27_profiles()?;
        let valid_ids: Vec<String> = profiles.iter().map(|p| p.id.clone()).collect();
        let valid_id_refs: Vec<&str> = valid_ids.iter().map(String::as_str).collect();
        let (blocked_sources, blocked_topics) = self.load_block_sets()?;

        let feedback_items = self.collect_p27_feedback_items(&blocked_sources, &blocked_topics)?;
        let feedback_items_count = feedback_items.len();

        let corpus_summaries = if previous.is_none() {
            self.collect_p27_corpus_summaries()?
        } else {
            Vec::new()
        };
        let external_bookmarks =
            self.collect_p27_external_bookmarks(&blocked_sources, &blocked_topics)?;

        let input = P27EvolveInput {
            interest_directions_yaml,
            previous_profile_md: previous.map(|p| p.content_md.clone()),
            feedback_items,
            corpus_summaries,
            external_bookmarks,
            profiles,
        };
        let prompt = p27_interest_profile_evolve(&input);
        let raw = self.llm.chat_text(&prompt.system, &prompt.user).await?;
        let parsed = parse_p27_response(&raw, &valid_id_refs)?;

        let content_md = format_interest_profile_md(&parsed.interest_profile);
        let structured_json = serde_json::to_string(&parsed.interest_profile)?;
        let effective_n_baseline = self.db.count_effective_interactions_since(None)?;

        let persona = self.db.save_interest_persona_version(
            &content_md,
            Some(&structured_json),
            effective_n_baseline,
            trigger_reason,
        )?;
        let mut profile_rules = Vec::with_capacity(parsed.profile_rules.len());
        for rule in parsed.profile_rules {
            let saved = self.db.save_profile_scoring_rule_version(
                &rule.profile_id,
                rule.custom_rules.trim(),
                effective_n_baseline,
                trigger_reason,
            )?;
            profile_rules.push(saved);
        }

        Ok((persona, profile_rules, effective_n_baseline, feedback_items_count))
    }

    fn collect_enabled_p27_profiles(&self) -> Result<Vec<P27ProfileTarget>> {
        let snap = self.profile_catalog.snapshot();
        let mut out = Vec::new();
        for profile in snap.profiles {
            let id = &profile.definition.id;
            if !snap.config.policy_for(id).enabled {
                continue;
            }
            let current_custom_rules = self
                .db
                .get_active_profile_scoring_rule(id)?
                .map(|r| r.rules_md);
            out.push(P27ProfileTarget {
                id: id.clone(),
                name: profile.definition.display_name().to_owned(),
                analysis_md: profile.analysis_md,
                current_custom_rules,
            });
        }
        Ok(out)
    }

    fn load_block_sets(&self) -> Result<(HashSet<String>, HashSet<String>)> {
        let mut sources = HashSet::new();
        let mut topics = HashSet::new();
        for rule in self.db.list_block_rules(None)? {
            let val = rule.value.trim();
            if val.is_empty() {
                continue;
            }
            match rule.kind.as_str() {
                "source" => {
                    sources.insert(val.to_owned());
                }
                "topic" => {
                    topics.insert(val.to_ascii_lowercase());
                }
                _ => {}
            }
        }
        Ok((sources, topics))
    }

    fn collect_p27_feedback_items(
        &self,
        blocked_sources: &HashSet<String>,
        blocked_topics: &HashSet<String>,
    ) -> Result<Vec<P27FeedbackItem>> {
        let mut out = Vec::new();
        for state in self.db.list_training_feedback_states()? {
            let Some(signal) = feedback_signal_for_p27(&state) else {
                continue;
            };
            let Some(article) = self.db.get_article(&state.item_id)? else {
                continue;
            };
            let item = build_p27_article_item(&article, signal);
            if is_blocked_article(&article, &item.topics, blocked_sources, blocked_topics) {
                continue;
            }
            out.push(item);
            if out.len() >= MAX_P27_FEEDBACK_ITEMS {
                break;
            }
        }
        Ok(out)
    }

    fn collect_p27_corpus_summaries(&self) -> Result<Vec<String>> {
        let docs = self.db.list_corpus_docs(Some("active"))?;
        Ok(docs
            .into_iter()
            .take(MAX_P27_CORPUS_SUMMARIES)
            .map(|doc| {
                let snippet: String = doc
                    .extracted_text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(CORPUS_SUMMARY_MAX_CHARS)
                    .collect();
                format!("{}: {snippet}", doc.title.trim())
            })
            .collect())
    }

    fn collect_p27_external_bookmarks(
        &self,
        blocked_sources: &HashSet<String>,
        blocked_topics: &HashSet<String>,
    ) -> Result<Vec<P27FeedbackItem>> {
        let mut out = Vec::new();
        for bm in self.db.list_bookmark_tree(None)? {
            let Some(article) = self.db.get_article(&bm.id)? else {
                continue;
            };
            let item = build_p27_article_item(&article, "external_bookmark");
            if is_blocked_article(&article, &item.topics, blocked_sources, blocked_topics) {
                continue;
            }
            out.push(item);
            if out.len() >= MAX_P27_BOOKMARKS {
                break;
            }
        }
        Ok(out)
    }
}

fn feedback_signal_for_p27(state: &FeedbackItemStateRow) -> Option<&str> {
    if let Some(vote) = state.vote_state.as_deref() {
        return Some(vote);
    }
    if state.bookmarked_in_app {
        return Some("bookmark");
    }
    if state.effective_read {
        return Some("effective_read");
    }
    None
}

fn build_p27_article_item(article: &ArticleRow, signal: &str) -> P27FeedbackItem {
    let mut topics = Vec::new();
    let mut keywords = Vec::new();
    let mut claims = Vec::new();
    let mut innovation = String::new();

    if let Some(raw) = article.features_json.as_deref()
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw)
    {
        topics = read_string_array(&val, "topics");
        keywords = read_string_array(&val, "keywords");
        claims = read_string_array(&val, "claims");
        if let Some(s) = val.get("innovation").and_then(serde_json::Value::as_str) {
            innovation = s.trim().to_owned();
        }
    }
    if topics.is_empty()
        && let Some(raw) = article.tags_json.as_deref()
        && let Ok(arr) = serde_json::from_str::<Vec<String>>(raw)
    {
        topics = arr
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
    }

    let title = article
        .translated_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(article.title.trim())
        .to_owned();

    P27FeedbackItem {
        item_id: article.id.clone(),
        title,
        profile_id: article.profile_id.clone().unwrap_or_default(),
        signal: signal.to_owned(),
        topics,
        keywords,
        claims,
        innovation,
    }
}

fn read_string_array(val: &serde_json::Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn is_blocked_article(
    article: &ArticleRow,
    topics: &[String],
    blocked_sources: &HashSet<String>,
    blocked_topics: &HashSet<String>,
) -> bool {
    if let Some(src) = article.source_id.as_deref().map(str::trim)
        && !src.is_empty()
        && blocked_sources.contains(src)
    {
        return true;
    }
    topics
        .iter()
        .any(|t| blocked_topics.contains(&t.to_ascii_lowercase()))
}

fn format_interest_profile_md(profile: &P27InterestProfile) -> String {
    format!(
        "## 长期兴趣\n{}\n\n\
         ## 短期兴趣\n{}\n\n\
         ## 正面偏好\n{}\n\n\
         ## 负面偏好\n{}\n\n\
         ## 质量、深度与创新要求\n{}\n\n\
         ## 潜在兴趣方向\n{}",
        profile.long_term_interests.trim(),
        profile.short_term_interests.trim(),
        profile.positive_preferences.trim(),
        profile.negative_preferences.trim(),
        profile.quality_depth_innovation.trim(),
        profile.emerging_interests.trim(),
    )
}

fn compute_line_diff(before: &str, after: &str) -> Vec<TextDiffLine> {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let mut out = Vec::with_capacity(m.max(n));
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if a[i] == b[j] {
            out.push(TextDiffLine {
                kind: DiffLineKind::Unchanged,
                text: a[i].to_owned(),
            });
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(TextDiffLine {
                kind: DiffLineKind::Removed,
                text: a[i].to_owned(),
            });
            i += 1;
        } else {
            out.push(TextDiffLine {
                kind: DiffLineKind::Added,
                text: b[j].to_owned(),
            });
            j += 1;
        }
    }
    while i < m {
        out.push(TextDiffLine {
            kind: DiffLineKind::Removed,
            text: a[i].to_owned(),
        });
        i += 1;
    }
    while j < n {
        out.push(TextDiffLine {
            kind: DiffLineKind::Added,
            text: b[j].to_owned(),
        });
        j += 1;
    }
    out
}
