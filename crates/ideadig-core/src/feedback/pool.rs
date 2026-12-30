//! Unified **反馈** and **入选池** live-reordering deep module (`FeedPoolAndFeedback`, C3).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::RecommendationConfig;
use crate::content_profile::{ContentProfileCatalog, builtin_default_policy};
use crate::db::{
    ArticleRow, BlockRuleRow, DailyMetricsRow, Database, EffectivenessSummary, FeedFilter,
    FeedbackItemStateRow, FeedbackSignal, PoolOrderScoreUpdate,
};
use crate::error::{CoreError, Result};
use crate::feedback::{HIGH_GAIN_READ_WIKI_THRESHOLD, PendingWikiFeedback};
use crate::local_ranker::{ArticleFeatureInput, EmbedCacheItem, LocalInterestModel};
use crate::ranking::{
    DEFAULT_DECAY_HALF_LIFE_DAYS, OrderedPoolItem, PoolOrderItem, REPEAT_EVENT_CLUSTER_PENALTY,
    TopicPenaltyEvent, compute_topic_penalty, cosine_similarity, order_pool,
};
use crate::wiki::{
    WikiCommitReport, WikiEvolveJob, WikiSourcePayload, WikiTriggerKind, WikiUpdater,
};

/// Minimum exposure dwell time (seconds) required to record a daily impression.
pub const MIN_EXPOSURE_VISIBLE_SECS: f64 = 1.0;

/// Minimum focused-visible dwell time (seconds) floor for **有效阅读**.
pub const MIN_EFFECTIVE_READ_SECS: f64 = 15.0;

/// Minimum fraction of estimated reading time required for **有效阅读**.
pub const EFFECTIVE_READ_DURATION_RATIO: f64 = 0.30;

/// Minimum scroll progress `[0.0, 1.0]` required for **有效阅读**.
pub const EFFECTIVE_READ_SCROLL_THRESHOLD: f64 = 0.60;

/// Fine-grained user feedback event accepted by [`FeedPoolAndFeedback`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PoolFeedbackEvent {
    Exposure {
        #[serde(default)]
        date: Option<String>,
        visible_secs: f64,
    },
    Click,
    WidgetClick,
    ReadingProgress {
        dwell_secs: f64,
        scroll_progress: f64,
        #[serde(default)]
        estimated_read_secs: Option<f64>,
        window_focused: bool,
        page_visible: bool,
    },
    Like {
        #[serde(default)]
        note: Option<String>,
    },
    Dislike {
        #[serde(default)]
        note: Option<String>,
    },
    NotInterested {
        #[serde(default)]
        note: Option<String>,
    },
    Disagree {
        #[serde(default)]
        note: Option<String>,
    },
    ClearVote,
    Bookmark,
    Unbookmark,
}

impl PoolFeedbackEvent {
    fn note(&self) -> Option<&str> {
        match self {
            Self::Like { note }
            | Self::Dislike { note }
            | Self::NotInterested { note }
            | Self::Disagree { note } => note.as_deref(),
            _ => None,
        }
    }
}

/// Target kind for hard-filter **屏蔽** rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockRuleKind {
    Source,
    Topic,
}

impl BlockRuleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Topic => "topic",
        }
    }
}

/// Authoritative reading view owned by [`FeedPoolAndFeedback`] (no legacy `direction` filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedView {
    #[default]
    Recommended,
    AllRss,
    ActiveSearch,
    HighGain,
    Bookmarks,
    AllNonBookmark,
}

/// Unified query parameters for [`FeedPoolAndFeedback::query_view`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedViewQuery {
    #[serde(default)]
    pub view: FeedView,
    #[serde(default)]
    pub feed_date: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub feedback: Option<String>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default)]
    pub search_query: Option<String>,
    #[serde(default = "default_view_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

fn default_view_limit() -> usize {
    100
}

impl Default for FeedViewQuery {
    fn default() -> Self {
        Self {
            view: FeedView::Recommended,
            feed_date: None,
            platform: None,
            feedback: None,
            unread_only: false,
            search_query: None,
            limit: default_view_limit(),
            offset: 0,
        }
    }
}

/// Secondary coverage article attached to a cluster primary article.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterRelatedProjection {
    pub id: String,
    pub title: String,
    pub translated_title: Option<String>,
    pub platform: String,
    pub source_title: Option<String>,
    pub canonical_url: String,
    pub published_at: Option<String>,
}

/// Complete read model emitted by [`FeedPoolAndFeedback::query_view`] and
/// [`FeedPoolAndFeedback::get_projection`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedArticleProjection {
    pub article: ArticleRow,
    pub bookmarked_in_app: bool,
    pub source_title: Option<String>,
    pub topics: Vec<String>,
    pub keywords: Vec<String>,
    pub claims: Vec<String>,
    pub innovation: Option<String>,
    pub tags: Vec<String>,
    pub cluster_related: Vec<ClusterRelatedProjection>,
    pub cluster_sources: Vec<String>,
    pub can_translate: bool,
}

/// Immediate outcome returned by [`FeedPoolAndFeedback::record_feedback`].
#[derive(Debug, Clone)]
pub struct PoolFeedbackOutcome {
    pub event_id: Option<String>,
    pub item_id: String,
    pub recorded: bool,
    pub effective_read: bool,
    pub bookmarked_in_app: bool,
    pub dwell_secs: f64,
    pub scroll_progress: f64,
    pub feed_date: Option<String>,
    pub model_updated: bool,
    pub reordered: bool,
    pub read_state: String,
    pub vote_state: Option<String>,
    pub wiki_trigger: Option<WikiTriggerKind>,
    pub pending_wiki: Option<PendingWikiFeedback>,
}

