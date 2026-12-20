//! Five-signal user feedback service implementing spec §5.4.2 weight updates and Wiki dispatch.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{load_interests, save_interests};
use crate::db::{Database, NewFeedbackEvent};
use crate::error::{CoreError, Result};
use crate::paths::AppPaths;
use crate::wiki::{
    WikiCommitReport, WikiEvolveJob, WikiSourcePayload, WikiTriggerKind, WikiUpdater,
};

/// Minimum normalized `jev_info_gain` required for a passive `read` event to enter Wiki digests.
pub const HIGH_GAIN_READ_WIKI_THRESHOLD: f64 = 0.75;

/// The 5 feedback signals specified in spec §5.4.2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeedbackAction {
    Agree {
        #[serde(default)]
        note: Option<String>,
    },
    Disagree {
        #[serde(default)]
        note: Option<String>,
    },
    Useless,
    Read {
        #[serde(default)]
        dwell_secs: Option<u64>,
    },
    ExternalBookmark,
}

impl FeedbackAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Agree { .. } => "agree",
            Self::Disagree { .. } => "disagree",
            Self::Useless => "useless",
            Self::Read { .. } => "read",
            Self::ExternalBookmark => "external_bookmark",
        }
    }

    pub fn note(&self) -> Option<&str> {
        match self {
            Self::Agree { note } | Self::Disagree { note } => note.as_deref(),
            Self::Useless | Self::Read { .. } | Self::ExternalBookmark => None,
        }
    }
}

/// Result of applying a single feedback signal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackResult {
    pub event_id: String,
    pub item_id: String,
    pub action: String,
    pub updated_node_weight: Option<f64>,
    pub wiki_report: Option<WikiCommitReport>,
}

/// Applies user feedback signals to SQLite, `interests.yaml`, and `WikiUpdater`.
#[derive(Clone)]
pub struct FeedbackService {
    paths: AppPaths,
    db: Arc<Database>,
    wiki_updater: Option<WikiUpdater>,
}

impl FeedbackService {
    pub fn new(paths: AppPaths, db: Arc<Database>, wiki_updater: Option<WikiUpdater>) -> Self {
        Self {
            paths,
            db,
            wiki_updater,
        }
    }

    /// Applies one of the 5 spec §5.4.2 feedback signals:
    /// - `agree`: `read_state = "agreed"`, interest `+0.08`, entity `+1.0`, Wiki (`FeedbackAgree`)
    /// - `disagree`: `read_state = "disagreed"`, interest `+0.03`, no source penalty, Wiki (`FeedbackDisagree`)
    /// - `useless`: `read_state = "useless"`, interest `-0.04`, entity `-1.5`, **NEVER** writes Wiki
    /// - `read`: marks `"read"` (if unread), Wiki (`DailyHighGainRead`) only if `jev_info_gain >= 0.75`
    /// - `external_bookmark`: preserves `read_state`, interest `+0.06`, entity `+0.5`, Wiki (`ExternalBookmark`, **NEVER** edits `[MY_STANCE]`)
    pub async fn apply_feedback(
        &self,
        item_id: &str,
        action: FeedbackAction,
    ) -> Result<FeedbackResult> {
        let item = self
            .db
            .get_feed_item(item_id)?
            .ok_or_else(|| CoreError::NotFound(format!("feed_item {item_id}")))?;

        let matched_node = item
            .jev_matched_node
            .as_deref()
            .filter(|n| !n.is_empty() && *n != "none");

        let author_key = item
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|a| format!("author:{}:{}", item.platform, a));

