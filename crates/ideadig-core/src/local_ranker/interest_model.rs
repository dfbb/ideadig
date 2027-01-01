//! Deep module owning the resident 256-dim local encoder seam, canonical embedding hash/cache,
//! feature construction, Rocchio prototype, 320-dim AdaGrad logistic regression, and 256-dim
//! LinUCB uncertainty exploration.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};

use crate::config::{CUSTOM_KEYWORDS_DIRECTION_NAME, FeedbackSignalWeights, InterestsConfig};
use crate::db::{
    ArticleRow, Database, FeedbackItemStateRow, FeedbackSignal, FeedbackTransitionResult,
    LocalModelStateRow,
};
use crate::error::{CoreError, Result};

use super::{
    CORPUS_BODY_MAX_CHARS, EMBED_BODY_MAX_CHARS, LocalEmbedder, blend_vectors, is_zero_vec,
    l2_normalize_in_place, mean_normalized_vec, truncate_chars,
};

/// Output dimension of the bundled `blink-multilingual-64M-int8` static encoder.
pub const INTEREST_EMBED_DIM: usize = 256;

/// Sparse hashed metadata feature dimension (`source_id`, `platform`, `author`).
pub const SPARSE_FEATURE_DIM: usize = 64;

/// Total AdaGrad logistic regression input dimension (`[e; h]`).
pub const ADAGRAD_FEATURE_DIM: usize = INTEREST_EMBED_DIM + SPARSE_FEATURE_DIM;

/// Default title weight used when pooling `(title, body)` into a single unit vector.
const TITLE_POOL_WEIGHT: f32 = 0.60;

/// Rocchio ↔ AdaGrad blend smoothing constant (`r = n / (n + 20)`).
pub const ROCCHIO_LR_BLEND_K: f64 = 20.0;

/// Exponential time-decay half-life (days) applied to feedback history during retrain & rollback.
pub const DEFAULT_MODEL_HALF_LIFE_DAYS: f64 = 30.0;

/// Minimum exposure age (hours) before an unclicked impression enters full retrain as weak negative.
pub const UNCLICKED_EXPOSURE_HOURS: i64 = 48;

const ADAGRAD_LR: f64 = 0.2;
const ADAGRAD_L2: f64 = 1e-3;
const ADAGRAD_EPS: f64 = 1e-6;
const ADAGRAD_RETRAIN_EPOCHS: usize = 25;

/// Single lightweight text encoder seam owned by [`LocalInterestModel`].
pub trait TextEncoder: Send + Sync {
    fn model_id(&self) -> &str;
    fn dim(&self) -> usize;
    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>>;
}

/// Production encoder adapter backed by the process-cached bundled `blink-multilingual-64M-int8`.
#[derive(Clone)]
pub struct BlinkTextEncoder {
    embedder: LocalEmbedder,
}

impl BlinkTextEncoder {
    pub fn new(embedder: LocalEmbedder) -> Self {
        Self { embedder }
    }

    pub fn load_bundled(resource_dir: Option<&Path>, data_dir: Option<&Path>) -> Result<Self> {
        Ok(Self::new(LocalEmbedder::load_bundled(
            resource_dir,
            data_dir,
        )?))
    }

    pub fn embedder(&self) -> &LocalEmbedder {
        &self.embedder
    }
}

impl TextEncoder for BlinkTextEncoder {
    fn model_id(&self) -> &str {
        self.embedder.model_id()
    }

    fn dim(&self) -> usize {
        self.embedder.dim()
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        self.embedder.embed_batch(texts)
    }
}

/// Canonical content hash shared across the repository's `text_embeddings` cache.
pub fn canonical_embedding_hash(tag: &str, title: &str, body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tag.trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(title.trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(body.trim().as_bytes());
    hex::encode(&hasher.finalize()[..12])
}

/// Single cacheable `(title, body)` entry for [`LocalInterestModel::embed_title_body_cached`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedCacheItem {
    pub key: String,
    pub tag: String,
    pub title: String,
    pub body: String,
}

impl EmbedCacheItem {
    pub fn article(item_id: &str, title: &str, content: &str) -> Self {
        Self {
            key: format!("feed:{item_id}"),
            tag: "feed".to_owned(),
            title: title.trim().to_owned(),
            body: truncate_chars(content.trim(), EMBED_BODY_MAX_CHARS),
        }
    }

    pub fn corpus_doc(doc_id: &str, title: &str, content: &str) -> Self {
        Self {
            key: format!("corpus:{doc_id}"),
            tag: "corpus".to_owned(),
            title: title.trim().to_owned(),
            body: truncate_chars(content.trim(), CORPUS_BODY_MAX_CHARS),
        }
    }

    pub fn interest_node(node_id: &str, title: &str, description: &str) -> Self {
        Self {
            key: format!("node:{node_id}"),
            tag: "node".to_owned(),
            title: title.trim().to_owned(),
            body: description.trim().to_owned(),
        }
    }

    pub fn wiki_page(slug: &str, title: &str, body: &str) -> Self {
        Self {
            key: format!("wiki:{slug}"),
            tag: "wiki".to_owned(),
            title: title.trim().to_owned(),
            body: truncate_chars(body.trim(), 1200),
        }
    }
}

/// Metadata and text input for scoring or updating an article inside [`LocalInterestModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleFeatureInput {
    pub item_id: String,
    pub source_id: Option<String>,
    pub platform: String,
    pub author: Option<String>,
    pub title: String,
    pub content: String,
}

impl ArticleFeatureInput {
    pub fn from_article_row(row: &ArticleRow) -> Self {
        Self {
            item_id: row.id.clone(),
            source_id: row.source_id.clone(),
            platform: row.platform.clone(),
            author: row.author.clone(),
            title: row.title.clone(),
            content: row.raw_text.clone(),
        }
    }