/// Completed outcome returned by [`FeedPoolAndFeedback::apply_feedback_event`].
#[derive(Debug, Clone)]
pub struct PoolFeedbackApplied {
    pub outcome: PoolFeedbackOutcome,
    pub wiki_report: Option<WikiCommitReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TopicPenaltyRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    item_id: Option<String>,
    ts: String,
}

type TopicPenaltyMap = BTreeMap<String, Vec<TopicPenaltyRecord>>;

/// Unified C3 deep module owning feedback ingestion, terminal-state merging,
/// incremental `LocalInterestModel` updates, and live unread pool reordering.
#[derive(Clone)]
pub struct FeedPoolAndFeedback {
    db: Arc<Database>,
    model: Arc<LocalInterestModel>,
    catalog: Option<Arc<ContentProfileCatalog>>,
    recommendation: RecommendationConfig,
    wiki_updater: Option<WikiUpdater>,
}

impl FeedPoolAndFeedback {
    pub fn new(
        db: Arc<Database>,
        model: Arc<LocalInterestModel>,
        wiki_updater: Option<WikiUpdater>,
    ) -> Self {
        Self {
            db,
            model,
            catalog: None,
            recommendation: RecommendationConfig::default(),
            wiki_updater,
        }
    }

    pub fn with_catalog(mut self, catalog: Arc<ContentProfileCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    pub fn with_recommendation(mut self, recommendation: RecommendationConfig) -> Self {
        self.recommendation = recommendation;
        self
    }

    pub fn add_block_rule(
        db: &Database,
        kind: BlockRuleKind,
        value: &str,
        label: Option<&str>,
    ) -> Result<BlockRuleRow> {
        db.add_block_rule(kind.as_str(), value, label)
    }

    pub fn remove_block_rule(db: &Database, id: &str) -> Result<bool> {
        db.remove_block_rule(id)
    }

    pub fn remove_block_rule_by_target(
        db: &Database,
        kind: BlockRuleKind,
        value: &str,
    ) -> Result<bool> {
        db.remove_block_rule_by_target(kind.as_str(), value)
    }

    pub fn list_block_rules(
        db: &Database,
        kind: Option<BlockRuleKind>,
    ) -> Result<Vec<BlockRuleRow>> {
        db.list_block_rules(kind.map(BlockRuleKind::as_str))
    }

    /// Records a single user feedback event, merges terminal state in SQLite, updates
    /// `LocalInterestModel` and topic penalties for non-exposure changes, live-reorders
    /// unread **入选池** members via `order_pool`, and prepares an optional Wiki job.
    pub fn record_feedback(
        &self,
        item_id: &str,
        event: PoolFeedbackEvent,
        now: DateTime<Utc>,
        pool_date: Option<&str>,
    ) -> Result<PoolFeedbackOutcome> {
        let (article, prev_bookmarked_in_app) = self
            .db
            .get_article_with_bookmark_state(item_id)?
            .ok_or_else(|| CoreError::NotFound(format!("feed_item {item_id}")))?;
        let at_rfc3339 = now.to_rfc3339();
        let topics = extract_normalized_topics(&article);
        if is_article_blocked(&self.db, &article, &topics)? {
            return Ok(unchanged_outcome(&article, prev_bookmarked_in_app));
        }
        let topics_json = (!topics.is_empty())
            .then(|| serde_json::to_string(&topics).ok())
            .flatten();

        let signal = match &event {
            PoolFeedbackEvent::Exposure { date, visible_secs } => {
                if !visible_secs.is_finite() || *visible_secs < MIN_EXPOSURE_VISIBLE_SECS {
                    return Ok(unchanged_outcome(&article, prev_bookmarked_in_app));
                }
                let day = date
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| local_date_from_utc(now));
                FeedbackSignal::Exposure { date: day }
            }
            PoolFeedbackEvent::Click => FeedbackSignal::Click,
            PoolFeedbackEvent::WidgetClick => FeedbackSignal::WidgetClick,
            PoolFeedbackEvent::ReadingProgress {
                dwell_secs,
                scroll_progress,
                estimated_read_secs,
                window_focused,
                page_visible,
            } => {
                if !*window_focused || !*page_visible {
                    return Ok(unchanged_outcome(&article, prev_bookmarked_in_app));
                }
                let est = estimated_read_secs
                    .unwrap_or_else(|| estimate_reading_secs(&article.raw_text))
                    .max(0.0);
                let threshold = (est * EFFECTIVE_READ_DURATION_RATIO).max(MIN_EFFECTIVE_READ_SECS);
                let d = dwell_secs.max(0.0);
                let s = scroll_progress.clamp(0.0, 1.0);
                let effective_read = d >= threshold || s >= EFFECTIVE_READ_SCROLL_THRESHOLD;
                FeedbackSignal::ReadingProgress {
                    dwell_secs: d,
                    scroll_progress: s,
                    effective_read,
                }
            }
            PoolFeedbackEvent::Like { .. } => FeedbackSignal::Vote {
                vote: "like".to_owned(),
            },
            PoolFeedbackEvent::Dislike { .. } => FeedbackSignal::Vote {
                vote: "dislike".to_owned(),
            },
            PoolFeedbackEvent::NotInterested { .. } => FeedbackSignal::Vote {
                vote: "not_interested".to_owned(),
            },
            PoolFeedbackEvent::Disagree { .. } => FeedbackSignal::Vote {
                vote: "disagree".to_owned(),
            },
            PoolFeedbackEvent::ClearVote => FeedbackSignal::ClearVote,
            PoolFeedbackEvent::Bookmark => FeedbackSignal::Bookmark,
            PoolFeedbackEvent::Unbookmark => FeedbackSignal::Unbookmark,
        };

        let is_exposure = matches!(signal, FeedbackSignal::Exposure { .. });
        let transition = self.db.apply_feedback_event(
            item_id,
            signal,
            event.note(),
            topics_json.as_deref(),
            &at_rfc3339,
        )?;

        if is_exposure {
            if transition.inserted_exposure_today {
                let metric_date = article
                    .feed_date
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&at_rfc3339[..10]);
                self.db.recompute_daily_metrics(metric_date, None, None)?;
            }
            let (refreshed, bookmarked_in_app) = self
                .db
                .get_article_with_bookmark_state(item_id)?
                .unwrap_or((article, prev_bookmarked_in_app));
            return Ok(PoolFeedbackOutcome {
                event_id: transition
                    .inserted_exposure_today
                    .then_some(transition.event_id),
                item_id: item_id.to_owned(),
                recorded: transition.inserted_exposure_today,
                effective_read: transition.current.effective_read,
                bookmarked_in_app,
                dwell_secs: refreshed.dwell_secs,
                scroll_progress: refreshed.scroll_progress,
                feed_date: refreshed.feed_date,
                model_updated: false,
                reordered: false,
                read_state: refreshed.read_state,
                vote_state: refreshed.vote_state,
                wiki_trigger: None,
                pending_wiki: None,
            });
        }

