//! User stance and cognitive profile suggestion parsing, formatting, and writeback.

use ideadig_core::{CriterionItem, ProfileConfig, StanceItem, WorldviewItem, strip_think_tags};
use serde_json::Value;
use uuid::Uuid;

use crate::commands::ProfileSuggestionKind;

pub fn parse_suggestion_kind(raw: &str) -> ProfileSuggestionKind {
    match raw.trim() {
        "stance_add" => ProfileSuggestionKind::StanceAdd,
        "stance_update" => ProfileSuggestionKind::StanceUpdate,
        "criterion_add" | "criteria_add" => ProfileSuggestionKind::CriterionAdd,
        "criterion_update" | "criteria_update" => ProfileSuggestionKind::CriterionUpdate,
        "worldview_hint" | "worldview_add" | "worldview_update" => {
            ProfileSuggestionKind::WorldviewHint
        }
        "style_update" => ProfileSuggestionKind::StyleUpdate,
        _ => ProfileSuggestionKind::StanceUpdate,
    }
}

fn clean_suggestion_text(raw: &str) -> String {
    strip_think_tags(raw).trim().to_owned()
}

fn extract_suggestion_str(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        payload
            .get(*key)
            .and_then(Value::as_str)
            .map(clean_suggestion_text)
            .filter(|s| !s.is_empty())
    })
}

fn extract_suggestion_str_list(payload: &Value, keys: &[&str]) -> Vec<String> {
    for key in keys {
        if let Some(arr) = payload.get(*key).and_then(Value::as_array) {
            let items: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(clean_suggestion_text)
                .filter(|s| !s.is_empty())
                .collect();
            if !items.is_empty() {
                return items;
            }
        }
    }
    Vec::new()
}