    fn cache_item(&self) -> EmbedCacheItem {
        EmbedCacheItem::article(&self.item_id, &self.title, &self.content)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct TrainingLabel {
    positive: bool,
    weight: f64,
    timestamp: Option<String>,
}

fn decay_factor(ts_rfc3339: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(raw) = ts_rfc3339.map(str::trim).filter(|s| !s.is_empty()) else {
        return 1.0;
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(raw) else {
        return 1.0;
    };
    let age_secs = (now - dt.with_timezone(&Utc)).num_seconds();
    if age_secs <= 0 {
        return 1.0;
    }
    let age_days = (age_secs as f64) / 86_400.0;
    0.5_f64.powf(age_days / DEFAULT_MODEL_HALF_LIFE_DAYS)
}

fn resolve_feedback_label(
    state: &FeedbackItemStateRow,
    weights: &FeedbackSignalWeights,
) -> Option<TrainingLabel> {
    let eff_ts = state
        .effective_at
        .as_deref()
        .or(Some(state.updated_at.as_str()))
        .map(str::to_owned);
    if let Some(vote) = state.vote_state.as_deref() {
        return match vote {
            "like" => Some(TrainingLabel {
                positive: true,
                weight: weights.like.max(0.0),
                timestamp: eff_ts,
            }),
            "bookmark" => Some(TrainingLabel {
                positive: true,
                weight: weights.favorite.max(0.0),
                timestamp: eff_ts,
            }),
            "disagree" => Some(TrainingLabel {
                positive: true,
                weight: weights.disagree.max(0.0),
                timestamp: eff_ts,
            }),
            "dislike" => Some(TrainingLabel {
                positive: false,
                weight: weights.dislike.max(0.0),
                timestamp: eff_ts,
            }),
            "not_interested" => Some(TrainingLabel {
                positive: false,
                weight: weights.not_interested.max(0.0),
                timestamp: eff_ts,
            }),
            _ => None,
        };
    }
    if state.bookmarked_in_app {
        return Some(TrainingLabel {
            positive: true,
            weight: weights.favorite.max(0.0),
            timestamp: eff_ts,
        });
    }
    if state.effective_read {
        return Some(TrainingLabel {
            positive: true,
            weight: weights.effective_read.max(0.0),
            timestamp: eff_ts,
        });
    }
    if state.clicked_at.is_some() || state.widget_clicked {
        let ts = state
            .clicked_at
            .as_deref()
            .or(Some(state.updated_at.as_str()))
            .map(str::to_owned);
        return Some(TrainingLabel {
            positive: true,
            weight: weights.click.max(0.0),
            timestamp: ts,
        });
    }
    None
}

fn apply_rocchio_delta(
    params: &mut ModelParams,
    embedding: &[f32],
    sign: f64,
    label: &TrainingLabel,
    decay: f64,
) {
    let delta = sign * label.weight * decay;
    if delta == 0.0 || is_zero_vec(embedding) {
        return;
    }
    let target = if label.positive {
        &mut params.rocchio_s_pos
    } else {
        &mut params.rocchio_s_neg
    };
    for (acc, &e) in target.iter_mut().zip(embedding.iter()) {
        *acc = (f64::from(*acc) + delta * f64::from(e)) as f32;
    }
}

fn apply_adagrad_step(params: &mut ModelParams, x: &[f32], y: f64, sample_weight: f64) {
    if sample_weight <= 0.0 {
        return;
    }
    let p = sigmoid(dot_f64(&params.adagrad_weights, x) + params.adagrad_bias);
    let err = sample_weight * (p - y);
    for i in 0..params.adagrad_weights.len() {
        let w = f64::from(params.adagrad_weights[i]);
        let g = err * f64::from(x[i]) + ADAGRAD_L2 * w;
        let gsq = f64::from(params.adagrad_grad_sq[i]) + g * g;
        params.adagrad_grad_sq[i] = gsq as f32;
        params.adagrad_weights[i] = (w - ADAGRAD_LR * g / (gsq.sqrt() + ADAGRAD_EPS)) as f32;
    }
    params.adagrad_bias_grad_sq += err * err;
    params.adagrad_bias -= ADAGRAD_LR * err / (params.adagrad_bias_grad_sq.sqrt() + ADAGRAD_EPS);
}

fn sherman_morrison_update_f64(a_inv: &mut [f64], e: &[f32], gamma: f64) {
    let dim = e.len();
    if gamma <= 0.0 || dim == 0 || is_zero_vec(e) || a_inv.len() != dim * dim {
        return;
    }
    let mut v = vec![0.0_f64; dim];
    for i in 0..dim {
        let row = &a_inv[i * dim..(i + 1) * dim];
        let mut sum = 0.0_f64;
        for (j, &ej) in e.iter().enumerate() {
            sum += row[j] * f64::from(ej);
        }
        v[i] = sum;
    }
    let quad: f64 = e
        .iter()
        .zip(v.iter())
        .map(|(&ei, &vi)| f64::from(ei) * vi)
        .sum();
    let denom = 1.0 + gamma * quad;
    if denom <= f64::EPSILON {
        return;
    }
    let scale = gamma / denom;
    for i in 0..dim {
        let vi = scale * v[i];
        if vi == 0.0 {
            continue;
        }
        for j in i..dim {
            let updated = a_inv[i * dim + j] - vi * v[j];
            a_inv[i * dim + j] = updated;
            a_inv[j * dim + i] = updated;
        }
    }
}

fn sherman_morrison_update_f32(a_inv: &mut [f32], e: &[f32], gamma: f64) {
    if gamma <= 0.0 || is_zero_vec(e) {
        return;
    }
    let mut mat: Vec<f64> = a_inv.iter().map(|&v| f64::from(v)).collect();
    sherman_morrison_update_f64(&mut mat, e, gamma);
    for (dst, src) in a_inv.iter_mut().zip(mat) {
        *dst = src as f32;
    }
}

fn extract_article_topics(row: &ArticleRow) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(raw) = row.features_json.as_deref()
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw)
        && let Some(arr) = val.get("topics").and_then(serde_json::Value::as_array)
    {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.push(s.to_ascii_lowercase());
            }
        }
    }
    if out.is_empty()
        && let Some(raw) = row.tags_json.as_deref()
        && let Ok(arr) = serde_json::from_str::<Vec<String>>(raw)
    {
        for s in arr {
            let t = s.trim();
            if !t.is_empty() {
                out.push(t.to_ascii_lowercase());
            }
        }
    }
    out
}