        let prev_vote = transition
            .previous
            .as_ref()
            .and_then(|p| p.vote_state.as_deref());
        let curr_vote = transition.current.vote_state.as_deref();
        let prev_effective_read = transition
            .previous
            .as_ref()
            .is_some_and(|p| p.effective_read);
        let curr_effective_read = transition.current.effective_read;
        let state_changed =
            terminal_signal_changed(transition.previous.as_ref(), &transition.current);
        let penalty_needs_update = prev_vote != curr_vote
            && (prev_vote == Some("not_interested") || curr_vote == Some("not_interested"));

        let mut model_updated = false;
        let mut reordered = false;
        if state_changed || penalty_needs_update {
            let old_penalties = load_topic_penalty_map(&self.db)?;
            let mut new_penalties = old_penalties.clone();
            let penalties_changed = if penalty_needs_update {
                let changed = remove_item_topic_penalties(&mut new_penalties, item_id);
                if curr_vote == Some("not_interested") {
                    for topic in &topics {
                        new_penalties
                            .entry(topic.clone())
                            .or_default()
                            .push(TopicPenaltyRecord {
                                item_id: Some(item_id.to_owned()),
                                ts: at_rfc3339.clone(),
                            });
                    }
                    !topics.is_empty() || changed
                } else {
                    changed
                }
            } else {
                false
            };

            let feature_input = ArticleFeatureInput::from_article_row(&article);
            self.model.apply_feedback_transition(
                &self.db,
                &transition,
                &feature_input,
                &self.recommendation.feedback_weights,
                now,
            )?;
            // `LocalInterestModel` caches `topic_penalties_json` in memory; restore the authoritative map from C3.
            persist_topic_penalty_map(&self.db, &new_penalties)?;
            model_updated = state_changed || penalties_changed;

            if model_updated {
                let target_pool_date = resolve_target_pool_date(pool_date, &article, now);
                let ordered = self.reorder_unread_pool_with_penalties(
                    &target_pool_date,
                    now,
                    &old_penalties,
                    &new_penalties,
                )?;
                reordered = !ordered.is_empty();
            }
        }

        let wiki_trigger = match &event {
            PoolFeedbackEvent::Like { .. } if prev_vote != Some("like") && curr_vote == Some("like") => {
                Some(WikiTriggerKind::FeedbackAgree)
            }
            PoolFeedbackEvent::Disagree { .. }
                if prev_vote != Some("disagree") && curr_vote == Some("disagree") =>
            {
                Some(WikiTriggerKind::FeedbackDisagree)
            }
            PoolFeedbackEvent::ReadingProgress { .. }
                if !prev_effective_read
                    && curr_effective_read
                    && article.score_info_gain.unwrap_or(0.0) >= HIGH_GAIN_READ_WIKI_THRESHOLD =>
            {
                Some(WikiTriggerKind::DailyHighGainRead)
            }
            _ => None,
        };
        let pending_wiki = match (wiki_trigger, self.wiki_updater.as_ref()) {
            (Some(trigger), Some(_)) => Some(build_pending_wiki(
                &transition.event_id,
                &article,
                trigger,
                event.note(),
            )),
            _ => None,
        };

        if let Some(metric_date) = article.feed_date.as_deref().filter(|s| !s.trim().is_empty()) {
            self.db.recompute_daily_metrics(metric_date, None, None)?;
        }

