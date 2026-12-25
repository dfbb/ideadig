//! URL canonicalization and cross-source near-duplicate clustering via `last30days-core`.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use ideadig_connectors::{RawFeedItem, parse_published_timestamp};
use last30days_core::cluster::{ClusterCandidate, ClusterPlan, WindowState, cluster_candidates};
use last30days_core::dedupe::PreparedText;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::local_ranker::tokenize_bilingual;
use crate::ranking::cosine_similarity;

const TRACKING_EXACT_PARAMS: &[&str] = &["fbclid", "gclid", "spm", "ref", "mc_cid", "mc_eid"];

/// Maximum Hamming distance for L2 64-bit SimHash near-duplicate merging.
pub const SIMHASH_HAMMING_THRESHOLD: u32 = 3;

/// Minimum cosine similarity for L3 same-event clustering.
pub const EVENT_CLUSTER_COSINE_THRESHOLD: f64 = 0.88;

/// Maximum publication-time difference (hours) for L3 same-event clustering.
pub const EVENT_CLUSTER_WINDOW_HOURS: f64 = 72.0;

/// Expected local embedding dimension for L3 event clustering.
pub const EVENT_EMBEDDING_DIM: usize = 256;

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

fn item_url_or_uid_keys(item: &RawFeedItem, canonical: &str) -> Vec<String> {
    let mut keys = Vec::with_capacity(6);
    if !canonical.is_empty() {
        keys.push(format!("canon:{canonical}"));
    }
    keys.extend(ideadig_connectors::active_search_item_keys(
        &item.platform,
        &item.external_id,
        &item.url,
    ));
    keys
}

/// Performs exact canonical-URL and platform-UID deduplication followed by story clustering via
/// `last30days_core::cluster::cluster_candidates` (`intent = "breaking_news"`,
/// `cluster_mode = "story"`, candidate scores mapped to `0.0..=100.0`).
pub fn dedupe_and_cluster(items: &[RawFeedItem]) -> Vec<ClusteredBatch> {
    if items.is_empty() {
        return Vec::new();
    }

    // Pass 1: exact canonical-URL or platform-UID deduplication (never text title) while preserving
    // bookmark signal, richer body, and every merged source alias `(platform, external_id)`.
    let mut unique_items: Vec<(String, RawFeedItem, Vec<RawFeedItem>)> =
        Vec::with_capacity(items.len());
    let mut key_to_idx: HashMap<String, usize> = HashMap::with_capacity(items.len() * 2);

    for item in items {
        let canonical = canonicalize_url(&item.url);
        let lookup_keys = item_url_or_uid_keys(item, &canonical);
        if let Some(idx) = lookup_keys.iter().find_map(|k| key_to_idx.get(k).copied()) {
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
            if existing.external_id.trim().is_empty() && !item.external_id.trim().is_empty() {
                existing.external_id = item.external_id.clone();
            }
            for k in lookup_keys {
                key_to_idx.entry(k).or_insert(idx);
            }
            merged_aliases.push(item.clone());
        } else {
            let idx = unique_items.len();
            for k in lookup_keys {
                key_to_idx.insert(k, idx);
            }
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

/// Candidate item supplied to [`dedupe_and_cluster_three_layer`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreeLayerCandidate {
    pub key: String,
    pub canonical_url: String,
    pub platform: String,
    pub external_id: String,
    pub title: String,
    pub content: String,
    pub published_at: Option<String>,
    pub fetched_at: Option<String>,
    pub prefilter_score: f64,
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
    #[serde(default)]
    pub simhash: Option<u64>,
}

/// Persisted historical article reference used for cross-day L1/L2/L3 dedupe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExistingArticleRef {
    pub article_id: String,
    pub canonical_url: String,
    pub platform: String,
    pub external_id: String,
    pub simhash: Option<u64>,
    pub cluster_id: Option<String>,
    pub cluster_primary_id: Option<String>,
    pub published_at: Option<String>,
    pub fetched_at: Option<String>,
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
}

/// Deduplication layer that matched a pair of articles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupeLayer {
    L1CanonicalUrl,
    L2SimHash,
    L3EventCluster,
}

/// Candidate matched against a persisted historical article (cross-day rule).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExistingDuplicateMatch {
    pub candidate_key: String,
    pub existing_article_id: String,
    pub layer: DedupeLayer,
    pub hamming_distance: Option<u32>,
    pub cosine_similarity: Option<f64>,
    pub cluster_id: Option<String>,
    pub cluster_primary_id: Option<String>,
}