fn is_blocked_by_sets(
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

/// Summary returned by [`LocalInterestModel::full_retrain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalModelRetrainReport {
    pub effective_n: u64,
    pub positive_samples: usize,
    pub negative_samples: usize,
    pub bookmark_samples: usize,
    pub ignored_exposure_samples: usize,
    pub skipped_blocked_samples: usize,
    pub last_full_retrain_at: String,
}

/// Breakdown of local CPU interest and pure-uncertainty exploration scores for one candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalInterestScore {
    pub rocchio: f64,
    pub logistic: f64,
    pub blend_ratio: f64,
    pub local_interest: f64,
    pub explore: f64,
    pub effective_n: u64,
}

/// Interest direction node scored by [`LocalInterestModel`] for `P03` query planning.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredInterestNode {
    pub node_id: String,
    pub direction_id: String,
    pub name: String,
    pub description: String,
    pub score: LocalInterestScore,
}

fn stable_sparse_bucket(label: &str, value: &str) -> usize {
    let mut hasher = Sha256::new();
    hasher.update(label.as_bytes());
    hasher.update(b":");
    hasher.update(value.trim().to_ascii_lowercase().as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    (u64::from_le_bytes(bytes) as usize) % SPARSE_FEATURE_DIM
}

/// Builds the 64-dim deterministic hashed sparse feature vector `h` over `(source_id, platform, author)`.
/// Each of the `k` distinct active buckets receives `1 / sqrt(k)` (all zeros when `k == 0`).
pub fn build_sparse_features(
    source_id: Option<&str>,
    platform: &str,
    author: Option<&str>,
) -> [f32; SPARSE_FEATURE_DIM] {
    let mut active = HashSet::new();
    if let Some(src) = source_id.map(str::trim).filter(|s| !s.is_empty()) {
        active.insert(stable_sparse_bucket("source", src));
    }
    if !platform.trim().is_empty() {
        active.insert(stable_sparse_bucket("platform", platform));
    }
    if let Some(auth) = author.map(str::trim).filter(|s| !s.is_empty()) {
        active.insert(stable_sparse_bucket("author", auth));
    }
    let mut out = [0.0_f32; SPARSE_FEATURE_DIM];
    if !active.is_empty() {
        let val = 1.0_f32 / (active.len() as f32).sqrt();
        for idx in active {
            out[idx] = val;
        }
    }
    out
}

/// Builds the 320-dim AdaGrad feature vector `x = [e; h]`.
pub fn build_adagrad_features(
    embedding: &[f32],
    source_id: Option<&str>,
    platform: &str,
    author: Option<&str>,
) -> Vec<f32> {
    let h = build_sparse_features(source_id, platform, author);
    let mut out = Vec::with_capacity(embedding.len() + SPARSE_FEATURE_DIM);
    out.extend_from_slice(embedding);
    out.extend_from_slice(&h);
    out
}

fn dot_f64(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| f64::from(x) * f64::from(y))
        .sum()
}

fn sigmoid(z: f64) -> f64 {
    if z >= 0.0 {
        1.0 / (1.0 + (-z).exp())
    } else {
        let ez = z.exp();
        ez / (1.0 + ez)
    }
}

fn recompute_rocchio_prototype(s_pos: &[f32], s_neg: &[f32]) -> Vec<f32> {
    let mut proto: Vec<f32> = s_pos
        .iter()
        .zip(s_neg.iter())
        .map(|(&p, &n)| p - 0.5 * n)
        .collect();
    if is_zero_vec(&proto) {
        vec![0.0; s_pos.len()]
    } else {
        l2_normalize_in_place(&mut proto);
        proto
    }
}

fn linucb_explore_score(a_inv: &[f32], e: &[f32]) -> f64 {
    let dim = e.len();
    if dim == 0 || is_zero_vec(e) || a_inv.len() != dim * dim {
        return 0.0;
    }
    let mut quad = 0.0_f64;
    for (i, &ei) in e.iter().enumerate() {
        let eif = f64::from(ei);
        if eif == 0.0 {
            continue;
        }
        let row = &a_inv[i * dim..(i + 1) * dim];
        quad += eif * dot_f64(row, e);
    }
    quad.clamp(1e-12, 1.0).sqrt()
}

fn score_with_params(
    params: &ModelParams,
    embedding: &[f32],
    source_id: Option<&str>,
    platform: &str,
    author: Option<&str>,
) -> LocalInterestScore {
    let rocchio = if is_zero_vec(embedding) || is_zero_vec(&params.rocchio_prototype) {
        0.5
    } else {
        ((1.0 + dot_f64(embedding, &params.rocchio_prototype)) * 0.5).clamp(0.0, 1.0)
    };
    let x = build_adagrad_features(embedding, source_id, platform, author);
    let logistic = sigmoid(dot_f64(&params.adagrad_weights, &x) + params.adagrad_bias);
    let n = params.effective_n;
    let r = (n as f64) / ((n as f64) + ROCCHIO_LR_BLEND_K);
    let local_interest = ((1.0 - r) * rocchio + r * logistic).clamp(0.0, 1.0);
    let explore = linucb_explore_score(&params.linucb_a_inv, embedding);
    LocalInterestScore {
        rocchio,
        logistic,
        blend_ratio: r,
        local_interest,
        explore,
        effective_n: n,
    }
}

struct NodeDescriptor {
    node_id: String,
    direction_id: String,
    name: String,
    description: String,
    cache_item: EmbedCacheItem,
}

