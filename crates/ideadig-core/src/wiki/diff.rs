//! `git2` tree diff helpers and `ProfileDiff` computation for incremental Wiki reconciliation.

use std::collections::HashMap;

use git2::{DiffFormat, DiffOptions, Repository, Tree};
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::ProfileConfig;
use crate::error::{CoreError, Result};

pub(super) fn compute_tree_diff_for_path(
    repo: &Repository,
    parent_tree: Option<&Tree<'_>>,
    tree: &Tree<'_>,
    rel_path: &str,
) -> Result<String> {
    let mut opts = DiffOptions::new();
    opts.pathspec(rel_path);
    let diff = repo
        .diff_tree_to_tree(parent_tree, Some(tree), Some(&mut opts))
        .map_err(|e| CoreError::Wiki(format!("git2 diff_tree_to_tree failed: {e}")))?;

    let mut patch = String::new();
    diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        if matches!(line.origin(), '+' | '-' | ' ') {
            patch.push(line.origin());
        }
        patch.push_str(&String::from_utf8_lossy(line.content()));
        true
    })
    .map_err(|e| CoreError::Wiki(format!("git2 diff.print failed: {e}")))?;

    Ok(patch)
}

#[derive(Debug, Serialize)]
pub(super) struct ProfileDiff {
    added_stances: Vec<Value>,
    modified_stances: Vec<Value>,
    removed_stances: Vec<Value>,
    worldview_changes: Vec<Value>,
    criteria_changes: Vec<Value>,
}

impl ProfileDiff {
    pub(super) fn is_empty(&self) -> bool {
        self.added_stances.is_empty()
            && self.modified_stances.is_empty()
            && self.removed_stances.is_empty()
            && self.worldview_changes.is_empty()
            && self.criteria_changes.is_empty()
    }

    pub(super) fn impact_keywords(&self) -> Vec<String> {
        let mut out = Vec::new();
        let push_terms = |text: &str, out: &mut Vec<String>| {
            for seg in text.split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '，' | '。'
                            | '；'
                            | '：'
                            | '、'
                            | '！'
                            | '？'
                            | '（'
                            | '）'
                            | '「'
                            | '」'
                            | '『'
                            | '』'
                            | '《'
                            | '》'
                            | '【'
                            | '】'
                            | ','
                            | '.'
                            | ';'
                            | ':'
                            | '!'
                            | '?'
                            | '('
                            | ')'
                            | '['
                            | ']'
                            | '"'
                            | '\''
                    )
            }) {
                let seg = seg.trim();
                let len = seg.chars().count();
                if (2..=16).contains(&len) {
                    out.push(seg.to_owned());
                } else if len > 16 {
                    let prefix: String = seg.chars().take(8).collect();
                    out.push(prefix);
                }
            }
        };
        for item in self
            .added_stances
            .iter()
            .chain(self.modified_stances.iter())
            .chain(self.removed_stances.iter())
        {
            for key in ["position", "after", "before"] {
                if let Some(text) = item.get(key).and_then(Value::as_str) {
                    push_terms(text, &mut out);
                }
            }
        }
        for item in &self.worldview_changes {
            if let Some(s) = item
                .get("after")
                .or_else(|| item.get("before"))
                .and_then(Value::as_str)
            {
                push_terms(s, &mut out);
            }
        }
        for item in &self.criteria_changes {
            if let Some(name) = item.get("name").and_then(Value::as_str)
                && !name.trim().is_empty()
            {
                out.push(name.trim().to_owned());
            }
        }
        out
    }
}

pub(super) fn compute_profile_diff(before: &ProfileConfig, after: &ProfileConfig) -> ProfileDiff {
    let before_stances: HashMap<&str, _> = before
        .stances
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();
    let after_stances: HashMap<&str, _> = after
        .stances
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();

    let mut added_stances = Vec::new();
    let mut modified_stances = Vec::new();
    let mut removed_stances = Vec::new();

    for (id, a) in &after_stances {
        match before_stances.get(*id) {
            None => added_stances.push(json!({
                "id": a.id,
                "position": a.position,
                "confidence": a.confidence,
            })),
            Some(b) if b.position != a.position || (b.confidence - a.confidence).abs() > 1e-6 => {
                modified_stances.push(json!({
                    "id": a.id,
                    "before": b.position,
                    "after": a.position,
                    "before_confidence": b.confidence,
                    "after_confidence": a.confidence,
                }));
            }
            _ => {}
        }
    }

    for (id, b) in &before_stances {
        if !after_stances.contains_key(id) {
            removed_stances.push(json!({
                "id": b.id,
                "before": b.position,
            }));
        }
    }

    let before_wv: HashMap<&str, &str> = before
        .worldview
        .iter()
        .map(|w| (w.id.as_str(), w.statement.as_str()))
        .collect();
    let after_wv: HashMap<&str, &str> = after
        .worldview
        .iter()
        .map(|w| (w.id.as_str(), w.statement.as_str()))
        .collect();
    let mut worldview_changes = Vec::new();
    for (id, stmt) in &after_wv {
        match before_wv.get(*id) {
            None => worldview_changes.push(json!({"id": id, "after": stmt})),
            Some(prev) if prev != stmt => {
                worldview_changes.push(json!({"id": id, "before": prev, "after": stmt}))
            }
            _ => {}
        }
    }
    for (id, prev) in &before_wv {
        if !after_wv.contains_key(id) {
            worldview_changes.push(json!({"id": id, "before": prev, "removed": true}));
        }
    }

    let before_cr: HashMap<&str, _> = before
        .criteria
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let after_cr: HashMap<&str, _> = after
        .criteria
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let mut criteria_changes = Vec::new();
    for (id, c) in &after_cr {
        match before_cr.get(*id) {
            None => criteria_changes.push(json!({"id": id, "name": c.name, "after": c.description})),
            Some(prev) if prev.description != c.description || prev.name != c.name => {
                criteria_changes.push(json!({
                    "id": id,
                    "name": c.name,
                    "before": prev.description,
                    "after": c.description,
                }))
            }
            _ => {}
        }
    }
    for (id, prev) in &before_cr {
        if !after_cr.contains_key(id) {
            criteria_changes.push(json!({"id": id, "name": prev.name, "before": prev.description, "removed": true}));
        }
    }

    ProfileDiff {
        added_stances,
        modified_stances,
        removed_stances,
        worldview_changes,
        criteria_changes,
    }
}