/// New event cluster formed from surviving batch candidates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventCluster {
    pub cluster_id: String,
    pub primary_key: String,
    pub primary_simhash: u64,
    /// Related report keys ("其他报道", excluding `primary_key`), ordered by descending `prefilter_score`.
    pub related_keys: Vec<String>,
    /// Exact L1/L2 duplicates merged into cluster members: `(dup_key, kept_key, layer)`.
    pub exact_duplicates: Vec<(String, String, DedupeLayer)>,
}

/// Output of [`dedupe_and_cluster_three_layer`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreeLayerDedupeReport {
    pub existing_matches: Vec<ExistingDuplicateMatch>,
    pub clusters: Vec<EventCluster>,
    pub simhashes: HashMap<String, u64>,
}

fn hash_token_u64(token: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in token.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // SplitMix64 finalizer for uniform bit distribution across all 64 bits.
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Computes a deterministic 64-bit term-frequency-weighted SimHash from `title + content`.
/// Returns `0` when no indexable tokens are present.
pub fn compute_simhash(title: &str, content: &str) -> u64 {
    let combined = format!("{title} {content}");
    let mut tokens = tokenize_bilingual(&combined);
    if tokens.is_empty() {
        tokens = combined
            .split_whitespace()
            .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
    }
    if tokens.is_empty() {
        return 0;
    }

    let mut weights: HashMap<String, i64> = HashMap::new();
    for tok in tokens {
        *weights.entry(tok).or_insert(0) += 1;
    }

    let mut acc = [0_i64; 64];
    for (tok, w) in weights {
        let h = hash_token_u64(&tok);
        for (bit, slot) in acc.iter_mut().enumerate() {
            if (h >> bit) & 1 == 1 {
                *slot += w;
            } else {
                *slot -= w;
            }
        }
    }

    let mut fingerprint = 0_u64;
    for (bit, &sum) in acc.iter().enumerate() {
        if sum > 0 {
            fingerprint |= 1_u64 << bit;
        }
    }
    fingerprint
}

/// Hamming distance between two 64-bit SimHash fingerprints.
pub fn simhash_hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Returns `true` when two non-zero 64-bit SimHash values are within [`SIMHASH_HAMMING_THRESHOLD`].
pub fn is_simhash_duplicate(a: u64, b: u64) -> bool {
    a != 0 && b != 0 && simhash_hamming_distance(a, b) <= SIMHASH_HAMMING_THRESHOLD
}

fn resolve_event_time(
    published_at: Option<&str>,
    fetched_at: Option<&str>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    published_at
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| parse_published_timestamp(s, now))
        .or_else(|| {
            fetched_at
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| parse_published_timestamp(s, now))
        })
}

fn event_pair_similarity(
    emb_a: Option<&[f32]>,
    time_a: Option<DateTime<Utc>>,
    emb_b: Option<&[f32]>,
    time_b: Option<DateTime<Utc>>,
) -> Option<f64> {
    let (Some(va), Some(vb), Some(ta), Some(tb)) = (emb_a, emb_b, time_a, time_b) else {
        return None;
    };
    if va.len() != EVENT_EMBEDDING_DIM || vb.len() != EVENT_EMBEDDING_DIM {
        return None;
    }
    let max_delta_secs = (EVENT_CLUSTER_WINDOW_HOURS * 3600.0) as i64;
    if (ta - tb).num_seconds().abs() > max_delta_secs {
        return None;
    }
    let cos = cosine_similarity(va, vb);
    (cos >= EVENT_CLUSTER_COSINE_THRESHOLD).then_some(cos)
}

/// Returns `true` when two 256-dim embeddings have cosine similarity `>= 0.88`
/// and publication timestamps within `72` hours.
pub fn is_same_event(
    emb_a: &[f32],
    published_a: Option<&str>,
    emb_b: &[f32],
    published_b: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    let ta = resolve_event_time(published_a, None, now);
    let tb = resolve_event_time(published_b, None, now);
    event_pair_similarity(Some(emb_a), ta, Some(emb_b), tb).is_some()
}