fn collect_interest_nodes(interests: &InterestsConfig) -> Vec<NodeDescriptor> {
    let mut out = Vec::new();
    for dir in &interests.directions {
        for node in &dir.nodes {
            let title = format!("{} {}", dir.name.trim(), node.name.trim());
            let body = format!("{} {}", node.description.trim(), dir.description.trim());
            out.push(NodeDescriptor {
                node_id: node.id.clone(),
                direction_id: dir.id.clone(),
                name: node.name.clone(),
                description: node.description.clone(),
                cache_item: EmbedCacheItem::interest_node(&node.id, &title, &body),
            });
        }
    }
    for node in &interests.custom_keywords {
        let title = format!("{} {}", CUSTOM_KEYWORDS_DIRECTION_NAME, node.name.trim());
        let body = node.description.trim().to_owned();
        out.push(NodeDescriptor {
            node_id: node.id.clone(),
            direction_id: crate::config::CUSTOM_KEYWORDS_DIRECTION_ID.to_owned(),
            name: node.name.clone(),
            description: node.description.clone(),
            cache_item: EmbedCacheItem::interest_node(&node.id, &title, &body),
        });
    }
    out
}

#[derive(Debug, Clone)]
struct ModelParams {
    rocchio_s_pos: Vec<f32>,
    rocchio_s_neg: Vec<f32>,
    rocchio_prototype: Vec<f32>,
    effective_n: u64,
    adagrad_weights: Vec<f32>,
    adagrad_bias: f64,
    adagrad_grad_sq: Vec<f32>,
    adagrad_bias_grad_sq: f64,
    linucb_a_inv: Vec<f32>,
    topic_penalties_json: String,
    last_full_retrain_at: Option<String>,
}

impl ModelParams {
    fn fresh(dim: usize) -> Self {
        let mut a_inv = vec![0.0_f32; dim * dim];
        for i in 0..dim {
            a_inv[i * dim + i] = 1.0;
        }
        Self {
            rocchio_s_pos: vec![0.0; dim],
            rocchio_s_neg: vec![0.0; dim],
            rocchio_prototype: vec![0.0; dim],
            effective_n: 0,
            adagrad_weights: vec![0.0; dim + SPARSE_FEATURE_DIM],
            adagrad_bias: 0.0,
            adagrad_grad_sq: vec![0.0; dim + SPARSE_FEATURE_DIM],
            adagrad_bias_grad_sq: 0.0,
            linucb_a_inv: a_inv,
            topic_penalties_json: "{}".to_owned(),
            last_full_retrain_at: None,
        }
    }

    fn from_row(row: LocalModelStateRow, dim: usize) -> Result<Self> {
        let total = dim + SPARSE_FEATURE_DIM;
        if row.dim != dim
            || row.sparse_dim != SPARSE_FEATURE_DIM
            || row.rocchio_s_pos.len() != dim
            || row.rocchio_s_neg.len() != dim
            || row.rocchio_prototype.len() != dim
            || row.adagrad_weights.len() != total
            || row.adagrad_grad_sq.len() != total
            || row.linucb_a_inv.len() != dim * dim
        {
            return Err(CoreError::Internal(format!(
                "persisted local_model_state dimension mismatch (expected dim={dim}, sparse={SPARSE_FEATURE_DIM})"
            )));
        }
        Ok(Self {
            rocchio_s_pos: row.rocchio_s_pos,
            rocchio_s_neg: row.rocchio_s_neg,
            rocchio_prototype: row.rocchio_prototype,
            effective_n: row.effective_n,
            adagrad_weights: row.adagrad_weights,
            adagrad_bias: row.adagrad_bias,
            adagrad_grad_sq: row.adagrad_grad_sq,
            adagrad_bias_grad_sq: row.adagrad_bias_grad_sq,
            linucb_a_inv: row.linucb_a_inv,
            topic_penalties_json: row.topic_penalties_json,
            last_full_retrain_at: row.last_full_retrain_at,
        })
    }

    fn to_row(&self, dim: usize) -> LocalModelStateRow {
        LocalModelStateRow {
            dim,
            sparse_dim: SPARSE_FEATURE_DIM,
            rocchio_s_pos: self.rocchio_s_pos.clone(),
            rocchio_s_neg: self.rocchio_s_neg.clone(),
            rocchio_prototype: self.rocchio_prototype.clone(),
            effective_n: self.effective_n,
            adagrad_weights: self.adagrad_weights.clone(),
            adagrad_bias: self.adagrad_bias,
            adagrad_grad_sq: self.adagrad_grad_sq.clone(),
            adagrad_bias_grad_sq: self.adagrad_bias_grad_sq,
            linucb_a_inv: self.linucb_a_inv.clone(),
            topic_penalties_json: self.topic_penalties_json.clone(),
            last_full_retrain_at: self.last_full_retrain_at.clone(),
            updated_at: Utc::now().to_rfc3339(),
        }
    }
}

/// Encodes `(title, body)` pairs using the shared `TITLE_POOL_WEIGHT` blend without caching.
pub(crate) fn encode_title_body_pairs(
    encoder: &dyn TextEncoder,
    pairs: &[(&str, &str)],
) -> Vec<Vec<f32>> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let dim = encoder.dim();
    let mut title_indices = Vec::new();
    let mut title_texts = Vec::new();
    let mut body_indices = Vec::new();
    let mut body_texts = Vec::new();

    for (i, (title, body)) in pairs.iter().enumerate() {
        let t = title.trim();
        if !t.is_empty() {
            title_indices.push(i);
            title_texts.push(t.to_owned());
        }
        let b = body.trim();
        if !b.is_empty() {
            body_indices.push(i);
            body_texts.push(b.to_owned());
        }
    }

    let mut title_vecs = encoder.encode_batch(&title_texts);
    for v in &mut title_vecs {
        l2_normalize_in_place(v);
    }
    let mut body_vecs = encoder.encode_batch(&body_texts);
    for v in &mut body_vecs {
        l2_normalize_in_place(v);
    }

    let mut titles_by_idx: Vec<Option<Vec<f32>>> = vec![None; pairs.len()];
    for (idx, vec) in title_indices.into_iter().zip(title_vecs) {
        titles_by_idx[idx] = Some(vec);
    }
    let mut bodies_by_idx: Vec<Option<Vec<f32>>> = vec![None; pairs.len()];
    for (idx, vec) in body_indices.into_iter().zip(body_vecs) {
        bodies_by_idx[idx] = Some(vec);
    }

    let mut out = Vec::with_capacity(pairs.len());
    for i in 0..pairs.len() {
        let combined = match (&titles_by_idx[i], &bodies_by_idx[i]) {
            (Some(vt), Some(vb)) => {
                blend_vectors(vt, TITLE_POOL_WEIGHT, vb, 1.0 - TITLE_POOL_WEIGHT)
            }
            (Some(vt), None) => vt.clone(),
            (None, Some(vb)) => vb.clone(),
            (None, None) => vec![0.0; dim],
        };
        out.push(combined);
    }
    out
}

