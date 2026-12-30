//! Atomic persistence for merged feedback terminal states, raw event streams, and block rules.

use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Database;
use crate::error::{CoreError, Result};

const VALID_VOTES: [&str; 5] = ["like", "dislike", "not_interested", "disagree", "bookmark"];

/// Feedback signal applied atomically to both `feedback_events` and `feedback_item_state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeedbackSignal {
    Exposure { date: String },
    Click,
    WidgetClick,
    ReadingProgress {
        dwell_secs: f64,
        scroll_progress: f64,
        effective_read: bool,
    },
    Vote { vote: String },
    ClearVote,
    Bookmark,
    Unbookmark,
    ExternalBookmark,
}

impl FeedbackSignal {
    fn action_name(&self) -> &str {
        match self {
            Self::Exposure { .. } => "exposure",
            Self::Click => "click",
            Self::WidgetClick => "widget_click",
            Self::ReadingProgress { .. } => "reading_progress",
            Self::Vote { vote } => vote.as_str(),
            Self::ClearVote => "clear_vote",
            Self::Bookmark => "bookmark",
            Self::Unbookmark => "unbookmark",
            Self::ExternalBookmark => "external_bookmark",
        }
    }
}

/// Merged terminal feedback state per article (`feedback_item_state`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedbackItemStateRow {
    pub item_id: String,
    pub vote_state: Option<String>,
    pub bookmarked_in_app: bool,
    pub exposed_at: Option<String>,
    pub last_exposed_date: Option<String>,
    pub clicked_at: Option<String>,
    pub widget_clicked: bool,
    pub dwell_secs: f64,
    pub scroll_progress: f64,
    pub effective_read: bool,
    pub has_linucb_update: bool,
    pub is_effective_interaction: bool,
    pub effective_at: Option<String>,
    pub updated_at: String,
}

/// Result of applying a single atomic feedback transition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedbackTransitionResult {
    pub event_id: String,
    pub previous: Option<FeedbackItemStateRow>,
    pub current: FeedbackItemStateRow,
    pub inserted_exposure_today: bool,
    pub first_linucb_eligible: bool,
}

/// Hard-filter block rule for a source ID or normalized topic (`block_rules`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockRuleRow {
    pub id: String,
    pub kind: String,
    pub value: String,
    pub label: Option<String>,
    pub created_at: String,
}

fn map_feedback_state_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FeedbackItemStateRow> {
    Ok(FeedbackItemStateRow {
        item_id: row.get(0)?,
        vote_state: row.get(1)?,
        bookmarked_in_app: row.get::<_, i64>(2)? != 0,
        exposed_at: row.get(3)?,
        last_exposed_date: row.get(4)?,
        clicked_at: row.get(5)?,
        widget_clicked: row.get::<_, i64>(6)? != 0,
        dwell_secs: row.get(7)?,
        scroll_progress: row.get(8)?,
        effective_read: row.get::<_, i64>(9)? != 0,
        has_linucb_update: row.get::<_, i64>(10)? != 0,
        is_effective_interaction: row.get::<_, i64>(11)? != 0,
        effective_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

fn map_block_rule_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BlockRuleRow> {
    Ok(BlockRuleRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        value: row.get(2)?,
        label: row.get(3)?,
        created_at: row.get(4)?,
    })
}

fn normalize_block_value(kind: &str, value: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Internal("block rule value cannot be empty".to_owned()));
    }
    match kind {
        "source" => Ok(trimmed.to_owned()),
        "topic" => Ok(trimmed.to_ascii_lowercase()),
        other => Err(CoreError::Internal(format!("invalid block rule kind: {other}"))),
    }
}

fn has_training_signal(state: &FeedbackItemStateRow) -> bool {
    state.vote_state.is_some()
        || state.bookmarked_in_app
        || state.effective_read
        || state.clicked_at.is_some()
        || state.widget_clicked
}