        let (refreshed, bookmarked_in_app) = self
            .db
            .get_article_with_bookmark_state(item_id)?
            .unwrap_or((article, transition.current.bookmarked_in_app));
        Ok(PoolFeedbackOutcome {
            event_id: Some(transition.event_id),
            item_id: item_id.to_owned(),
            recorded: true,
            effective_read: transition.current.effective_read,
            bookmarked_in_app,
            dwell_secs: refreshed.dwell_secs,
            scroll_progress: refreshed.scroll_progress,
            feed_date: refreshed.feed_date,
            model_updated,
            reordered,
            read_state: refreshed.read_state,
            vote_state: refreshed.vote_state,
            wiki_trigger,
            pending_wiki,
        })
    }

    /// Records feedback and, when unread **入选池** order changed, returns the authoritative
    /// reordered pool snapshot using the 3-step `pool_date -> article.feed_date -> today` fallback.
    pub fn record_feedback_with_pool(
        &self,
        item_id: &str,
        event: PoolFeedbackEvent,
        now: DateTime<Utc>,
        pool_date: Option<&str>,
    ) -> Result<(PoolFeedbackOutcome, Option<Vec<FeedArticleProjection>>)> {
        let outcome = self.record_feedback(item_id, event, now, pool_date)?;
        let pool_order = if outcome.reordered {
            let target_pool_date = pool_date
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    outcome
                        .feed_date
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .map(str::to_owned)
                .unwrap_or_else(|| local_date_from_utc(now));
            Some(Self::query_view(
                &self.db,
                &FeedViewQuery {
                    view: FeedView::Recommended,
                    feed_date: Some(target_pool_date),
                    limit: 200,
                    ..Default::default()
                },
            )?)
        } else {
            None
        };
        Ok((outcome, pool_order))
    }

    /// Injects an external bookmark (`is_bookmark = 1`) as a strong positive sample strictly once
    /// without incrementing `effective_n`, emitting `WikiTriggerKind::ExternalBookmark` once.
    pub fn record_external_bookmark(
        &self,
        item_id: &str,
        now: DateTime<Utc>,
    ) -> Result<PoolFeedbackOutcome> {
        let (article, prev_bookmarked_in_app) = self
            .db
            .get_article_with_bookmark_state(item_id)?
            .ok_or_else(|| CoreError::NotFound(format!("feed_item {item_id}")))?;
        if self.db.has_feedback_event(item_id, "external_bookmark")? {
            return Ok(unchanged_outcome(&article, prev_bookmarked_in_app));
        }

        let penalties = load_topic_penalty_map(&self.db)?;
        let feature_input = ArticleFeatureInput::from_article_row(&article);
        let at_rfc3339 = now.to_rfc3339();
        let topics = extract_normalized_topics(&article);
        let topics_json = (!topics.is_empty())
            .then(|| serde_json::to_string(&topics).ok())
            .flatten();

        let transition = self.db.apply_feedback_event(
            item_id,
            FeedbackSignal::ExternalBookmark,
            None,
            topics_json.as_deref(),
            &at_rfc3339,
        )?;
        self.model.apply_external_bookmark(
            &self.db,
            &feature_input,
            &self.recommendation.feedback_weights,
            article.fetched_at.as_str(),
            now,
        )?;
        persist_topic_penalty_map(&self.db, &penalties)?;

        let wiki_trigger = Some(WikiTriggerKind::ExternalBookmark);
        let pending_wiki = self
            .wiki_updater
            .as_ref()
            .map(|_| build_pending_wiki(&transition.event_id, &article, WikiTriggerKind::ExternalBookmark, None));
        let (refreshed, bookmarked_in_app) = self
            .db
            .get_article_with_bookmark_state(item_id)?
            .unwrap_or((article, prev_bookmarked_in_app));
        Ok(PoolFeedbackOutcome {
            event_id: Some(transition.event_id),
            item_id: item_id.to_owned(),
            recorded: true,
            effective_read: refreshed.effective_read,
            bookmarked_in_app,
            dwell_secs: refreshed.dwell_secs,
            scroll_progress: refreshed.scroll_progress,
            feed_date: refreshed.feed_date,
            model_updated: true,
            reordered: false,
            read_state: refreshed.read_state,
            vote_state: refreshed.vote_state,
            wiki_trigger,
            pending_wiki,
        })
    }

    /// Reorders unread **入选池** members for `feed_date` via `ranking::order_pool` (`λ = 0.75` MMR),
    /// freezing LLM scores and preserving pool membership strictly unchanged.
    pub fn reorder_unread_pool(
        &self,
        feed_date: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<OrderedPoolItem>> {
        let penalties = load_topic_penalty_map(&self.db)?;
        self.reorder_unread_pool_with_penalties(feed_date, now, &penalties, &penalties)
    }

    fn reorder_unread_pool_with_penalties(
        &self,
        feed_date: &str,
        now: DateTime<Utc>,
        prior_penalties: &TopicPenaltyMap,
        current_penalties: &TopicPenaltyMap,
    ) -> Result<Vec<OrderedPoolItem>> {
        let unread_rows: Vec<ArticleRow> = self
            .db
            .list_pool_articles(feed_date)?
            .into_iter()
            .filter(|row| row.read_state == "unread")
            .collect();
        if unread_rows.is_empty() {
            return Ok(Vec::new());
        }

        let cache_items: Vec<_> = unread_rows
            .iter()
            .map(|row| EmbedCacheItem::article(&row.id, &row.title, &row.raw_text))
            .collect();
        let embeddings = self.model.embed_title_body_cached(&self.db, &cache_items)?;
        let prior_events = topic_penalty_events(prior_penalties, now);
        let current_events = topic_penalty_events(current_penalties, now);

        let mut order_items = Vec::with_capacity(unread_rows.len());
        for (row, emb) in unread_rows.iter().zip(embeddings.into_iter()) {
            let local_score = self.model.score_embedding(
                &emb,
                row.source_id.as_deref(),
                &row.platform,
                row.author.as_deref(),
            );
            let topics = extract_normalized_topics(row);
            let prior_topic_penalty = compute_topic_penalty(&topics, &prior_events);
            let repeat_event_cluster = row
                .cluster_id
                .as_deref()
                .is_some_and(|cid| !cid.trim().is_empty())
                && row
                    .score_penalty
                    .is_some_and(|p| p - prior_topic_penalty >= REPEAT_EVENT_CLUSTER_PENALTY - 0.05);
            let quality_10 = row
                .quality_10
                .unwrap_or_else(|| row.score_quality.unwrap_or(0.0) * 10.0);
            let age_hours = row
                .published_at
                .as_deref()
                .or(Some(row.fetched_at.as_str()))
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds().max(0) as f64 / 3600.0)
                .unwrap_or(0.0);
            let half_life_days = self.profile_half_life_days(row.profile_id.as_deref());
            order_items.push(PoolOrderItem {
                id: row.id.clone(),
                title: row.title.clone(),
                snippet: row
                    .summary_one_liner
                    .clone()
                    .unwrap_or_else(|| row.raw_text.chars().take(240).collect()),
                cluster_id: row.cluster_id.clone(),
                topics,
                embedding: Some(emb),
                quality_10,
                score_llm_semantic: row.score_llm_semantic.unwrap_or(0.0),
                score_info_gain: row.score_info_gain.unwrap_or(0.0),
                repeat_event_cluster,
                local_interest: local_score.local_interest,
                explore: local_score.explore,
                age_hours,
                half_life_days,
            });
        }

        let ordered = order_pool(
            &order_items,
            &current_events,
            self.recommendation.rank_weights,
        );
        let updates: Vec<PoolOrderScoreUpdate> = ordered
            .iter()
            .map(|item| {
                let b = item.breakdown;
                (
                    item.id.clone(),
                    b.local_interest,
                    b.explore,
                    b.time_decay,
                    b.total_penalty,
                    b.final_score,
                )
            })
            .collect();
        self.db.update_pool_order_scores(&updates)?;
        Ok(ordered)
    }

    /// Executes an authoritative view query in O(1) batched SQLite queries
    /// (plus 1 constant `block_rules` query on non-bookmark views).
    pub fn query_view(db: &Database, query: &FeedViewQuery) -> Result<Vec<FeedArticleProjection>> {
        let limit = (if query.limit == 0 {
            default_view_limit()
        } else {
            query.limit
        })
        .min(5000);
        let offset = query.offset;
        let feed_date = query
            .feed_date
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let platform = query
            .platform
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let search_needle = query
            .search_query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let feedback_filter = query
            .feedback
            .as_deref()
            .and_then(normalize_feedback_filter);
        let apply_blocks = query.view != FeedView::Bookmarks;
        let (blocked_sources, blocked_topics) = if apply_blocks {
            load_block_sets(db)?
        } else {
            (HashSet::new(), HashSet::new())
        };

        let candidates: Vec<(ArticleRow, bool)> = if query.view == FeedView::Recommended
            && let Some(date) = feed_date
        {
            db.list_pool_articles_with_bookmark_state(date)?
        } else {
            let candidate_cap = offset.saturating_add(limit).saturating_mul(2).max(1000);
            let db_filter = FeedFilter {
                read_state: match feedback_filter {
                    Some("bookmark") | Some("effective_read") => None,
                    Some(other) => Some(other.to_owned()),
                    None if query.unread_only => Some("unread".to_owned()),
                    None => None,
                },
                exclude_useless: false,
                is_bookmark: match query.view {
                    FeedView::Bookmarks => Some(true),
                    _ => Some(false),
                },
                is_recommended: match query.view {
                    FeedView::Recommended => Some(true),
                    _ => None,
                },
                feed_date: feed_date.map(str::to_owned),
                unread_first: query.view == FeedView::Recommended,
                platform: match query.view {
                    FeedView::AllRss => Some("rss".to_owned()),
                    _ => platform.clone(),
                },
                exclude_platform: match query.view {
                    FeedView::ActiveSearch => Some("rss".to_owned()),
                    _ => None,
                },
                min_info_gain: match query.view {
                    FeedView::HighGain => Some(HIGH_GAIN_READ_WIKI_THRESHOLD),
                    _ => None,
                },
                search_query: query.search_query.clone(),
                limit: Some(candidate_cap),
                offset: Some(0),
                ..Default::default()
            };
            db.query_articles_with_bookmark_state(&db_filter)?
        };

        let mut filtered: Vec<(ArticleRow, bool)> = Vec::new();
        for (row, bookmarked_in_app) in candidates {
            let norm_topics = extract_normalized_topics(&row);
            if apply_blocks
                && matches_block_sets(
                    row.source_id.as_deref(),
                    &norm_topics,
                    &blocked_sources,
                    &blocked_topics,
                )
            {
                continue;
            }
            if query.unread_only && row.read_state != "unread" {
                continue;
            }
            if let Some(ref plat) = platform
                && !row.platform.eq_ignore_ascii_case(plat)
            {
                continue;
            }
            if let Some(ref needle) = search_needle
                && !article_matches_search(&row, needle)
            {
                continue;
            }
            if !matches_feedback_filter(&row, bookmarked_in_app, feedback_filter) {
                continue;
            }
            filtered.push((row, bookmarked_in_app));
        }

        let page: Vec<(ArticleRow, bool)> = filtered.into_iter().skip(offset).take(limit).collect();
        hydrate_projections(db, page)
    }

    pub fn query(&self, query: &FeedViewQuery) -> Result<Vec<FeedArticleProjection>> {
        Self::query_view(&self.db, query)
    }

    /// Loads a single full [`FeedArticleProjection`] for detail display.
    pub fn get_projection(db: &Database, item_id: &str) -> Result<Option<FeedArticleProjection>> {
        let Some(pair) = db.get_article_with_bookmark_state(item_id)? else {
            return Ok(None);
        };
        let mut list = hydrate_projections(db, vec![pair])?;
        Ok(list.pop())
    }

    pub fn get_article_projection(&self, item_id: &str) -> Result<Option<FeedArticleProjection>> {
        Self::get_projection(&self.db, item_id)
    }

    /// Recomputes daily engagement counters plus **入选池** diversity (`topic_dedup_ratio` and
    /// `avg_pairwise_cosine_distance`) and persists them into `recommender_daily_metrics`.
    pub fn refresh_daily_metrics(&self, metric_date: &str) -> Result<DailyMetricsRow> {
        let pool_rows = self.db.list_pool_articles(metric_date)?;
        let (topic_dedup_ratio, avg_pairwise_cosine_distance) =
            self.compute_pool_diversity(&pool_rows)?;
        self.db.recompute_daily_metrics(
            metric_date,
            Some(topic_dedup_ratio),
            Some(avg_pairwise_cosine_distance),
        )
    }

    pub fn summarize_effectiveness(
        db: &Database,
        days: u32,
        end_date: &str,
    ) -> Result<EffectivenessSummary> {
        db.summarize_daily_metrics(days, end_date)
    }

    pub fn effectiveness(&self, days: u32, end_date: &str) -> Result<EffectivenessSummary> {
        Self::summarize_effectiveness(&self.db, days, end_date)
    }

    fn compute_pool_diversity(&self, pool_rows: &[ArticleRow]) -> Result<(f64, f64)> {
        if pool_rows.is_empty() {
            return Ok((0.0, 0.0));
        }

        let mut unique_topics = HashSet::new();
        let mut total_topic_occurrences = 0usize;
        for row in pool_rows {
            let topics = extract_normalized_topics(row);
            total_topic_occurrences += topics.len();
            for t in topics {
                unique_topics.insert(t);
            }
        }
        let topic_dedup_ratio = if total_topic_occurrences > 0 {
            unique_topics.len() as f64 / total_topic_occurrences as f64
        } else {
            0.0
        };

        let avg_pairwise_cosine_distance = if pool_rows.len() < 2 {
            0.0
        } else {
            let cache_items: Vec<_> = pool_rows
                .iter()
                .map(|row| EmbedCacheItem::article(&row.id, &row.title, &row.raw_text))
                .collect();
            let embeddings = self.model.embed_title_body_cached(&self.db, &cache_items)?;
            let non_zero: Vec<&Vec<f32>> = embeddings
                .iter()
                .filter(|v| v.iter().any(|&x| x != 0.0))
                .collect();
            let mut sum = 0.0_f64;
            let mut pairs = 0usize;
            for i in 0..non_zero.len() {
                for j in (i + 1)..non_zero.len() {
                    let sim = cosine_similarity(non_zero[i], non_zero[j]);
                    sum += (1.0 - sim).clamp(0.0, 2.0);
                    pairs += 1;
                }
            }
            if pairs > 0 { sum / pairs as f64 } else { 0.0 }
        };

        Ok((topic_dedup_ratio, avg_pairwise_cosine_distance))
    }

    pub async fn run_pending_wiki(&self, pending: PendingWikiFeedback) -> Result<WikiCommitReport> {
        let updater = self
            .wiki_updater
            .as_ref()
            .ok_or_else(|| CoreError::Wiki("WikiUpdater unavailable".to_owned()))?;
        let report = updater.enqueue(pending.job).await?;
        let _ = self.db.mark_feedback_wiki_synced(&pending.event_id);
        Ok(report)
    }

    pub async fn apply_feedback_event(
        &self,
        item_id: &str,
        event: PoolFeedbackEvent,
        now: DateTime<Utc>,
        pool_date: Option<&str>,
    ) -> Result<PoolFeedbackApplied> {
        let mut outcome = self.record_feedback(item_id, event, now, pool_date)?;
        let wiki_report = if let Some(pending) = outcome.pending_wiki.take() {
            Some(self.run_pending_wiki(pending).await?)
        } else {
            None
        };
        Ok(PoolFeedbackApplied {
            outcome,
            wiki_report,
        })
    }

    fn profile_half_life_days(&self, profile_id: Option<&str>) -> f64 {
        if let Some(catalog) = &self.catalog {
            return catalog.half_life_days(profile_id);
        }
        profile_id
            .and_then(builtin_default_policy)
            .map(|p| p.decay_half_life_days)
            .unwrap_or(DEFAULT_DECAY_HALF_LIFE_DAYS)
    }
}