/// Encodes `(title, body)` pairs using the single canonical hash and SQLite `text_embeddings`
/// cache, invoking `encoder` only for cache misses.
pub(crate) fn embed_title_body_cached(
    encoder: &dyn TextEncoder,
    db: &Database,
    items: &[EmbedCacheItem],
) -> Result<Vec<Vec<f32>>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let dim = encoder.dim();
    let model_id = encoder.model_id();
    let hashes: Vec<String> = items
        .iter()
        .map(|it| canonical_embedding_hash(&it.tag, &it.title, &it.body))
        .collect();

    let mut unique_keys = Vec::new();
    let mut seen = HashSet::new();
    for it in items {
        if seen.insert(it.key.clone()) {
            unique_keys.push(it.key.clone());
        }
    }
    let cached = db.get_embeddings_batch(model_id, &unique_keys)?;

    let mut results: Vec<Option<Vec<f32>>> = vec![None; items.len()];
    let mut miss_positions: Vec<usize> = Vec::new();
    let mut miss_pairs: Vec<(&str, &str)> = Vec::new();
    let mut miss_pair_to_pos: HashMap<(&str, &str), usize> = HashMap::new();

    for (idx, (item, hash)) in items.iter().zip(hashes.iter()).enumerate() {
        if let Some((cached_hash, vec)) = cached.get(&item.key)
            && cached_hash == hash
            && vec.len() == dim
        {
            results[idx] = Some(vec.clone());
            continue;
        }
        if miss_pair_to_pos.contains_key(&(item.key.as_str(), hash.as_str())) {
            continue;
        }
        miss_pair_to_pos.insert((item.key.as_str(), hash.as_str()), miss_positions.len());
        miss_positions.push(idx);
        miss_pairs.push((item.title.as_str(), item.body.as_str()));
    }

    if !miss_pairs.is_empty() {
        let encoded = encode_title_body_pairs(encoder, &miss_pairs);
        let mut to_upsert = Vec::with_capacity(encoded.len());
        let mut computed: HashMap<(&str, &str), Vec<f32>> = HashMap::with_capacity(encoded.len());
        for (&orig_idx, vec) in miss_positions.iter().zip(encoded) {
            let item = &items[orig_idx];
            let hash = &hashes[orig_idx];
            to_upsert.push((item.key.clone(), hash.clone(), vec.clone()));
            computed.insert((item.key.as_str(), hash.as_str()), vec);
        }
        db.upsert_embeddings_batch(model_id, &to_upsert)?;

        for (idx, (item, hash)) in items.iter().zip(hashes.iter()).enumerate() {
            if results[idx].is_none()
                && let Some(vec) = computed.get(&(item.key.as_str(), hash.as_str()))
            {
                results[idx] = Some(vec.clone());
            }
        }
    }

    Ok(results
        .into_iter()
        .map(|opt| opt.unwrap_or_else(|| vec![0.0; dim]))
        .collect())
}

/// Resident local interest model combining a single `TextEncoder` seam, canonical SQLite embedding
/// cache, Rocchio prototype, AdaGrad logistic regression, and LinUCB exploration.
#[derive(Clone)]
pub struct LocalInterestModel {
    encoder: Arc<dyn TextEncoder>,
    params: Arc<RwLock<ModelParams>>,
}

impl LocalInterestModel {
    pub fn with_encoder(encoder: Arc<dyn TextEncoder>, db: &Database) -> Result<Self> {
        let dim = encoder.dim();
        if dim != INTEREST_EMBED_DIM {
            return Err(CoreError::Config(format!(
                "LocalInterestModel requires {INTEREST_EMBED_DIM}-dim encoder, got {dim}"
            )));
        }
        let params = match db.load_local_model_state()? {
            Some(row) => ModelParams::from_row(row, dim)?,
            None => ModelParams::fresh(dim),
        };
        Ok(Self {
            encoder,
            params: Arc::new(RwLock::new(params)),
        })
    }

    pub fn load_bundled(
        db: &Database,
        resource_dir: Option<&Path>,
        data_dir: Option<&Path>,
    ) -> Result<Self> {
        let adapter = Arc::new(BlinkTextEncoder::load_bundled(resource_dir, data_dir)?);
        Self::with_encoder(adapter, db)
    }

    pub fn model_id(&self) -> &str {
        self.encoder.model_id()
    }

    pub fn dim(&self) -> usize {
        self.encoder.dim()
    }

    pub fn encoder(&self) -> Arc<dyn TextEncoder> {
        Arc::clone(&self.encoder)
    }

    fn encode_title_body_pairs(&self, pairs: &[(&str, &str)]) -> Vec<Vec<f32>> {
        encode_title_body_pairs(self.encoder.as_ref(), pairs)
    }

    /// Encodes `(title, body)` pairs using the single canonical hash and SQLite `text_embeddings`
    /// cache, invoking the underlying [`TextEncoder`] only for cache misses.
    pub fn embed_title_body_cached(
        &self,
        db: &Database,
        items: &[EmbedCacheItem],
    ) -> Result<Vec<Vec<f32>>> {
        embed_title_body_cached(self.encoder.as_ref(), db, items)
    }

    /// Computes the non-decaying cold-start prior `S_0` as the normalized mean of interest
    /// direction nodes and active personal documents (`corpus_docs`), excluding external bookmarks.
    fn compute_prior_s0(&self, db: &Database, interests: &InterestsConfig) -> Result<Vec<f32>> {
        let nodes = collect_interest_nodes(interests);
        let docs = db.list_corpus_docs(Some("active"))?;
        let mut cache_items = Vec::with_capacity(nodes.len() + docs.len());
        for node in &nodes {
            cache_items.push(node.cache_item.clone());
        }
        for doc in &docs {
            cache_items.push(EmbedCacheItem::corpus_doc(
                &doc.id,
                &doc.title,
                &doc.extracted_text,
            ));
        }
        if cache_items.is_empty() {
            return Ok(vec![0.0; self.dim()]);
        }
        let vecs = self.embed_title_body_cached(db, &cache_items)?;
        let refs: Vec<&[f32]> = vecs.iter().map(Vec::as_slice).collect();
        Ok(mean_normalized_vec(&refs).unwrap_or_else(|| vec![0.0; self.dim()]))
    }