const FEEDBACK_STATE_COLS: &str = "item_id, vote_state, bookmarked_in_app, exposed_at,
    last_exposed_date, clicked_at, widget_clicked, dwell_secs, scroll_progress,
    effective_read, has_linucb_update, is_effective_interaction, effective_at, updated_at";

impl Database {
    /// Atomically appends a raw feedback event (deduplicating same-day exposures), merges terminal
    /// state in `feedback_item_state`, and mirrors terminal fields onto `feed_items`.
    pub fn apply_feedback_event(
        &self,
        item_id: &str,
        signal: FeedbackSignal,
        note: Option<&str>,
        topics_json: Option<&str>,
        at_rfc3339: &str,
    ) -> Result<FeedbackTransitionResult> {
        if let FeedbackSignal::Vote { ref vote } = signal
            && !VALID_VOTES.contains(&vote.as_str())
        {
            return Err(CoreError::Internal(format!("invalid vote state: {vote}")));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let item_meta: (i64, String, Option<String>, Option<String>) = tx
            .query_row(
                "SELECT is_bookmark, read_state, matched_node, author FROM feed_items WHERE id = ?1",
                params![item_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("feed_item {item_id}")))?;
        let (is_external_bookmark, current_read_state, matched_node, author) = (
            item_meta.0 != 0,
            item_meta.1,
            item_meta.2,
            item_meta.3,
        );

        let previous: Option<FeedbackItemStateRow> = tx
            .query_row(
                &format!("SELECT {FEEDBACK_STATE_COLS} FROM feedback_item_state WHERE item_id = ?1"),
                params![item_id],
                map_feedback_state_row,
            )
            .optional()?;

        let mut next = previous.clone().unwrap_or_else(|| FeedbackItemStateRow {
            item_id: item_id.to_owned(),
            vote_state: None,
            bookmarked_in_app: false,
            exposed_at: None,
            last_exposed_date: None,
            clicked_at: None,
            widget_clicked: false,
            dwell_secs: 0.0,
            scroll_progress: 0.0,
            effective_read: false,
            has_linucb_update: false,
            is_effective_interaction: false,
            effective_at: None,
            updated_at: at_rfc3339.to_owned(),
        });

        let mut inserted_exposure_today = false;
        let mut next_read_state = current_read_state.clone();
        let mut event_dwell: Option<f64> = None;
        let mut event_scroll: Option<f64> = None;
        let mut touches_effective_time = false;

        match &signal {
            FeedbackSignal::Exposure { date } => {
                if next.last_exposed_date.as_deref() != Some(date.as_str()) {
                    inserted_exposure_today = true;
                    next.last_exposed_date = Some(date.clone());
                    if next.exposed_at.is_none() {
                        next.exposed_at = Some(at_rfc3339.to_owned());
                    }
                }
            }
            FeedbackSignal::Click => {
                if next.clicked_at.is_none() {
                    next.clicked_at = Some(at_rfc3339.to_owned());
                }
                if next.vote_state.is_none() && next_read_state == "unread" {
                    next_read_state = "read".to_owned();
                }
            }
            FeedbackSignal::WidgetClick => {
                // Keep GUI `read_state` untouched when clicked inside the Desktop Widget.
                next.widget_clicked = true;
            }
            FeedbackSignal::ReadingProgress {
                dwell_secs,
                scroll_progress,
                effective_read,
            } => {
                let d = dwell_secs.max(0.0);
                let s = scroll_progress.clamp(0.0, 1.0);
                event_dwell = Some(d);
                event_scroll = Some(s);
                next.dwell_secs = next.dwell_secs.max(d);
                next.scroll_progress = next.scroll_progress.max(s);
                if *effective_read {
                    if !next.effective_read {
                        touches_effective_time = true;
                    }
                    next.effective_read = true;
                    if next.vote_state.is_none() && next_read_state == "unread" {
                        next_read_state = "read".to_owned();
                    }
                }
            }
            FeedbackSignal::Vote { vote } => {
                next.vote_state = Some(vote.clone());
                if vote == "bookmark" {
                    next.bookmarked_in_app = true;
                }
                touches_effective_time = true;
                next_read_state = vote.clone();
            }
            FeedbackSignal::ClearVote => {
                next.vote_state = None;
                next_read_state = if next.effective_read || next.clicked_at.is_some() {
                    "read".to_owned()
                } else {
                    "unread".to_owned()
                };
            }
            FeedbackSignal::Bookmark => {
                next.bookmarked_in_app = true;
                touches_effective_time = true;
            }
            FeedbackSignal::Unbookmark => {
                next.bookmarked_in_app = false;
                if next.vote_state.as_deref() == Some("bookmark") {
                    next.vote_state = None;
                    next_read_state = if next.effective_read || next.clicked_at.is_some() {
                        "read".to_owned()
                    } else {
                        "unread".to_owned()
                    };
                }
            }
            FeedbackSignal::ExternalBookmark => {}
        }

        let effective_now =
            !is_external_bookmark && (next.vote_state.is_some() || next.bookmarked_in_app || next.effective_read);
        next.is_effective_interaction = effective_now;
        if effective_now && (touches_effective_time || next.effective_at.is_none()) {
            next.effective_at = Some(at_rfc3339.to_owned());
        } else if !effective_now {
            next.effective_at = None;
        }
        next.updated_at = at_rfc3339.to_owned();

        let skip_event_insert =
            matches!(signal, FeedbackSignal::Exposure { .. }) && !inserted_exposure_today;
        let event_id = format!("fb_{}", Uuid::new_v4().simple());
        if !skip_event_insert {
            tx.execute(
                "INSERT INTO feedback_events (
                    id, item_id, action, note, dwell_secs, scroll_progress,
                    matched_node, author_key, topics_json, created_at, wiki_synced
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)",
                params![
                    event_id,
                    item_id,
                    signal.action_name(),
                    note,
                    event_dwell,
                    event_scroll,
                    matched_node,
                    author,
                    topics_json,
                    at_rfc3339,
                ],
            )?;
        }

        tx.execute(
            "INSERT INTO feedback_item_state (
                item_id, vote_state, bookmarked_in_app, exposed_at, last_exposed_date,
                clicked_at, widget_clicked, dwell_secs, scroll_progress, effective_read,
                has_linucb_update, is_effective_interaction, effective_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(item_id) DO UPDATE SET
                vote_state = excluded.vote_state,
                bookmarked_in_app = excluded.bookmarked_in_app,
                exposed_at = excluded.exposed_at,
                last_exposed_date = excluded.last_exposed_date,
                clicked_at = excluded.clicked_at,
                widget_clicked = excluded.widget_clicked,
                dwell_secs = excluded.dwell_secs,
                scroll_progress = excluded.scroll_progress,
                effective_read = excluded.effective_read,
                has_linucb_update = excluded.has_linucb_update,
                is_effective_interaction = excluded.is_effective_interaction,
                effective_at = excluded.effective_at,
                updated_at = excluded.updated_at",
            params![
                next.item_id,
                next.vote_state,
                i64::from(next.bookmarked_in_app),
                next.exposed_at,
                next.last_exposed_date,
                next.clicked_at,
                i64::from(next.widget_clicked),
                next.dwell_secs,
                next.scroll_progress,
                i64::from(next.effective_read),
                i64::from(next.has_linucb_update),
                i64::from(next.is_effective_interaction),
                next.effective_at,
                next.updated_at,
            ],
        )?;

        tx.execute(
            "UPDATE feed_items
             SET read_state = ?2,
                 vote_state = ?3,
                 dwell_secs = ?4,
                 scroll_progress = ?5,
                 exposed_at = ?6,
                 clicked_at = ?7,
                 effective_read = ?8,
                 widget_clicked = ?9
             WHERE id = ?1",
            params![
                item_id,
                next_read_state,
                next.vote_state,
                next.dwell_secs,
                next.scroll_progress,
                next.exposed_at,
                next.clicked_at,
                i64::from(next.effective_read),
                i64::from(next.widget_clicked),
            ],
        )?;

        let first_linucb_eligible = !next.has_linucb_update && has_training_signal(&next);
        tx.commit()?;

        Ok(FeedbackTransitionResult {
            event_id,
            previous,
            current: next,
            inserted_exposure_today,
            first_linucb_eligible,
        })
    }