fn exact_keys(platform: &str, external_id: &str, canonical: &str) -> Vec<String> {
    let mut keys = Vec::with_capacity(6);
    if !canonical.is_empty() {
        keys.push(format!("canon:{canonical}"));
    }
    keys.extend(ideadig_connectors::active_search_item_keys(
        platform,
        external_id,
        canonical,
    ));
    keys
}

fn make_event_cluster_id(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    format!("evt_{}", hex::encode(&digest[..6]))
}

/// Runs unified L1 (canonical URL / platform UID), L2 (64-bit SimHash Hamming `<= 3`),
/// and L3 (256-dim Embedding cosine `>= 0.88`, `|Δt| <= 72h`) deduplication and event
/// clustering across both `existing` historical articles and the current batch.
pub fn dedupe_and_cluster_three_layer(
    candidates: &[ThreeLayerCandidate],
    existing: &[ExistingArticleRef],
    now: DateTime<Utc>,
) -> ThreeLayerDedupeReport {
    let mut simhashes = HashMap::with_capacity(candidates.len());
    if candidates.is_empty() {
        return ThreeLayerDedupeReport {
            existing_matches: Vec::new(),
            clusters: Vec::new(),
            simhashes,
        };
    }

    // Index historical L1 keys, L2 SimHashes, and L3 event times.
    let mut existing_url_map: HashMap<String, usize> = HashMap::with_capacity(existing.len() * 2);
    let mut existing_times: Vec<Option<DateTime<Utc>>> = Vec::with_capacity(existing.len());
    for (idx, ex) in existing.iter().enumerate() {
        let canon = canonicalize_url(&ex.canonical_url);
        for key in exact_keys(&ex.platform, &ex.external_id, &canon) {
            existing_url_map.entry(key).or_insert(idx);
        }
        existing_times.push(resolve_event_time(
            ex.published_at.as_deref(),
            ex.fetched_at.as_deref(),
            now,
        ));
    }

    // Precompute candidate metadata.
    let mut cand_canons: Vec<String> = Vec::with_capacity(candidates.len());
    let mut cand_hashes: Vec<u64> = Vec::with_capacity(candidates.len());
    let mut cand_times: Vec<Option<DateTime<Utc>>> = Vec::with_capacity(candidates.len());
    let mut cand_keys: Vec<Vec<String>> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let canon = canonicalize_url(&cand.canonical_url);
        let hash = cand
            .simhash
            .unwrap_or_else(|| compute_simhash(&cand.title, &cand.content));
        simhashes.insert(cand.key.clone(), hash);
        cand_keys.push(exact_keys(&cand.platform, &cand.external_id, &canon));
        cand_canons.push(canon);
        cand_hashes.push(hash);
        cand_times.push(resolve_event_time(
            cand.published_at.as_deref(),
            cand.fetched_at.as_deref(),
            now,
        ));
    }

    let mut existing_matches = Vec::new();
    let mut remaining: Vec<usize> = Vec::with_capacity(candidates.len());

    // Cross-day L1 then L2 exact deduplication against persisted articles.
    for (idx, cand) in candidates.iter().enumerate() {
        if let Some(ex_idx) = cand_keys[idx]
            .iter()
            .find_map(|k| existing_url_map.get(k).copied())
        {
            let ex = &existing[ex_idx];
            existing_matches.push(ExistingDuplicateMatch {
                candidate_key: cand.key.clone(),
                existing_article_id: ex.article_id.clone(),
                layer: DedupeLayer::L1CanonicalUrl,
                hamming_distance: None,
                cosine_similarity: None,
                cluster_id: ex.cluster_id.clone(),
                cluster_primary_id: ex.cluster_primary_id.clone(),
            });
            continue;
        }
        let h = cand_hashes[idx];
        let l2_hit = (h != 0).then(|| {
            existing
                .iter()
                .enumerate()
                .filter_map(|(ex_idx, ex)| {
                    let eh = ex.simhash?;
                    if is_simhash_duplicate(h, eh) {
                        Some((ex_idx, simhash_hamming_distance(h, eh)))
                    } else {
                        None
                    }
                })
                .min_by_key(|&(ex_idx, dist)| (dist, &existing[ex_idx].article_id))
        }).flatten();
        if let Some((ex_idx, dist)) = l2_hit {
            let ex = &existing[ex_idx];
            existing_matches.push(ExistingDuplicateMatch {
                candidate_key: cand.key.clone(),
                existing_article_id: ex.article_id.clone(),
                layer: DedupeLayer::L2SimHash,
                hamming_distance: Some(dist),
                cosine_similarity: None,
                cluster_id: ex.cluster_id.clone(),
                cluster_primary_id: ex.cluster_primary_id.clone(),
            });
            continue;
        }
        remaining.push(idx);
    }

    // Deterministic descending prefilter_score order so primary is always the highest-scoring item.
    remaining.sort_by(|&a, &b| {
        candidates[b]
            .prefilter_score
            .total_cmp(&candidates[a].prefilter_score)
            .then_with(|| candidates[b].content.len().cmp(&candidates[a].content.len()))
            .then_with(|| candidates[a].key.cmp(&candidates[b].key))
    });

    // Within-batch L1 + L2 deduplication.
    let mut survivors: Vec<usize> = Vec::with_capacity(remaining.len());
    let mut survivor_url_map: HashMap<String, usize> = HashMap::with_capacity(remaining.len() * 2);
    let mut exact_dups_by_survivor: HashMap<usize, Vec<(String, DedupeLayer)>> = HashMap::new();

    for idx in remaining {
        if let Some(kept_idx) = cand_keys[idx]
            .iter()
            .find_map(|k| survivor_url_map.get(k).copied())
        {
            exact_dups_by_survivor
                .entry(kept_idx)
                .or_default()
                .push((candidates[idx].key.clone(), DedupeLayer::L1CanonicalUrl));
            continue;
        }
        let h = cand_hashes[idx];
        let l2_kept = (h != 0).then(|| {
            survivors
                .iter()
                .copied()
                .filter(|&kept_idx| is_simhash_duplicate(h, cand_hashes[kept_idx]))
                .min_by_key(|&kept_idx| (simhash_hamming_distance(h, cand_hashes[kept_idx]), kept_idx))
        }).flatten();
        if let Some(kept_idx) = l2_kept {
            exact_dups_by_survivor
                .entry(kept_idx)
                .or_default()
                .push((candidates[idx].key.clone(), DedupeLayer::L2SimHash));
            continue;
        }
        for key in &cand_keys[idx] {
            survivor_url_map.entry(key.clone()).or_insert(idx);
        }
        survivors.push(idx);
    }

    // Cross-day L3 check on survivors, then within-batch L3 anchor clustering.
    let mut clusters: Vec<EventCluster> = Vec::new();
    let mut cluster_anchors: Vec<usize> = Vec::new();

    for idx in survivors {
        let cand = &candidates[idx];
        let best_existing_l3 = existing
            .iter()
            .enumerate()
            .filter_map(|(ex_idx, ex)| {
                let cos = event_pair_similarity(
                    cand.embedding.as_deref(),
                    cand_times[idx],
                    ex.embedding.as_deref(),
                    existing_times[ex_idx],
                )?;
                Some((ex_idx, cos))
            })
            .max_by(|&(ia, ca), &(ib, cb)| {
                ca.total_cmp(&cb)
                    .then_with(|| {
                        let a_primary = existing[ia].cluster_primary_id.is_none();
                        let b_primary = existing[ib].cluster_primary_id.is_none();
                        a_primary.cmp(&b_primary)
                    })
                    .then_with(|| existing[ib].article_id.cmp(&existing[ia].article_id))
            });

        if let Some((ex_idx, cos)) = best_existing_l3 {
            let ex = &existing[ex_idx];
            let primary_id = ex
                .cluster_primary_id
                .clone()
                .unwrap_or_else(|| ex.article_id.clone());
            existing_matches.push(ExistingDuplicateMatch {
                candidate_key: cand.key.clone(),
                existing_article_id: ex.article_id.clone(),
                layer: DedupeLayer::L3EventCluster,
                hamming_distance: None,
                cosine_similarity: Some(cos),
                cluster_id: ex.cluster_id.clone(),
                cluster_primary_id: Some(primary_id.clone()),
            });
            if let Some(dups) = exact_dups_by_survivor.remove(&idx) {
                for (dup_key, dup_layer) in dups {
                    existing_matches.push(ExistingDuplicateMatch {
                        candidate_key: dup_key,
                        existing_article_id: ex.article_id.clone(),
                        layer: dup_layer,
                        hamming_distance: None,
                        cosine_similarity: None,
                        cluster_id: ex.cluster_id.clone(),
                        cluster_primary_id: Some(primary_id.clone()),
                    });
                }
            }
            continue;
        }

        let matched_cluster = cluster_anchors
            .iter()
            .enumerate()
            .filter_map(|(c_idx, &anchor_idx)| {
                let cos = event_pair_similarity(
                    cand.embedding.as_deref(),
                    cand_times[idx],
                    candidates[anchor_idx].embedding.as_deref(),
                    cand_times[anchor_idx],
                )?;
                Some((c_idx, cos))
            })
            .max_by(|&(ca, sa), &(cb, sb)| sa.total_cmp(&sb).then_with(|| cb.cmp(&ca)));

        if let Some((c_idx, _)) = matched_cluster {
            let cluster = &mut clusters[c_idx];
            cluster.related_keys.push(cand.key.clone());
            if let Some(dups) = exact_dups_by_survivor.remove(&idx) {
                for (dup_key, dup_layer) in dups {
                    cluster
                        .exact_duplicates
                        .push((dup_key, cand.key.clone(), dup_layer));
                }
            }
        } else {
            let seed = if cand_canons[idx].is_empty() {
                cand.key.as_str()
            } else {
                cand_canons[idx].as_str()
            };
            let mut exact_duplicates = Vec::new();
            if let Some(dups) = exact_dups_by_survivor.remove(&idx) {
                for (dup_key, dup_layer) in dups {
                    exact_duplicates.push((dup_key, cand.key.clone(), dup_layer));
                }
            }
            cluster_anchors.push(idx);
            clusters.push(EventCluster {
                cluster_id: make_event_cluster_id(seed),
                primary_key: cand.key.clone(),
                primary_simhash: cand_hashes[idx],
                related_keys: Vec::new(),
                exact_duplicates,
            });
        }
    }

    ThreeLayerDedupeReport {
        existing_matches,
        clusters,
        simhashes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupe_pass1_merges_by_uid_or_url_not_by_text_title() {
        let items = vec![
            // Same Twitter UID across two different URL variants -> must merge into 1 cluster
            RawFeedItem {
                external_id: "2134724723359572396".to_owned(),
                url: "https://twitter.com/i/web/status/2134724723359572396".to_owned(),
                title: "Nvidia CUDA software moat".to_owned(),
                author: None,
                platform: "twitter".to_owned(),
                published_at: Some("2026-12-21T10:00:00Z".to_owned()),
                content: "Short".to_owned(),
                is_bookmark: false,
                needs_full_text: true,
            },
            RawFeedItem {
                external_id: "2134724723359572396".to_owned(),
                url: "https://x.com/nvidia/status/2134724723359572396".to_owned(),
                title: "Software has been Nvidia's strongest moat against rivals".to_owned(),
                author: Some("nvidia".to_owned()),
                platform: "twitter".to_owned(),
                published_at: Some("2026-12-21T10:00:00Z".to_owned()),
                content: "Software has been Nvidia's strongest moat against rivals in datacenter GPUs.".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            // Two distinct Reddit posts with identical short title ("AI harness") but different URLs/UIDs and distinct topics
            RawFeedItem {
                external_id: "1y8ktt5".to_owned(),
                url: "https://www.reddit.com/r/LocalLLaMA/comments/1y8ktt5/ai_harness".to_owned(),
                title: "AI harness".to_owned(),
                author: Some("alice".to_owned()),
                platform: "reddit".to_owned(),
                published_at: Some("2026-12-21T11:00:00Z".to_owned()),
                content: "Benchmarking browser automation sandboxes and MCP tool isolation on macOS.".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            RawFeedItem {
                external_id: "1z99999".to_owned(),
                url: "https://www.reddit.com/r/QuantumComputing/comments/1z99999/ai_harness".to_owned(),
                title: "AI harness".to_owned(),
                author: Some("bob".to_owned()),
                platform: "reddit".to_owned(),
                published_at: Some("2026-12-21T12:00:00Z".to_owned()),
                content: "Superconducting qubit calibration schedules using reinforcement learning controllers.".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
        ];

        let clusters = dedupe_and_cluster(&items);
        assert_eq!(
            clusters.len(),
            3,
            "same tweet UID must merge into 1 cluster while distinct Reddit UIDs with identical title stay separate"
        );
    }
}