    fn persist_state_preserving_topic_penalties(
        &self,
        db: &Database,
        state: &mut ModelParams,
    ) -> Result<()> {
        if let Some(existing) = db.load_local_model_state()? {
            state.topic_penalties_json = existing.topic_penalties_json;
        }
        db.save_local_model_state(&state.to_row(self.dim()))
    }

    /// Initializes and persists a fresh local model anchored at the cold-start prior `S_0`.
    pub fn bootstrap_prior(
        &self,
        db: &Database,
        interests: &InterestsConfig,
    ) -> Result<LocalModelStateRow> {
        let dim = self.dim();
        let s0 = self.compute_prior_s0(db, interests)?;
        let effective_n = db.count_effective_interactions_since(None)?;
        let mut guard = self.params.write().unwrap_or_else(|p| p.into_inner());
        let mut next = ModelParams::fresh(dim);
        next.topic_penalties_json = guard.topic_penalties_json.clone();
        next.last_full_retrain_at = guard.last_full_retrain_at.clone();
        next.rocchio_s_pos = s0;
        next.rocchio_prototype = recompute_rocchio_prototype(&next.rocchio_s_pos, &next.rocchio_s_neg);
        next.effective_n = effective_n;
        self.persist_state_preserving_topic_penalties(db, &mut next)?;
        let row = next.to_row(dim);
        *guard = next;
        Ok(row)
    }

    /// Scores a pre-computed 256-dim unit embedding and optional metadata attributes.
    pub fn score_embedding(
        &self,
        embedding: &[f32],
        source_id: Option<&str>,
        platform: &str,
        author: Option<&str>,
    ) -> LocalInterestScore {
        let guard = self.params.read().unwrap_or_else(|p| p.into_inner());
        score_with_params(&guard, embedding, source_id, platform, author)
    }

    /// Scores arbitrary `(title, description)` text with zero sparse metadata features (`h = 0`).
    pub fn score_text(&self, title: &str, description: &str) -> LocalInterestScore {
        let vecs = self.encode_title_body_pairs(&[(title, description)]);
        let emb = vecs.into_iter().next().unwrap_or_else(|| vec![0.0; self.dim()]);
        self.score_embedding(&emb, None, "", None)
    }

    /// Scores an article using its cached 256-dim embedding and metadata features.
    pub fn score_article(
        &self,
        db: &Database,
        article: &ArticleFeatureInput,
    ) -> Result<(LocalInterestScore, Vec<f32>)> {
        let mut vecs = self.embed_title_body_cached(db, &[article.cache_item()])?;
        let emb = vecs.pop().unwrap_or_else(|| vec![0.0; self.dim()]);
        let score = self.score_embedding(
            &emb,
            article.source_id.as_deref(),
            &article.platform,
            article.author.as_deref(),
        );
        Ok((score, emb))
    }

    /// Hard-filters items whose `source_id` matches any persisted `"source"` block rule.
    pub fn filter_blocked_sources<T>(
        &self,
        db: &Database,
        items: Vec<T>,
        source_id_of: impl Fn(&T) -> Option<&str>,
    ) -> Result<Vec<T>> {
        let (blocked, _) = db.load_effective_block_sets()?;
        if blocked.is_empty() {
            return Ok(items);
        }
        Ok(items
            .into_iter()
            .filter(|item| {
                source_id_of(item)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none_or(|s| !blocked.contains(s))
            })
            .collect())
    }

    /// Applies a single intra-day feedback transition incrementally:
    /// - Rocchio subtracts the article's old terminal contribution before adding the new one.
    /// - AdaGrad performs one gradient step when the terminal label changes.
    /// - LinUCB `A^{-1}` updates via Sherman-Morrison strictly once per article.
    /// - Blocked articles are ignored as training samples.
    pub fn apply_feedback_transition(
        &self,
        db: &Database,
        transition: &FeedbackTransitionResult,
        article: &ArticleFeatureInput,
        weights: &FeedbackSignalWeights,
        now: DateTime<Utc>,
    ) -> Result<LocalInterestScore> {
        let emb = self
            .embed_title_body_cached(db, &[article.cache_item()])?
            .into_iter()
            .next()
            .unwrap_or_else(|| vec![0.0; self.dim()]);
        let (blocked_sources, blocked_topics) = db.load_effective_block_sets()?;
        let article_topics = db
            .get_article(&article.item_id)?
            .map(|row| extract_article_topics(&row))
            .unwrap_or_default();
        if is_blocked_by_sets(
            article.source_id.as_deref(),
            &article_topics,
            &blocked_sources,
            &blocked_topics,
        ) {
            return Ok(self.score_embedding(
                &emb,
                article.source_id.as_deref(),
                &article.platform,
                article.author.as_deref(),
            ));
        }

        let old_label = transition
            .previous
            .as_ref()
            .and_then(|s| resolve_feedback_label(s, weights));
        let new_label = resolve_feedback_label(&transition.current, weights);
        let label_changed = match (&old_label, &new_label) {
            (None, None) => false,
            (Some(a), Some(b)) => {
                a.positive != b.positive || (a.weight - b.weight).abs() > 1e-9
            }
            _ => true,
        };
        let effective_n = db.count_effective_interactions_since(None)?;

        if !label_changed {
            let mut guard = self.params.write().unwrap_or_else(|p| p.into_inner());
            if guard.effective_n != effective_n {
                guard.effective_n = effective_n;
                self.persist_state_preserving_topic_penalties(db, &mut guard)?;
            }
            return Ok(score_with_params(
                &guard,
                &emb,
                article.source_id.as_deref(),
                &article.platform,
                article.author.as_deref(),
            ));
        }

        let should_update_linucb = transition.first_linucb_eligible
            && new_label.is_some()
            && db.mark_feedback_linucb_updated(&transition.current.item_id)?;
        let x = build_adagrad_features(
            &emb,
            article.source_id.as_deref(),
            &article.platform,
            article.author.as_deref(),
        );

        let mut guard = self.params.write().unwrap_or_else(|p| p.into_inner());
        if let Some(old) = &old_label {
            let d_old = decay_factor(old.timestamp.as_deref(), now);
            apply_rocchio_delta(&mut guard, &emb, -1.0, old, d_old);
        }
        if let Some(new) = &new_label {
            let d_new = decay_factor(new.timestamp.as_deref(), now);
            apply_rocchio_delta(&mut guard, &emb, 1.0, new, d_new);
            let y = if new.positive { 1.0 } else { 0.0 };
            apply_adagrad_step(&mut guard, &x, y, new.weight * d_new);
            if should_update_linucb {
                sherman_morrison_update_f32(&mut guard.linucb_a_inv, &emb, new.weight);
            }
        }
        guard.rocchio_prototype =
            recompute_rocchio_prototype(&guard.rocchio_s_pos, &guard.rocchio_s_neg);
        guard.effective_n = effective_n;
        self.persist_state_preserving_topic_penalties(db, &mut guard)?;
        Ok(score_with_params(
            &guard,
            &emb,
            article.source_id.as_deref(),
            &article.platform,
            article.author.as_deref(),
        ))
    }

