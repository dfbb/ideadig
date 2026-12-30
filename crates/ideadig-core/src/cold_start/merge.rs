//! Preserved user/accepted interest direction merging during regeneration.

use crate::config::{Direction, InterestsConfig};

pub fn merge_preserved_interests(
    existing: &InterestsConfig,
    mut generated: InterestsConfig,
) -> InterestsConfig {
    generated.custom_keywords = existing.custom_keywords.clone();

    let mut preserved_names: std::collections::HashSet<String> = generated
        .custom_keywords
        .iter()
        .map(|n| n.name.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut to_preserve: Vec<(String, crate::config::InterestNode)> = Vec::new();
    for dir in &existing.directions {
        for node in &dir.nodes {
            if matches!(
                node.source.as_str(),
                "user" | "discovered" | "accepted_candidate"
            ) {
                to_preserve.push((dir.name.clone(), node.clone()));
            }
        }
    }

    for (old_dir_name, preserved) in to_preserve {
        let norm_name = preserved.name.trim().to_lowercase();
        if norm_name.is_empty() || !preserved_names.insert(norm_name.clone()) {
            continue;
        }

        let old_dir_norm = old_dir_name.trim().to_lowercase();
        let target_idx = generated
            .directions
            .iter()
            .position(|d| d.name.trim().to_lowercase() == old_dir_norm);

        for (idx, d) in generated.directions.iter_mut().enumerate() {
            if Some(idx) != target_idx {
                d.nodes.retain(|n| {
                    !(n.source == "seed"
                        && (n.id == preserved.id || n.name.trim().to_lowercase() == norm_name))
                });
            }
        }

        let dup_elsewhere = generated.directions.iter().enumerate().any(|(idx, d)| {
            Some(idx) != target_idx
                && d.nodes
                    .iter()
                    .any(|n| n.id == preserved.id || n.name.trim().to_lowercase() == norm_name)
        });
        if dup_elsewhere {
            continue;
        }

        let dir_idx = match target_idx {
            Some(idx) => idx,
            None => {
                if let Some(other_idx) = generated
                    .directions
                    .iter()
                    .position(|d| d.name.trim() == "其他")
                {
                    other_idx
                } else {
                    generated.directions.push(Direction {
                        id: "dir_other".to_owned(),
                        name: "其他".to_owned(),
                        description: "原分类变更后保留的关键词".to_owned(),
                        weight: 0.75,
                        nodes: Vec::new(),
                    });
                    generated.directions.len() - 1
                }
            }
        };

        if let Some(existing_in_target) = generated.directions[dir_idx]
            .nodes
            .iter_mut()
            .find(|n| n.id == preserved.id || n.name.trim().to_lowercase() == norm_name)
        {
            existing_in_target.id = preserved.id;
            existing_in_target.name = preserved.name;
            existing_in_target.weight = preserved.weight;
            existing_in_target.source = preserved.source;
            if !preserved.description.trim().is_empty() {
                existing_in_target.description = preserved.description;
            }
            continue;
        }

        generated.directions[dir_idx].nodes.push(preserved);
    }

    generated.directions.retain(|d| !d.nodes.is_empty());

    let active_names: std::collections::HashSet<String> = generated
        .all_nodes()
        .into_iter()
        .map(|n| n.name.trim().to_lowercase())
        .collect();
    let mut seen_candidates: std::collections::HashSet<String> = generated
        .pending_candidates
        .iter()
        .map(|c| c.name.trim().to_lowercase())
        .collect();
    for cand in &existing.pending_candidates {
        let key = cand.name.trim().to_lowercase();
        if !active_names.contains(&key) && seen_candidates.insert(key) {
            generated.pending_candidates.push(cand.clone());
        }
    }

    generated
}