        let source_key = item
            .source_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("source:{s}"));

        let (node_delta, entity_pos, entity_neg, entity_delta, new_read_state, wiki_trigger) =
            match &action {
                FeedbackAction::Agree { .. } => (
                    Some(0.08),
                    1_i64,
                    0_i64,
                    1.0_f64,
                    Some("agreed"),
                    Some(WikiTriggerKind::FeedbackAgree),
                ),
                FeedbackAction::Disagree { .. } => (
                    Some(0.03),
                    0_i64,
                    0_i64,
                    0.0_f64,
                    Some("disagreed"),
                    Some(WikiTriggerKind::FeedbackDisagree),
                ),
                FeedbackAction::Useless => (
                    Some(-0.04),
                    0_i64,
                    1_i64,
                    -1.5_f64,
                    Some("useless"),
                    None,
                ),
                FeedbackAction::Read { .. } => {
                    let trigger = if item.jev_info_gain.unwrap_or(0.0) >= HIGH_GAIN_READ_WIKI_THRESHOLD
                    {
                        Some(WikiTriggerKind::DailyHighGainRead)
                    } else {
                        None
                    };
                    let state = if item.read_state == "unread" {
                        Some("read")
                    } else {
                        None
                    };
                    (None, 0_i64, 0_i64, 0.0_f64, state, trigger)
                }
                FeedbackAction::ExternalBookmark => (
                    Some(0.06),
                    1_i64,
                    0_i64,
                    0.5_f64,
                    None,
                    Some(WikiTriggerKind::ExternalBookmark),
                ),
            };

        if let Some(state) = new_read_state {
            self.db.update_feed_item_read_state(item_id, state)?;
        }

        let mut updated_node_weight = None;
        if let (Some(node_id), Some(delta)) = (matched_node, node_delta) {
            let mut interests = load_interests(&self.paths)?;
            if let Some(w) = interests.adjust_node_weight(node_id, delta) {
                save_interests(&self.paths, &interests)?;
                updated_node_weight = Some(w);
            }
        }

        if entity_pos != 0 || entity_neg != 0 || entity_delta != 0.0 {
            if let Some(key) = &source_key {
                self.db
                    .adjust_entity_weight(key, entity_pos, entity_neg, entity_delta)?;
            }
            if let Some(key) = &author_key {
                self.db
                    .adjust_entity_weight(key, entity_pos, entity_neg, entity_delta)?;
            }
            if let Some(node_id) = matched_node {
                let node_key = format!("node:{node_id}");
                self.db
                    .adjust_entity_weight(&node_key, entity_pos, entity_neg, entity_delta)?;
            }
        }

        let event_id = self.db.record_feedback(&NewFeedbackEvent {
            id: None,
            item_id: item.id.clone(),
            action: action.as_str().to_owned(),
            matched_node: matched_node.map(str::to_owned),
            author_key: author_key.clone(),
            created_at: None,
            wiki_synced: false,
        })?;

        let mut wiki_report = None;
        if let (Some(trigger_kind), Some(updater)) = (wiki_trigger, &self.wiki_updater) {
            let source_kind = if item.is_bookmark || matches!(action, FeedbackAction::ExternalBookmark) {
                "bookmark"
            } else if item.platform == "rss" {
                "rss"
            } else {
                "social"
            };
            let content = item
                .summary_md
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|summary| format!("{summary}\n\n{}", item.raw_text))
                .unwrap_or_else(|| item.raw_text.clone());

            let job = WikiEvolveJob {
                trigger_kind,
                source: WikiSourcePayload {
                    source_id: format!("item_{}", item.id),
                    kind: source_kind.to_owned(),
                    title: item.title.clone(),
                    locator: item.canonical_url.clone(),
                    author: item.author.clone(),
                    content,
                    user_note: action.note().map(str::to_owned),
                },
                hint_query: Some(item.title.clone()),
            };

            let report = updater.enqueue(job).await?;
            self.db.mark_feedback_wiki_synced(&event_id)?;
            wiki_report = Some(report);
        }

        Ok(FeedbackResult {
            event_id,
            item_id: item.id,
            action: action.as_str().to_owned(),
            updated_node_weight,
            wiki_report,
        })
    }
}