    /// Injects a single external bookmark (`is_bookmark = 1`) as a strong positive sample without
    /// incrementing `effective_n`, updating Rocchio, AdaGrad, and LinUCB strictly once per item.
    pub fn apply_external_bookmark(
        &self,
        db: &Database,
        article: &ArticleFeatureInput,
        weights: &FeedbackSignalWeights,
        fetched_at_rfc3339: &str,
        now: DateTime<Utc>,
    ) -> Result<LocalInterestScore> {
        let emb = self
            .embed_title_body_cached(db, &[article.cache_item()])?
            .into_iter()
            .next()
            .unwrap_or_else(|| vec![0.0; self.dim()]);
        let (blocked_sources, blocked_topics) = db.load_effective_block_sets()?;
        let article_topics = db
            .get_article(&article.item_id)?
            .map(|row| extract_article_topics(&row))
            .unwrap_or_default();
        if is_blocked_by_sets(
            article.source_id.as_deref(),
            &article_topics,
            &blocked_sources,
            &blocked_topics,
        ) {
            return Ok(self.score_embedding(
                &emb,
                article.source_id.as_deref(),
                &article.platform,
                article.author.as_deref(),
            ));
        }

        if db.get_feedback_item_state(&article.item_id)?.is_none() {
            let _ = db.apply_feedback_event(
                &article.item_id,
                FeedbackSignal::ExternalBookmark,
                None,
                None,
                fetched_at_rfc3339,
            )?;
        }
        let first_time = db.mark_feedback_linucb_updated(&article.item_id)?;
        if !first_time {
            return Ok(self.score_embedding(
                &emb,
                article.source_id.as_deref(),
                &article.platform,
                article.author.as_deref(),
            ));
        }

        let label = TrainingLabel {
            positive: true,
            weight: weights.external_bookmark.max(0.0),
            timestamp: Some(fetched_at_rfc3339.to_owned()),
        };
        let d = decay_factor(Some(fetched_at_rfc3339), now);
        let x = build_adagrad_features(
            &emb,
            article.source_id.as_deref(),
            &article.platform,
            article.author.as_deref(),
        );
        let mut guard = self.params.write().unwrap_or_else(|p| p.into_inner());
        apply_rocchio_delta(&mut guard, &emb, 1.0, &label, d);
        apply_adagrad_step(&mut guard, &x, 1.0, label.weight * d);
        sherman_morrison_update_f32(&mut guard.linucb_a_inv, &emb, label.weight * d);
        guard.rocchio_prototype =
            recompute_rocchio_prototype(&guard.rocchio_s_pos, &guard.rocchio_s_neg);
        self.persist_state_preserving_topic_penalties(db, &mut guard)?;
        Ok(score_with_params(
            &guard,
            &emb,
            article.source_id.as_deref(),
            &article.platform,
            article.author.as_deref(),
        ))
    }

