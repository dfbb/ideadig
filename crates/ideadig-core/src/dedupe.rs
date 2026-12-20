//! URL canonicalization and cross-source near-duplicate clustering via `last30days-core`.

use std::collections::HashMap;

use ideadig_connectors::RawFeedItem;
use last30days_core::cluster::{ClusterCandidate, ClusterPlan, WindowState, cluster_candidates};
use last30days_core::dedupe::PreparedText;
use serde::{Deserialize, Serialize};
use url::Url;

const TRACKING_EXACT_PARAMS: &[&str] = &["fbclid", "gclid", "spm", "ref", "mc_cid", "mc_eid"];

/// Canonicalizes an item URL by stripping tracking query parameters (`utm_*`, `fbclid`,
/// `gclid`, `spm`, `ref`, etc.), fragments, and trailing slashes, and sorting remaining
/// query parameters deterministically.
pub fn canonicalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return trimmed.trim_end_matches('/').to_owned();
    };

    parsed.set_fragment(None);

    let mut kept_pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            let lower = k.to_ascii_lowercase();
            !lower.starts_with("utm_") && !TRACKING_EXACT_PARAMS.contains(&lower.as_str())
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if kept_pairs.is_empty() {
        parsed.set_query(None);
    } else {
        kept_pairs.sort();
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in kept_pairs {
            serializer.append_pair(&k, &v);
        }
        let encoded = serializer.finish();
        parsed.set_query(Some(&encoded));
    }

    let path = parsed.path().to_owned();
    if path.len() > 1 && path.ends_with('/') {
        let stripped = path.trim_end_matches('/');
        parsed.set_path(if stripped.is_empty() { "/" } else { stripped });
    }

    let mut result = parsed.to_string();
    if parsed.path() == "/" && parsed.query().is_none() && result.ends_with('/') {
        result.pop();
    }
    result
}

/// Computes hybrid trigram/token similarity between two texts via `last30days-core`.
pub fn text_similarity(left: &str, right: &str) -> f64 {
    let a = PreparedText::new(left);
    let b = PreparedText::new(right);
    a.similarity(&b)
}

/// Event cluster produced by `dedupe_and_cluster`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusteredBatch {
    pub cluster_id: String,
    pub title: String,
    pub primary: RawFeedItem,
    pub primary_canonical_url: String,
    pub members: Vec<RawFeedItem>,
    pub member_canonical_urls: Vec<String>,
    pub sources: Vec<String>,
    pub score: f64,
    pub uncertainty: Option<String>,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn initial_candidate_score(item: &RawFeedItem) -> f64 {
    let base = if item.is_bookmark { 85.0 } else { 70.0 };
    let content_bonus = (item.content.chars().count().min(2000) as f64) / 200.0;
    (base + content_bonus).clamp(0.0, 100.0)
}

/// Performs exact canonical-URL deduplication followed by story clustering via
/// `last30days_core::cluster::cluster_candidates` (`intent = "breaking_news"`,
/// `cluster_mode = "story"`, candidate scores mapped to `0.0..=100.0`).
pub fn dedupe_and_cluster(items: &[RawFeedItem]) -> Vec<ClusteredBatch> {
    if items.is_empty() {
        return Vec::new();
    }

    // Pass 1: exact canonical-URL deduplication while preserving bookmark signal, richer body,
    // and every merged source alias `(platform, external_id)`.
    let mut unique_items: Vec<(String, RawFeedItem, Vec<RawFeedItem>)> =
        Vec::with_capacity(items.len());
    let mut url_to_idx: HashMap<String, usize> = HashMap::with_capacity(items.len());

    for item in items {
        let canonical = canonicalize_url(&item.url);
        if let Some(&idx) = url_to_idx.get(&canonical) {
            let (_, existing, merged_aliases) = &mut unique_items[idx];
            if item.is_bookmark {
                existing.is_bookmark = true;
            }
            if item.content.len() > existing.content.len() {
                existing.content = item.content.clone();
                existing.needs_full_text = item.needs_full_text;
            }
            if existing.author.is_none() && item.author.is_some() {
                existing.author = item.author.clone();
            }
            if existing.published_at.is_none() && item.published_at.is_some() {
                existing.published_at = item.published_at.clone();
            }
            merged_aliases.push(item.clone());
        } else {
            let idx = unique_items.len();
            url_to_idx.insert(canonical.clone(), idx);
            unique_items.push((canonical, item.clone(), Vec::new()));
        }
    }

    // Pass 2: build ClusterCandidates with scores in 0.0..=100.0 and invoke last30days-core.
    let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(unique_items.len());
    let candidates: Vec<ClusterCandidate> = unique_items
        .iter()
        .enumerate()
        .map(|(idx, (_, item, merged_aliases))| {
            let candidate_id = format!("cand-{idx}");
            id_to_idx.insert(candidate_id.clone(), idx);
            let mut sources = vec![item.platform.clone()];
            for dup in merged_aliases {
                if !sources.contains(&dup.platform) {
                    sources.push(dup.platform.clone());
                }
            }
            ClusterCandidate {
                candidate_id,
                title: item.title.clone(),
                snippet: truncate_chars(&item.content, 400),
                sources,
                final_score: initial_candidate_score(item),
                window_state: WindowState::InWindow,
            }
        })
        .collect();

    let plan = ClusterPlan {
        intent: "breaking_news".to_owned(),
        cluster_mode: "story".to_owned(),
        raw_topic: String::new(),
    };

    let clusters = cluster_candidates(&candidates, &plan);

    let mut out = Vec::with_capacity(clusters.len());
    for cluster in clusters {
        let member_indices: Vec<usize> = cluster
            .candidate_ids
            .iter()
            .filter_map(|cid| id_to_idx.get(cid).copied())
            .collect();
        if member_indices.is_empty() {
            continue;
        }

        let primary_idx = cluster
            .representative_ids
            .first()
            .and_then(|cid| id_to_idx.get(cid).copied())
            .unwrap_or(member_indices[0]);

        let (primary_canonical_url, primary, _) = unique_items[primary_idx].clone();
        let mut members = Vec::with_capacity(member_indices.len());
        let mut member_canonical_urls = Vec::with_capacity(member_indices.len());
        for idx in member_indices {
            let (url, item, merged_aliases) = &unique_items[idx];
            member_canonical_urls.push(url.clone());
            members.push(item.clone());
            for dup in merged_aliases {
                member_canonical_urls.push(url.clone());
                members.push(dup.clone());
            }
        }

        out.push(ClusteredBatch {
            cluster_id: cluster.cluster_id,
            title: cluster.title,
            primary,
            primary_canonical_url,
            members,
            member_canonical_urls,
            sources: cluster.sources,
            score: cluster.score,
            uncertainty: cluster.uncertainty,
        });
    }

    out
}