fn format_name_description(payload: &Value) -> Option<String> {
    let name = extract_suggestion_str(payload, &["name", "title", "proposed_name"]);
    let desc = extract_suggestion_str(
        payload,
        &["description", "proposed_description", "rule", "summary", "content"],
    );
    match (name, desc) {
        (Some(n), Some(d)) if n == d => Some(n),
        (Some(n), Some(d)) => Some(format!("{n}：{d}")),
        (Some(n), None) => Some(n),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

fn fallback_object_summary(payload: &Value) -> String {
    if let Some(pair) = format_name_description(payload) {
        return pair;
    }
    if let Some(text) = extract_suggestion_str(
        payload,
        &[
            "summary",
            "proposed_position",
            "position",
            "statement",
            "proposed_statement",
            "description",
            "tone",
            "name",
            "title",
            "content",
            "reason",
        ],
    ) {
        return text;
    }
    if let Some(map) = payload.as_object() {
        let mut entries: Vec<(&String, String)> = map
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "id" | "stance_id"
                        | "criterion_id"
                        | "worldview_id"
                        | "kind"
                        | "status"
                        | "source_ref"
                        | "confidence"
                        | "reason"
                        | "rationale"
                )
            })
            .filter_map(|(k, v)| {
                let s = clean_suggestion_text(v.as_str()?);
                (!s.is_empty()).then_some((k, s))
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        if !entries.is_empty() {
            return entries
                .into_iter()
                .map(|(_, s)| s)
                .collect::<Vec<_>>()
                .join(" · ");
        }
    }
    "画像更新建议".to_owned()
}

/// Formats a `profile_suggestions` row into clean human-readable `(summary, reason)` text,
/// ensuring raw JSON or `<think>` reasoning markup never leaks to the UI.
pub fn format_profile_suggestion_display(
    kind: ProfileSuggestionKind,
    payload_json: &str,
) -> (String, Option<String>) {
    let Ok(payload) = serde_json::from_str::<Value>(payload_json) else {
        let cleaned = clean_suggestion_text(payload_json);
        let summary = if cleaned.is_empty() {
            "画像更新建议".to_owned()
        } else {
            cleaned
        };
        return (summary, None);
    };

    if let Some(s) = payload.as_str() {
        let cleaned = clean_suggestion_text(s);
        let summary = if cleaned.is_empty() {
            "画像更新建议".to_owned()
        } else {
            cleaned
        };
        return (summary, None);
    }

    let reason = extract_suggestion_str(&payload, &["reason", "rationale"]);
    let summary = match kind {
        ProfileSuggestionKind::CriterionAdd | ProfileSuggestionKind::CriterionUpdate => {
            format_name_description(&payload).unwrap_or_else(|| fallback_object_summary(&payload))
        }
        ProfileSuggestionKind::StanceAdd | ProfileSuggestionKind::StanceUpdate => {
            extract_suggestion_str(
                &payload,
                &[
                    "proposed_position",
                    "position",
                    "summary",
                    "statement",
                    "claim",
                    "description",
                    "content",
                ],
            )
            .unwrap_or_else(|| fallback_object_summary(&payload))
        }
        ProfileSuggestionKind::WorldviewHint => extract_suggestion_str(
            &payload,
            &[
                "statement",
                "proposed_statement",
                "summary",
                "description",
                "content",
            ],
        )
        .unwrap_or_else(|| fallback_object_summary(&payload)),
        ProfileSuggestionKind::StyleUpdate => {
            let mut parts = Vec::new();
            if let Some(tone) = extract_suggestion_str(&payload, &["tone"]) {
                parts.push(format!("语气：{tone}"));
            }
            let rules =
                extract_suggestion_str_list(&payload, &["structure_rules", "structure_preferences"]);
            if !rules.is_empty() {
                parts.push(format!("结构偏好：{}", rules.join("；")));
            }
            let ppt = extract_suggestion_str_list(&payload, &["ppt_rules", "ppt_guidelines"]);
            if !ppt.is_empty() {
                parts.push(format!("PPT 规范：{}", ppt.join("；")));
            }
            if parts.is_empty() {
                fallback_object_summary(&payload)
            } else {
                parts.join("；")
            }
        }
    };

    let reason = reason.filter(|r| r != &summary);
    (summary, reason)
}

/// Applies an accepted `profile_suggestions` item to `ProfileConfig` without ever
/// persisting raw JSON strings into user-facing profile fields.
pub fn apply_profile_suggestion_to_config(
    profile: &mut ProfileConfig,
    kind_raw: &str,
    payload_json: &str,
    source_ref: &str,
) {
    let kind = parse_suggestion_kind(kind_raw);
    let payload: Value = serde_json::from_str(payload_json).unwrap_or(Value::Null);
    let source_doc_ids = if source_ref.trim().is_empty() {
        Vec::new()
    } else {
        vec![source_ref.to_owned()]
    };

    match kind {
        ProfileSuggestionKind::StanceAdd => {
            let Some(position) = extract_suggestion_str(
                &payload,
                &[
                    "proposed_position",
                    "position",
                    "summary",
                    "statement",
                    "claim",
                    "description",
                    "content",
                ],
            ) else {
                return;
            };
            let confidence = payload
                .get("confidence")
                .and_then(Value::as_f64)
                .unwrap_or(0.75)
                .clamp(0.0, 1.0);
            profile.stances.push(StanceItem {
                id: format!("st_{}", Uuid::new_v4().simple()),
                position,
                confidence,
                source_doc_ids,
            });
        }
        ProfileSuggestionKind::StanceUpdate => {
            let stance_id = payload.get("stance_id").and_then(Value::as_str);
            let new_pos = extract_suggestion_str(
                &payload,
                &[
                    "proposed_position",
                    "position",
                    "summary",
                    "statement",
                    "claim",
                    "description",
                    "content",
                ],
            );
            let new_conf = payload.get("confidence").and_then(Value::as_f64);
            if let Some(st) = profile
                .stances
                .iter_mut()
                .find(|s| stance_id.is_some_and(|id| s.id == id))
            {
                if let Some(pos) = new_pos {
                    st.position = pos;
                }
                if let Some(conf) = new_conf {
                    st.confidence = conf.clamp(0.0, 1.0);
                }
                if !source_ref.is_empty() && !st.source_doc_ids.iter().any(|r| r == source_ref) {
                    st.source_doc_ids.push(source_ref.to_owned());
                }
            } else if let Some(pos) = new_pos {
                profile.stances.push(StanceItem {
                    id: format!("st_{}", Uuid::new_v4().simple()),
                    position: pos,
                    confidence: new_conf.unwrap_or(0.75).clamp(0.0, 1.0),
                    source_doc_ids,
                });
            }
        }
        ProfileSuggestionKind::CriterionAdd | ProfileSuggestionKind::CriterionUpdate => {
            let criterion_id = payload.get("criterion_id").and_then(Value::as_str);
            let name = extract_suggestion_str(&payload, &["name", "title", "proposed_name"]);
            let desc = extract_suggestion_str(
                &payload,
                &["description", "proposed_description", "rule", "summary", "content"],
            );
            if name.is_none() && desc.is_none() {
                return;
            }
            if let Some(existing) = profile.criteria.iter_mut().find(|c| {
                criterion_id.is_some_and(|id| c.id == id)
                    || name.as_deref().is_some_and(|n| !n.is_empty() && c.name == n)
            }) {
                if let Some(n) = name {
                    existing.name = n;
                }
                if let Some(d) = desc {
                    existing.description = d;
                }
                if !source_ref.is_empty()
                    && !existing.source_doc_ids.iter().any(|r| r == source_ref)
                {
                    existing.source_doc_ids.push(source_ref.to_owned());
                }
            } else {
                profile.criteria.push(CriterionItem {
                    id: format!("cr_{}", Uuid::new_v4().simple()),
                    name: name.unwrap_or_default(),
                    description: desc.unwrap_or_default(),
                    source_doc_ids,
                });
            }
        }
        ProfileSuggestionKind::WorldviewHint => {
            if let Some(stmt) = extract_suggestion_str(
                &payload,
                &[
                    "statement",
                    "proposed_statement",
                    "summary",
                    "description",
                    "content",
                ],
            ) {
                profile.worldview.push(WorldviewItem {
                    id: format!("wv_{}", Uuid::new_v4().simple()),
                    statement: stmt,
                    source_doc_ids,
                });
            }
        }
        ProfileSuggestionKind::StyleUpdate => {
            if let Some(tone) = extract_suggestion_str(&payload, &["tone"]) {
                profile.writing_style.tone = tone;
            }
            for rule in extract_suggestion_str_list(
                &payload,
                &["structure_rules", "structure_preferences"],
            ) {
                if !profile.writing_style.structure_rules.contains(&rule) {
                    profile.writing_style.structure_rules.push(rule);
                }
            }
            for rule in extract_suggestion_str_list(&payload, &["ppt_rules", "ppt_guidelines"]) {
                if !profile.writing_style.ppt_rules.contains(&rule) {
                    profile.writing_style.ppt_rules.push(rule);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_suggestion_kind_maps_aliases_and_defaults_to_stance_update() {
        assert_eq!(parse_suggestion_kind(" stance_add "), ProfileSuggestionKind::StanceAdd);
        assert_eq!(parse_suggestion_kind("criteria_add"), ProfileSuggestionKind::CriterionAdd);
        assert_eq!(parse_suggestion_kind("criteria_update"), ProfileSuggestionKind::CriterionUpdate);
        assert_eq!(parse_suggestion_kind("worldview_add"), ProfileSuggestionKind::WorldviewHint);
        assert_eq!(parse_suggestion_kind("style_update"), ProfileSuggestionKind::StyleUpdate);
        assert_eq!(parse_suggestion_kind("unknown_kind"), ProfileSuggestionKind::StanceUpdate);
    }

    #[test]
    fn format_profile_suggestion_display_strips_think_tags_for_plain_text() {
        let (summary, reason) = format_profile_suggestion_display(
            ProfileSuggestionKind::StanceAdd,
            "<think>internal</think>支持可验证的模块化架构",
        );
        assert_eq!(summary, "支持可验证的模块化架构");
        assert!(reason.is_none());
    }

    #[test]
    fn apply_profile_suggestion_appends_stance_and_deduplicates_style_rules() {
        let mut profile = ProfileConfig::default();
        apply_profile_suggestion_to_config(
            &mut profile,
            "stance_add",
            r#"{"position":"保持模块深接口","confidence":0.9}"#,
            "wiki/arch",
        );
        assert_eq!(profile.stances.len(), 1);
        assert_eq!(profile.stances[0].position, "保持模块深接口");
        assert_eq!(profile.stances[0].source_doc_ids, vec!["wiki/arch".to_owned()]);

        let style_payload = r#"{"tone":"简洁直接","ppt_rules":["每页一个观点"]}"#;
        apply_profile_suggestion_to_config(&mut profile, "style_update", style_payload, "wiki/s1");
        apply_profile_suggestion_to_config(&mut profile, "style_update", style_payload, "wiki/s2");
        assert_eq!(profile.writing_style.tone, "简洁直接");
        assert_eq!(profile.writing_style.ppt_rules, vec!["每页一个观点".to_owned()]);
    }
}