    /// Rebuilds Rocchio (`S_0`, `S+`, `S-`, `p`), 320-dim AdaGrad LR, and 256-dim LinUCB `A^{-1}`
    /// from scratch with 30-day exponential decay over:
    /// - non-bookmark merged feedback terminal states
    /// - non-bookmark exposures older than 48h with no click/read/vote (`y = 0, w = ignored_impression`)
    /// - all `is_bookmark = 1` external bookmarks (`y = 1, w = external_bookmark`, decayed from `fetched_at`)
    /// excluding any article blocked by source or topic rules.
    pub fn full_retrain(
        &self,
        db: &Database,
        interests: &InterestsConfig,
        weights: &FeedbackSignalWeights,
        now: DateTime<Utc>,
    ) -> Result<LocalModelRetrainReport> {
        struct RetrainSample {
            input: ArticleFeatureInput,
            label: TrainingLabel,
            is_bookmark: bool,
            is_ignored_exposure: bool,
        }

        let dim = self.dim();
        let s0 = self.compute_prior_s0(db, interests)?;
        let (blocked_sources, blocked_topics) = db.load_effective_block_sets()?;
        let cutoff = (now - Duration::hours(UNCLICKED_EXPOSURE_HOURS)).to_rfc3339();

        let mut seen_ids = HashSet::new();
        let mut samples = Vec::new();
        let mut skipped_blocked_samples = 0usize;

        for state in db.list_training_feedback_states()? {
            let Some(label) = resolve_feedback_label(&state, weights) else {
                continue;
            };
            if !seen_ids.insert(state.item_id.clone()) {
                continue;
            }
            let Some(article) = db.get_article(&state.item_id)? else {
                continue;
            };
            let topics = extract_article_topics(&article);
            if is_blocked_by_sets(
                article.source_id.as_deref(),
                &topics,
                &blocked_sources,
                &blocked_topics,
            ) {
                skipped_blocked_samples += 1;
                continue;
            }
            samples.push(RetrainSample {
                input: ArticleFeatureInput::from_article_row(&article),
                label,
                is_bookmark: false,
                is_ignored_exposure: false,
            });
        }

        for state in db.list_unclicked_exposed_before(&cutoff)? {
            if !seen_ids.insert(state.item_id.clone()) {
                continue;
            }
            let Some(article) = db.get_article(&state.item_id)? else {
                continue;
            };
            let topics = extract_article_topics(&article);
            if is_blocked_by_sets(
                article.source_id.as_deref(),
                &topics,
                &blocked_sources,
                &blocked_topics,
            ) {
                skipped_blocked_samples += 1;
                continue;
            }
            samples.push(RetrainSample {
                input: ArticleFeatureInput::from_article_row(&article),
                label: TrainingLabel {
                    positive: false,
                    weight: weights.ignored_impression.max(0.0),
                    timestamp: state.exposed_at.or(Some(state.updated_at)),
                },
                is_bookmark: false,
                is_ignored_exposure: true,
            });
        }

        for bm in db.list_bookmark_tree(None)? {
            if !seen_ids.insert(bm.id.clone()) {
                continue;
            }
            let Some(article) = db.get_article(&bm.id)? else {
                continue;
            };
            let topics = extract_article_topics(&article);
            if is_blocked_by_sets(
                article.source_id.as_deref(),
                &topics,
                &blocked_sources,
                &blocked_topics,
            ) {
                skipped_blocked_samples += 1;
                continue;
            }
            samples.push(RetrainSample {
                input: ArticleFeatureInput::from_article_row(&article),
                label: TrainingLabel {
                    positive: true,
                    weight: weights.external_bookmark.max(0.0),
                    timestamp: Some(article.fetched_at),
                },
                is_bookmark: true,
                is_ignored_exposure: false,
            });
        }

        samples.sort_by(|a, b| a.input.item_id.cmp(&b.input.item_id));

        let cache_items: Vec<EmbedCacheItem> =
            samples.iter().map(|s| s.input.cache_item()).collect();
        let embeddings = self.embed_title_body_cached(db, &cache_items)?;

        let mut next = ModelParams::fresh(dim);
        next.rocchio_s_pos = s0;
        let mut a_inv_f64 = vec![0.0_f64; dim * dim];
        for i in 0..dim {
            a_inv_f64[i * dim + i] = 1.0;
        }

        let mut positive_samples = 0usize;
        let mut negative_samples = 0usize;
        let mut bookmark_samples = 0usize;
        let mut ignored_exposure_samples = 0usize;
        let mut adagrad_data: Vec<(Vec<f32>, f64, f64)> = Vec::with_capacity(samples.len());

        for (sample, emb) in samples.into_iter().zip(embeddings) {
            let d = decay_factor(sample.label.timestamp.as_deref(), now);
            let eff_w = sample.label.weight * d;
            if sample.label.positive {
                positive_samples += 1;
            } else {
                negative_samples += 1;
            }
            if sample.is_bookmark {
                bookmark_samples += 1;
            }
            if sample.is_ignored_exposure {
                ignored_exposure_samples += 1;
            }
            apply_rocchio_delta(&mut next, &emb, 1.0, &sample.label, d);
            sherman_morrison_update_f64(&mut a_inv_f64, &emb, eff_w);
            let x = build_adagrad_features(
                &emb,
                sample.input.source_id.as_deref(),
                &sample.input.platform,
                sample.input.author.as_deref(),
            );
            let y = if sample.label.positive { 1.0 } else { 0.0 };
            adagrad_data.push((x, y, eff_w));
        }

        for _ in 0..ADAGRAD_RETRAIN_EPOCHS {
            for (x, y, eff_w) in &adagrad_data {
                apply_adagrad_step(&mut next, x, *y, *eff_w);
            }
        }

        next.linucb_a_inv = a_inv_f64.into_iter().map(|v| v as f32).collect();
        next.rocchio_prototype =
            recompute_rocchio_prototype(&next.rocchio_s_pos, &next.rocchio_s_neg);
        next.effective_n = db.count_effective_interactions_since(None)?;
        let retrain_at = now.to_rfc3339();
        next.last_full_retrain_at = Some(retrain_at.clone());

        let mut guard = self.params.write().unwrap_or_else(|p| p.into_inner());
        next.topic_penalties_json = guard.topic_penalties_json.clone();
        self.persist_state_preserving_topic_penalties(db, &mut next)?;
        *guard = next;

        Ok(LocalModelRetrainReport {
            effective_n: guard.effective_n,
            positive_samples,
            negative_samples,
            bookmark_samples,
            ignored_exposure_samples,
            skipped_blocked_samples,
            last_full_retrain_at: retrain_at,
        })
    }

    /// Scores all interest direction nodes and custom keywords by `local_interest` descending
    /// (ignoring retired `node.weight` fields), for dynamic `P03` query planning.
    pub fn rank_interest_nodes(
        &self,
        db: &Database,
        interests: &InterestsConfig,
    ) -> Result<Vec<ScoredInterestNode>> {
        let nodes = collect_interest_nodes(interests);
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        let cache_items: Vec<EmbedCacheItem> = nodes.iter().map(|n| n.cache_item.clone()).collect();
        let vecs = self.embed_title_body_cached(db, &cache_items)?;
        let guard = self.params.read().unwrap_or_else(|p| p.into_inner());
        let mut scored: Vec<ScoredInterestNode> = nodes
            .into_iter()
            .zip(vecs)
            .map(|(node, vec)| ScoredInterestNode {
                score: score_with_params(&guard, &vec, None, "", None),
                node_id: node.node_id,
                direction_id: node.direction_id,
                name: node.name,
                description: node.description,
            })
            .collect();
        scored.sort_by(|a, b| {
            b.score
                .local_interest
                .total_cmp(&a.score.local_interest)
                .then_with(|| a.node_id.cmp(&b.node_id))
        });
        Ok(scored)
    }
}