    /// Marks `has_linucb_update = 1` once per article. Returns `true` on the `0 -> 1` transition.
    pub fn mark_feedback_linucb_updated(&self, item_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE feedback_item_state
             SET has_linucb_update = 1
             WHERE item_id = ?1 AND has_linucb_update = 0",
            params![item_id],
        )?;
        Ok(affected > 0)
    }

    pub fn get_feedback_item_state(&self, item_id: &str) -> Result<Option<FeedbackItemStateRow>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {FEEDBACK_STATE_COLS} FROM feedback_item_state WHERE item_id = ?1");
        conn.query_row(&sql, params![item_id], map_feedback_state_row)
            .optional()
            .map_err(Into::into)
    }

    /// Lists non-bookmark feedback terminal states carrying any positive or negative training signal.
    pub fn list_training_feedback_states(&self) -> Result<Vec<FeedbackItemStateRow>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT s.item_id, s.vote_state, s.bookmarked_in_app, s.exposed_at, s.last_exposed_date,
                    s.clicked_at, s.widget_clicked, s.dwell_secs, s.scroll_progress, s.effective_read,
                    s.has_linucb_update, s.is_effective_interaction, s.effective_at, s.updated_at
             FROM feedback_item_state s
             JOIN feed_items f ON f.id = s.item_id
             WHERE f.is_bookmark = 0
               AND (s.vote_state IS NOT NULL
                    OR s.bookmarked_in_app = 1
                    OR s.effective_read = 1
                    OR s.clicked_at IS NOT NULL
                    OR s.widget_clicked = 1)
             ORDER BY s.updated_at DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_feedback_state_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Lists articles exposed before `cutoff_rfc3339` that received neither click nor vote nor read.
    pub fn list_unclicked_exposed_before(
        &self,
        cutoff_rfc3339: &str,
    ) -> Result<Vec<FeedbackItemStateRow>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT s.item_id, s.vote_state, s.bookmarked_in_app, s.exposed_at, s.last_exposed_date,
                    s.clicked_at, s.widget_clicked, s.dwell_secs, s.scroll_progress, s.effective_read,
                    s.has_linucb_update, s.is_effective_interaction, s.effective_at, s.updated_at
             FROM feedback_item_state s
             JOIN feed_items f ON f.id = s.item_id
             WHERE f.is_bookmark = 0
               AND s.exposed_at IS NOT NULL
               AND s.exposed_at <= ?1
               AND s.clicked_at IS NULL
               AND s.widget_clicked = 0
               AND s.effective_read = 0
               AND s.bookmarked_in_app = 0
               AND s.vote_state IS NULL"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![cutoff_rfc3339], map_feedback_state_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Counts distinct non-bookmark articles with an effective interaction (`n`),
    /// optionally strictly after `since_rfc3339`.
    pub fn count_effective_interactions_since(&self, since_rfc3339: Option<&str>) -> Result<u64> {
        let conn = self.lock_conn()?;
        let count: i64 = if let Some(since) = since_rfc3339 {
            conn.query_row(
                "SELECT COUNT(*)
                 FROM feedback_item_state
                 WHERE is_effective_interaction = 1
                   AND effective_at IS NOT NULL
                   AND effective_at > ?1",
                params![since],
                |r| r.get(0),
            )?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM feedback_item_state WHERE is_effective_interaction = 1",
                [],
                |r| r.get(0),
            )?
        };
        Ok(count.max(0) as u64)
    }

    /// Atomically adds (or returns existing) source/topic block rule.
    pub fn add_block_rule(
        &self,
        kind: &str,
        value: &str,
        label: Option<&str>,
    ) -> Result<BlockRuleRow> {
        let norm_value = normalize_block_value(kind, value)?;
        let id = format!("blk_{}", Uuid::new_v4().simple());
        let now = chrono::Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO block_rules (id, kind, value, label, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(kind, value) DO UPDATE SET
                label = COALESCE(excluded.label, block_rules.label)",
            params![id, kind, norm_value, label, now],
        )?;
        conn.query_row(
            "SELECT id, kind, value, label, created_at
             FROM block_rules WHERE kind = ?1 AND value = ?2",
            params![kind, norm_value],
            map_block_rule_row,
        )
        .map_err(Into::into)
    }

    pub fn remove_block_rule(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute("DELETE FROM block_rules WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    pub fn remove_block_rule_by_target(&self, kind: &str, value: &str) -> Result<bool> {
        let norm_value = normalize_block_value(kind, value)?;
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM block_rules WHERE kind = ?1 AND value = ?2",
            params![kind, norm_value],
        )?;
        Ok(affected > 0)
    }

    pub fn list_block_rules(&self, kind: Option<&str>) -> Result<Vec<BlockRuleRow>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(k) = kind {
            let mut stmt = conn.prepare(
                "SELECT id, kind, value, label, created_at
                 FROM block_rules WHERE kind = ?1 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map(params![k], map_block_rule_row)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, kind, value, label, created_at
                 FROM block_rules ORDER BY kind ASC, created_at DESC",
            )?;
            let rows = stmt.query_map([], map_block_rule_row)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// feedback_events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewFeedbackEvent {
    pub id: Option<String>,
    pub item_id: String,
    pub action: String,
    pub matched_node: Option<String>,
    pub author_key: Option<String>,
    pub created_at: Option<String>,
    pub wiki_synced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackEventRow {
    pub id: String,
    pub item_id: String,
    pub action: String,
    pub matched_node: Option<String>,
    pub author_key: Option<String>,
    pub created_at: String,
    pub wiki_synced: bool,
}


impl Database {
    pub fn record_feedback(&self, event: &NewFeedbackEvent) -> Result<String> {
        let conn = self.lock_conn()?;
        let id = event
            .id
            .clone()
            .unwrap_or_else(|| format!("fb_{}", Uuid::new_v4().simple()));
        let created_at = event
            .created_at
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        conn.execute(
            "INSERT INTO feedback_events (id, item_id, action, matched_node, author_key, created_at, wiki_synced)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                event.item_id,
                event.action,
                event.matched_node,
                event.author_key,
                created_at,
                i64::from(event.wiki_synced),
            ],
        )?;
        Ok(id)
    }

    pub fn mark_feedback_wiki_synced(&self, event_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feedback_events SET wiki_synced = 1 WHERE id = ?1",
            params![event_id],
        )?;
        Ok(())
    }

    pub fn has_feedback_event(&self, item_id: &str, action: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM feedback_events WHERE item_id = ?1 AND action = ?2 LIMIT 1",
                params![item_id, action],
                |row| row.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    pub fn list_feedback_events(
        &self,
        item_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<FeedbackEventRow>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(iid) = item_id {
            let mut stmt = conn.prepare(
                "SELECT id, item_id, action, matched_node, author_key, created_at, wiki_synced
                 FROM feedback_events WHERE item_id = ?1 ORDER BY created_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![iid, limit as i64], map_feedback_event_row)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, item_id, action, matched_node, author_key, created_at, wiki_synced
                 FROM feedback_events ORDER BY created_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], map_feedback_event_row)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }
}

fn map_feedback_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FeedbackEventRow> {
    let synced: i64 = row.get(6)?;
    Ok(FeedbackEventRow {
        id: row.get(0)?,
        item_id: row.get(1)?,
        action: row.get(2)?,
        matched_node: row.get(3)?,
        author_key: row.get(4)?,
        created_at: row.get(5)?,
        wiki_synced: synced != 0,
    })
}