fn unchanged_outcome(article: &ArticleRow, bookmarked_in_app: bool) -> PoolFeedbackOutcome {
    PoolFeedbackOutcome {
        event_id: None,
        item_id: article.id.clone(),
        recorded: false,
        effective_read: article.effective_read,
        bookmarked_in_app,
        dwell_secs: article.dwell_secs,
        scroll_progress: article.scroll_progress,
        feed_date: article.feed_date.clone(),
        model_updated: false,
        reordered: false,
        read_state: article.read_state.clone(),
        vote_state: article.vote_state.clone(),
        wiki_trigger: None,
        pending_wiki: None,
    }
}

fn resolve_target_pool_date(
    pool_date: Option<&str>,
    article: &ArticleRow,
    now: DateTime<Utc>,
) -> String {
    pool_date
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            article
                .feed_date
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_owned)
        .unwrap_or_else(|| local_date_from_utc(now))
}

#[derive(Default)]
struct ParsedFeatures {
    topics: Vec<String>,
    keywords: Vec<String>,
    claims: Vec<String>,
    innovation: Option<String>,
}

fn parse_features_json(raw: Option<&str>) -> ParsedFeatures {
    let Some(text) = raw.filter(|s| !s.trim().is_empty()) else {
        return ParsedFeatures::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return ParsedFeatures::default();
    };
    let extract_vec = |key: &str| -> Vec<String> {
        val.get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let innovation = val
        .get("innovation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    ParsedFeatures {
        topics: extract_vec("topics"),
        keywords: extract_vec("keywords"),
        claims: extract_vec("claims"),
        innovation,
    }
}

fn parse_tags_json(raw: Option<&str>) -> Vec<String> {
    raw.filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .map(|arr| {
            arr.into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn hydrate_projections(
    db: &Database,
    items: Vec<(ArticleRow, bool)>,
) -> Result<Vec<FeedArticleProjection>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let primary_ids: Vec<String> = items
        .iter()
        .map(|(row, _)| {
            row.cluster_primary_id
                .as_deref()
                .unwrap_or(row.id.as_str())
                .to_owned()
        })
        .collect();
    let related_by_primary = db.list_cluster_related_articles_batch(&primary_ids)?;

    let mut rss_source_ids: Vec<String> = Vec::new();
    for (row, _) in &items {
        if row.platform.eq_ignore_ascii_case("rss")
            && let Some(ref sid) = row.source_id
        {
            rss_source_ids.push(sid.clone());
        }
    }
    for row in related_by_primary.values().flatten() {
        if row.platform.eq_ignore_ascii_case("rss")
            && let Some(ref sid) = row.source_id
        {
            rss_source_ids.push(sid.clone());
        }
    }
    let rss_source_titles = db.list_rss_source_titles_batch(&rss_source_ids)?;

    let mut out = Vec::with_capacity(items.len());
    for (article, bookmarked_in_app) in items {
        let tags = parse_tags_json(article.tags_json.as_deref());
        let features = parse_features_json(article.features_json.as_deref());
        let topics = if !features.topics.is_empty() {
            features.topics
        } else {
            tags.clone()
        };
        let can_translate = crate::translation::can_offer_item_translation(
            &article.platform,
            &article.canonical_url,
            &article.title,
            &article.raw_text,
            article.full_text_fetched,
        );
        let source_title = if article.platform.eq_ignore_ascii_case("rss") {
            article
                .source_id
                .as_deref()
                .and_then(|id| rss_source_titles.get(id).cloned())
        } else {
            None
        };
        let primary_id = article
            .cluster_primary_id
            .as_deref()
            .unwrap_or(article.id.as_str());
        let cluster_related: Vec<ClusterRelatedProjection> = related_by_primary
            .get(primary_id)
            .map(|rows| {
                rows.iter()
                    .filter(|r| r.id != article.id)
                    .map(|r| {
                        let rel_source_title = if r.platform.eq_ignore_ascii_case("rss") {
                            r.source_id
                                .as_deref()
                                .and_then(|id| rss_source_titles.get(id).cloned())
                        } else {
                            None
                        };
                        ClusterRelatedProjection {
                            id: r.id.clone(),
                            title: r.title.clone(),
                            translated_title: r.translated_title.clone(),
                            platform: r.platform.clone(),
                            source_title: rel_source_title,
                            canonical_url: r.canonical_url.clone(),
                            published_at: r.published_at.clone(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut cluster_sources = Vec::new();
        let mut seen_sources = HashSet::new();
        let primary_label = source_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(article.platform.as_str());
        if !primary_label.is_empty() && seen_sources.insert(primary_label.to_ascii_lowercase()) {
            cluster_sources.push(primary_label.to_owned());
        }
        for rel in &cluster_related {
            let label = rel
                .source_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(rel.platform.as_str());
            if !label.is_empty() && seen_sources.insert(label.to_ascii_lowercase()) {
                cluster_sources.push(label.to_owned());
            }
        }

        out.push(FeedArticleProjection {
            article,
            bookmarked_in_app,
            source_title,
            topics,
            keywords: features.keywords,
            claims: features.claims,
            innovation: features.innovation,
            tags,
            cluster_related,
            cluster_sources,
            can_translate,
        });
    }
    Ok(out)
}

fn terminal_signal_changed(
    prev: Option<&FeedbackItemStateRow>,
    curr: &FeedbackItemStateRow,
) -> bool {
    let Some(p) = prev else {
        return curr.vote_state.is_some()
            || curr.bookmarked_in_app
            || curr.effective_read
            || curr.clicked_at.is_some()
            || curr.widget_clicked;
    };
    p.vote_state != curr.vote_state
        || p.bookmarked_in_app != curr.bookmarked_in_app
        || p.effective_read != curr.effective_read
        || p.clicked_at.is_some() != curr.clicked_at.is_some()
        || p.widget_clicked != curr.widget_clicked
}

fn extract_normalized_topics(row: &ArticleRow) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    if let Some(raw) = row.features_json.as_deref()
        && let Ok(val) = serde_json::from_str::<Value>(raw)
        && let Some(arr) = val.get("topics").and_then(Value::as_array)
    {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_normalized_topic(&mut seen, &mut out, s);
            }
        }
    }
    if out.is_empty()
        && let Some(raw) = row.tags_json.as_deref()
        && let Ok(arr) = serde_json::from_str::<Vec<String>>(raw)
    {
        for s in arr {
            push_normalized_topic(&mut seen, &mut out, &s);
        }
    }
    out
}

fn push_normalized_topic(seen: &mut HashSet<String>, out: &mut Vec<String>, raw: &str) {
    let norm = raw.trim().to_ascii_lowercase();
    if !norm.is_empty() && seen.insert(norm.clone()) {
        out.push(norm);
    }
}

fn estimate_reading_secs(text: &str) -> f64 {
    let mut cjk = 0usize;
    let mut ascii_words = 0usize;
    let mut in_word = false;
    for ch in text.chars() {
        let is_cjk = matches!(ch as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF);
        if is_cjk {
            cjk += 1;
            in_word = false;
        } else if ch.is_alphanumeric() {
            if !in_word {
                ascii_words += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    (cjk as f64 / 6.67 + ascii_words as f64 / 3.33).max(MIN_EFFECTIVE_READ_SECS)
}

fn local_date_from_utc(now: DateTime<Utc>) -> String {
    now.with_timezone(&Local).format("%Y-%m-%d").to_string()
}

fn load_topic_penalty_map(db: &Database) -> Result<TopicPenaltyMap> {
    let Some(state) = db.load_local_model_state()? else {
        return Ok(BTreeMap::new());
    };
    let raw = state.topic_penalties_json.trim();
    if raw.is_empty() || raw == "{}" {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(raw).map_err(|err| {
        CoreError::Internal(format!("failed to parse topic_penalties_json: {err}"))
    })
}

fn persist_topic_penalty_map(db: &Database, map: &TopicPenaltyMap) -> Result<()> {
    let Some(mut state) = db.load_local_model_state()? else {
        return Ok(());
    };
    state.topic_penalties_json = serde_json::to_string(map)
        .map_err(|err| CoreError::Internal(format!("failed to encode topic_penalties_json: {err}")))?;
    db.save_local_model_state(&state)
}

fn remove_item_topic_penalties(map: &mut TopicPenaltyMap, item_id: &str) -> bool {
    let mut changed = false;
    map.retain(|_, entries| {
        let before = entries.len();
        entries.retain(|entry| entry.item_id.as_deref() != Some(item_id));
        if entries.len() != before {
            changed = true;
        }
        !entries.is_empty()
    });
    changed
}

fn topic_penalty_events(map: &TopicPenaltyMap, now: DateTime<Utc>) -> Vec<TopicPenaltyEvent> {
    let mut events = Vec::new();
    for (topic, entries) in map {
        for entry in entries {
            let age_days = DateTime::parse_from_rfc3339(&entry.ts)
                .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds().max(0) as f64 / 86_400.0)
                .unwrap_or(0.0);
            events.push(TopicPenaltyEvent {
                topic: topic.clone(),
                age_days,
            });
        }
    }
    events
}

fn build_pending_wiki(
    event_id: &str,
    article: &ArticleRow,
    trigger_kind: WikiTriggerKind,
    user_note: Option<&str>,
) -> PendingWikiFeedback {
    let source_kind = if article.is_bookmark || trigger_kind == WikiTriggerKind::ExternalBookmark {
        "bookmark"
    } else if article.platform == "rss" {
        "rss"
    } else {
        "social"
    };
    let content = article
        .summary_md
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|summary| format!("{summary}\n\n{}", article.raw_text))
        .unwrap_or_else(|| article.raw_text.clone());
    PendingWikiFeedback {
        event_id: event_id.to_owned(),
        job: WikiEvolveJob {
            trigger_kind,
            source: WikiSourcePayload {
                source_id: format!("item_{}", article.id),
                kind: source_kind.to_owned(),
                title: article.title.clone(),
                locator: article.canonical_url.clone(),
                author: article.author.clone(),
                content,
                user_note: user_note.map(str::to_owned),
            },
            hint_query: Some(article.title.clone()),
        },
    }
}

fn normalize_feedback_filter(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "all" => None,
        "like" | "liked" => Some("like"),
        "dislike" | "disliked" => Some("dislike"),
        "not_interested" => Some("not_interested"),
        "disagree" | "disagreed" => Some("disagree"),
        "bookmark" | "bookmarked" => Some("bookmark"),
        "effective_read" => Some("effective_read"),
        "read" => Some("read"),
        "unread" => Some("unread"),
        _ => None,
    }
}

fn matches_feedback_filter(
    row: &ArticleRow,
    bookmarked_in_app: bool,
    filter: Option<&str>,
) -> bool {
    match filter {
        None => true,
        Some("bookmark") => bookmarked_in_app || row.vote_state.as_deref() == Some("bookmark"),
        Some("effective_read") => row.effective_read,
        Some("read") => row.read_state == "read",
        Some("unread") => row.read_state == "unread",
        Some(vote) => row.vote_state.as_deref() == Some(vote),
    }
}

fn article_matches_search(row: &ArticleRow, needle_lower: &str) -> bool {
    let fields = [
        Some(row.title.as_str()),
        row.translated_title.as_deref(),
        row.summary_md.as_deref(),
        Some(row.raw_text.as_str()),
        row.translated_text.as_deref(),
    ];
    fields
        .into_iter()
        .flatten()
        .any(|f| f.to_ascii_lowercase().contains(needle_lower))
}

fn load_block_sets(db: &Database) -> Result<(HashSet<String>, HashSet<String>)> {
    let mut sources = HashSet::new();
    let mut topics = HashSet::new();
    for rule in db.list_block_rules(None)? {
        match rule.kind.as_str() {
            "source" => {
                sources.insert(rule.value);
            }
            "topic" => {
                topics.insert(rule.value);
            }
            _ => {}
        }
    }
    Ok((sources, topics))
}

fn matches_block_sets(
    source_id: Option<&str>,
    topics: &[String],
    blocked_sources: &HashSet<String>,
    blocked_topics: &HashSet<String>,
) -> bool {
    if let Some(src) = source_id.map(str::trim).filter(|s| !s.is_empty())
        && blocked_sources.contains(src)
    {
        return true;
    }
    topics.iter().any(|t| blocked_topics.contains(t))
}

fn is_article_blocked(db: &Database, article: &ArticleRow, topics: &[String]) -> Result<bool> {
    let (blocked_sources, blocked_topics) = load_block_sets(db)?;
    Ok(matches_block_sets(
        article.source_id.as_deref(),
        topics,
        &blocked_sources,
        &blocked_topics,
    ))
}
