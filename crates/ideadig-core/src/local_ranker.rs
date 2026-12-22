//! Local CPU hybrid recommendation & semantic ranking engine combining:
//! 1. Bilingual in-memory multi-field BM25F (`jieba-rs` + English normalization) with
//!    user-asset query expansion (`corpus_docs` + positive feedback items)
//! 2. Bundled `blink-multilingual-64M-int8` static embeddings via `model2vec-rs`
//!    (title-weighted pooling, SQLite vector cache, cross-lingual matching)
//! 3. Per-direction Rocchio positive/negative feedback prototypes & online node EMA
//! 4. Pure-CPU `info_gain` (Wiki + recent-7d novelty + lexical density) and
//!    `novel_topic_signal` (profile-aligned adjacent gaps)

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{Duration, Utc};
use jieba_rs::Jieba;
use model2vec_rs::model::StaticModel;
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::config::{
    CUSTOM_KEYWORDS_DIRECTION_ID, CUSTOM_KEYWORDS_DIRECTION_NAME, InterestsConfig, ProfileConfig,
};
use crate::db::Database;
use crate::error::{CoreError, Result};
use crate::jev::JevEvaluation;
use crate::ranking::cosine_similarity;
use crate::wiki::WikiStore;

/// Canonical bundled model name.
pub const BUNDLED_MODEL_NAME: &str = "blink-multilingual-64M-int8";

/// Relative resource path inside packaged desktop bundles (`resource_dir/<subpath>`).
pub const BUNDLED_MODEL_RESOURCE_SUBPATH: &str = "models/blink-multilingual-64M-int8";

/// Default maximum non-bookmark daily items promoted past local CPU ranking into hydration + P06.
pub const DEFAULT_DAILY_TOP_N: usize = 40;

const EMBED_BODY_MAX_CHARS: usize = 500;
const CORPUS_BODY_MAX_CHARS: usize = 1200;
const BM25_BODY_MAX_CHARS: usize = 800;
const ACTIVE_SEARCH_DEDUP_EMBED_COS_THRESHOLD: f64 = 0.88;
const RECENT_NOVELTY_DAYS: i64 = 7;
const MAX_CACHED_CORPUS_DOCS: usize = 200;
const MAX_FEEDBACK_ITEMS: usize = 300;
const MAX_RECENT_ITEMS: usize = 300;
const MAX_WIKI_PAGES: usize = 200;

static JIEBA: OnceLock<Jieba> = OnceLock::new();
static MODEL_CACHE: OnceLock<Mutex<HashMap<PathBuf, StaticModel>>> = OnceLock::new();

fn jieba() -> &'static Jieba {
    JIEBA.get_or_init(Jieba::new)
}

/// Checks whether `dir` contains the 3 required Model2Vec files.
pub fn is_valid_model_dir(dir: &Path) -> bool {
    dir.join("model.safetensors").is_file()
        && dir.join("tokenizer.json").is_file()
        && dir.join("config.json").is_file()
}

/// Resolves the bundled `blink-multilingual-64M-int8` directory across:
/// 1. `IDEADIG_EMBEDDING_MODEL_DIR` env override
/// 2. Explicit Tauri `resource_dir` (`models/blink-multilingual-64M-int8`)
/// 3. Packaged executable relative paths (macOS `../Resources/...`, Windows `models/...`)
/// 4. `<data_dir>/models/blink-multilingual-64M-int8`
/// 5. Dev workspace `data/blink-multilingual-64M-int8`
pub fn resolve_bundled_model_dir(
    resource_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("IDEADIG_EMBEDDING_MODEL_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if is_valid_model_dir(&p) {
                return Some(p);
            }
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(res) = resource_dir {
        candidates.push(res.join(BUNDLED_MODEL_RESOURCE_SUBPATH));
        candidates.push(res.join(BUNDLED_MODEL_NAME));
        candidates.push(res.join("data").join(BUNDLED_MODEL_NAME));
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        // macOS .app/Contents/MacOS/<bin> -> ../Resources/models/...
        candidates.push(
            exe_dir
                .join("..")
                .join("Resources")
                .join(BUNDLED_MODEL_RESOURCE_SUBPATH),
        );
        candidates.push(exe_dir.join(BUNDLED_MODEL_RESOURCE_SUBPATH));
        candidates.push(exe_dir.join("resources").join(BUNDLED_MODEL_RESOURCE_SUBPATH));
        for anc in exe_dir.ancestors().take(6) {
            candidates.push(anc.join("data").join(BUNDLED_MODEL_NAME));
        }
    }

    if let Some(dd) = data_dir {
        candidates.push(dd.join(BUNDLED_MODEL_RESOURCE_SUBPATH));
        candidates.push(dd.join("models").join(BUNDLED_MODEL_NAME));
    }

    // Compile-time workspace root fallback (`crates/ideadig-core` -> workspace root).
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for anc in manifest_dir.ancestors().take(4) {
        candidates.push(anc.join("data").join(BUNDLED_MODEL_NAME));
    }

    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(5) {
            candidates.push(anc.join("data").join(BUNDLED_MODEL_NAME));
        }
    }

    for cand in candidates {
        if is_valid_model_dir(&cand) {
            return Some(cand.canonicalize().unwrap_or(cand));
        }
    }
    None
}

/// Process-cached local static embedder backed by `model2vec-rs` (`StaticModel`).
#[derive(Clone)]
pub struct LocalEmbedder {
    model: StaticModel,
    model_dir: PathBuf,
    model_id: String,
    dim: usize,
}

impl LocalEmbedder {
    /// Loads (or retrieves from the process-wide cache) the Model2Vec model at `model_dir`.
    pub fn load(model_dir: &Path) -> Result<Self> {
        if !is_valid_model_dir(model_dir) {
            return Err(CoreError::Config(format!(
                "local embedding model files missing in {} (expected config.json, tokenizer.json, model.safetensors)",
                model_dir.display()
            )));
        }
        let canonical = model_dir
            .canonicalize()
            .unwrap_or_else(|_| model_dir.to_path_buf());
        let cache = MODEL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let model = {
            let guard = cache.lock().unwrap_or_else(|p| p.into_inner());
            guard.get(&canonical).cloned()
        };
        let model = match model {
            Some(m) => m,
            None => {
                let loaded = StaticModel::from_pretrained(&canonical, None, Some(true), None)
                    .map_err(|e| {
                        CoreError::Config(format!(
                            "failed to load model2vec model from {}: {e}",
                            canonical.display()
                        ))
                    })?;
                let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
                guard
                    .entry(canonical.clone())
                    .or_insert_with(|| loaded.clone());
                loaded
            }
        };

        let dim = model.dim();
        let model_id = canonical
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(BUNDLED_MODEL_NAME)
            .to_owned();

        Ok(Self {
            model,
            model_dir: canonical,
            model_id,
            dim,
        })
    }

    /// Resolves and loads the bundled `blink-multilingual-64M-int8` model.
    pub fn load_bundled(resource_dir: Option<&Path>, data_dir: Option<&Path>) -> Result<Self> {
        let dir = resolve_bundled_model_dir(resource_dir, data_dir).ok_or_else(|| {
            CoreError::Config(format!(
                "未找到内置语义模型 {BUNDLED_MODEL_NAME}（请确认 data/{BUNDLED_MODEL_NAME} 或应用资源目录包含 config.json / tokenizer.json / model.safetensors）"
            ))
        })?;
        Self::load(&dir)
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Encodes a single text into an L2-normalized vector.
    pub fn embed_single(&self, text: &str) -> Vec<f32> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return vec![0.0; self.dim];
        }
        let mut v = self.model.encode_single(trimmed);
        l2_normalize_in_place(&mut v);
        v
    }

    /// Batch-encodes strings in parallel via `model2vec-rs` + Rayon into L2-normalized vectors.
    pub fn embed_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        if texts.is_empty() {
            return Vec::new();
        }
        let mut out = self.model.encode(texts);
        for v in &mut out {
            l2_normalize_in_place(v);
        }
        out
    }

    /// Encodes `(title, body)` pairs using weighted pooling (`title_weight * v_title + (1 - w) * v_body`),
    /// preventing long RSS body text from diluting concise title semantics in static mean-pooling.
    pub fn embed_title_body_batch(
        &self,
        pairs: &[(String, String)],
        title_weight: f32,
        body_max_chars: usize,
    ) -> Vec<Vec<f32>> {
        if pairs.is_empty() {
            return Vec::new();
        }
        let w = title_weight.clamp(0.0, 1.0);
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
            let b = truncate_chars(body.trim(), body_max_chars);
            if !b.is_empty() {
                body_indices.push(i);
                body_texts.push(b);
            }
        }

        let title_vecs = self.embed_batch(&title_texts);
        let body_vecs = self.embed_batch(&body_texts);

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
                (Some(vt), Some(vb)) => blend_vectors(vt, w, vb, 1.0 - w),
                (Some(vt), None) => vt.clone(),
                (None, Some(vb)) => vb.clone(),
                (None, None) => vec![0.0; self.dim],
            };
            out.push(combined);
        }
        out
    }

    /// Runs a lightweight bilingual sanity check returning `(dim, cross_lingual_cosine)`.
    pub fn probe(&self) -> (usize, f64) {
        let vecs = self.embed_batch(&[
            "本地人工智能知识库与大模型推理优化".to_owned(),
            "Local AI knowledge base and LLM inference optimization".to_owned(),
        ]);
        let sim = if vecs.len() == 2 {
            cosine_similarity(&vecs[0], &vecs[1])
        } else {
            0.0
        };
        (self.dim, sim)
    }
}

/// Candidate item evaluated by [`LocalSemanticRanker`].
#[derive(Debug, Clone)]
pub struct LocalRankCandidate {
    pub item_id: String,
    pub platform: String,
    pub author: Option<String>,
    pub title: String,
    pub content: String,
    pub cluster_size: usize,
    pub is_bookmark: bool,
}

/// Output of [`LocalSemanticRanker::evaluate_batch`] for a single candidate cluster.
#[derive(Debug, Clone)]
pub struct LocalRankResult {
    pub item_id: String,
    pub eval: JevEvaluation,
    pub embedding: Vec<f32>,
    pub bm25_score: f64,
    pub semantic_score: f64,
    pub rocchio_delta: f64,
    pub wiki_max_similarity: f64,
}

/// Hybrid CPU semantic + BM25F + Rocchio ranker backed by bundled `blink-multilingual-64M-int8`.
#[derive(Clone)]
pub struct LocalSemanticRanker {
    embedder: LocalEmbedder,
}

impl LocalSemanticRanker {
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

    /// Evaluates a daily candidate batch using:
    /// - `jieba-rs` bilingual multi-field BM25F (`title × 3.0`, `meta × 1.2`, `body × 1.0`)
    ///   with user-asset TF-IDF query expansion
    /// - `model2vec-rs` (`blink-multilingual-64M-int8`) title-weighted semantic cosine similarity
    /// - Per-direction Rocchio positive prototypes + negative (`useless`) prototype
    /// - SQLite `text_embeddings` caching for nodes, corpus docs, feedback items, recent feed & Wiki
    pub fn evaluate_batch(
        &self,
        candidates: &[LocalRankCandidate],
        interests: &InterestsConfig,
        profile: &ProfileConfig,
        db: &Database,
        wiki_store: Option<&WikiStore>,
    ) -> Result<Vec<LocalRankResult>> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let model_id = self.embedder.model_id();

        // 1. Collect all cacheable background texts (nodes, corpus docs, feedback, recent 7d, wiki).
        struct NodeMeta {
            id: String,
            direction_id: String,
            direction_name: String,
            direction_desc: String,
            name: String,
            desc: String,
            weight: f64,
            cache_key: String,
            content_hash: String,
        }

        let mut nodes: Vec<NodeMeta> = Vec::new();
        for dir in &interests.directions {
            for node in &dir.nodes {
                let title_part = format!("{} {}", dir.name.trim(), node.name.trim());
                let desc_part = format!("{} {}", node.description.trim(), dir.description.trim());
                let hash = hash_pair("node", &title_part, &desc_part);
                nodes.push(NodeMeta {
                    id: node.id.clone(),
                    direction_id: dir.id.clone(),
                    direction_name: dir.name.clone(),
                    direction_desc: dir.description.clone(),
                    name: node.name.clone(),
                    desc: node.description.clone(),
                    weight: node.weight.clamp(0.05, 1.0),
                    cache_key: format!("node:{}", node.id),
                    content_hash: hash,
                });
            }
        }
        for node in &interests.custom_keywords {
            let title_part = format!("{} {}", CUSTOM_KEYWORDS_DIRECTION_NAME, node.name.trim());
            let desc_part = node.description.trim().to_owned();
            let hash = hash_pair("node", &title_part, &desc_part);
            nodes.push(NodeMeta {
                id: node.id.clone(),
                direction_id: CUSTOM_KEYWORDS_DIRECTION_ID.to_owned(),
                direction_name: CUSTOM_KEYWORDS_DIRECTION_NAME.to_owned(),
                direction_desc: String::new(),
                name: node.name.clone(),
                desc: node.description.clone(),
                weight: node.weight.clamp(0.05, 1.0),
                cache_key: format!("node:{}", node.id),
                content_hash: hash,
            });
        }

        let corpus_docs = db
            .list_corpus_docs(Some("active"))
            .unwrap_or_default()
            .into_iter()
            .take(MAX_CACHED_CORPUS_DOCS)
            .collect::<Vec<_>>();

        let feedback_items = db
            .list_feedback_labeled_feed_items(MAX_FEEDBACK_ITEMS)
            .unwrap_or_default();

        let since_7d = (Utc::now() - Duration::days(RECENT_NOVELTY_DAYS)).to_rfc3339();
        let recent_items = db
            .list_recent_feed_items_since(&since_7d, MAX_RECENT_ITEMS)
            .unwrap_or_default();

        let wiki_pages: Vec<(String, String, String)> = match wiki_store {
            Some(store) => store
                .list(None, 1, MAX_WIKI_PAGES)
                .unwrap_or_default()
                .into_iter()
                .map(|summary| {
                    let body = store
                        .read(&summary.slug)
                        .ok()
                        .map(|p| truncate_chars(&p.body_md, EMBED_BODY_MAX_CHARS))
                        .unwrap_or_default();
                    (summary.slug, summary.title, body)
                })
                .collect(),
            None => Vec::new(),
        };

        // Gather all keys to fetch from SQLite cache in one batch.
        let mut all_keys: Vec<String> = Vec::with_capacity(
            nodes.len()
                + corpus_docs.len()
                + feedback_items.len()
                + recent_items.len()
                + wiki_pages.len(),
        );
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut push_key = |k: String| {
            if seen_keys.insert(k.clone()) {
                all_keys.push(k);
            }
        };

        for n in &nodes {
            push_key(n.cache_key.clone());
        }
        for doc in &corpus_docs {
            push_key(format!("corpus:{}", doc.id));
        }
        for item in &feedback_items {
            push_key(format!("feed:{}", item.id));
        }
        for item in &recent_items {
            push_key(format!("feed:{}", item.id));
        }
        for (slug, _, _) in &wiki_pages {
            push_key(format!("wiki:{slug}"));
        }

        let cached = db.get_embeddings_batch(model_id, &all_keys).unwrap_or_default();

        // Identify cache misses and encode them in one parallel batch.
        struct PendingEmbed {
            key: String,
            hash: String,
            title: String,
            body: String,
            title_weight: f32,
            body_max_chars: usize,
        }

        let mut pending: Vec<PendingEmbed> = Vec::new();
        let mut queued_keys: HashSet<String> = HashSet::new();

        for n in &nodes {
            if !cache_hits(&cached, &n.cache_key, &n.content_hash)
                && queued_keys.insert(n.cache_key.clone())
            {
                pending.push(PendingEmbed {
                    key: n.cache_key.clone(),
                    hash: n.content_hash.clone(),
                    title: format!("{} {}", n.direction_name, n.name),
                    body: format!("{} {}", n.desc, n.direction_desc),
                    title_weight: 0.65,
                    body_max_chars: EMBED_BODY_MAX_CHARS,
                });
            }
        }
        for doc in &corpus_docs {
            let key = format!("corpus:{}", doc.id);
            let hash = hash_pair("corpus", &doc.title, &doc.sha256);
            if !cache_hits(&cached, &key, &hash) && queued_keys.insert(key.clone()) {
                pending.push(PendingEmbed {
                    key,
                    hash,
                    title: doc.title.clone(),
                    body: doc.extracted_text.clone(),
                    title_weight: 0.45,
                    body_max_chars: CORPUS_BODY_MAX_CHARS,
                });
            }
        }
        for item in feedback_items.iter().chain(recent_items.iter()) {
            let key = format!("feed:{}", item.id);
            let body = item
                .summary_md
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&item.raw_text);
            let lead = truncate_chars(body, EMBED_BODY_MAX_CHARS);
            let hash = hash_pair("feed", &item.title, &lead);
            if !cache_hits(&cached, &key, &hash) && queued_keys.insert(key.clone()) {
                pending.push(PendingEmbed {
                    key,
                    hash,
                    title: item.title.clone(),
                    body: lead,
                    title_weight: 0.60,
                    body_max_chars: EMBED_BODY_MAX_CHARS,
                });
            }
        }
        for (slug, title, body) in &wiki_pages {
            let key = format!("wiki:{slug}");
            let hash = hash_pair("wiki", title, body);
            if !cache_hits(&cached, &key, &hash) && queued_keys.insert(key.clone()) {
                pending.push(PendingEmbed {
                    key,
                    hash,
                    title: title.clone(),
                    body: body.clone(),
                    title_weight: 0.55,
                    body_max_chars: EMBED_BODY_MAX_CHARS,
                });
            }
        }

        let mut vec_by_key: HashMap<String, Vec<f32>> = cached
            .into_iter()
            .map(|(k, (_, v))| (k, v))
            .collect();

        if !pending.is_empty() {
            // Encode titles and bodies in bulk (reusing per-entry weight on recombination).
            let pairs: Vec<(String, String)> = pending
                .iter()
                .map(|p| (p.title.clone(), truncate_chars(&p.body, p.body_max_chars)))
                .collect();
            let title_texts: Vec<String> = pairs.iter().map(|(t, _)| t.clone()).collect();
            let body_texts: Vec<String> = pairs.iter().map(|(_, b)| b.clone()).collect();
            let title_vecs = self.embedder.embed_batch(&title_texts);
            let body_vecs = self.embedder.embed_batch(&body_texts);

            let mut to_upsert: Vec<(String, String, Vec<f32>)> =
                Vec::with_capacity(pending.len());
            for (i, item) in pending.into_iter().enumerate() {
                let has_t = !title_texts[i].trim().is_empty();
                let has_b = !body_texts[i].trim().is_empty();
                let vec = match (has_t, has_b) {
                    (true, true) => {
                        blend_vectors(&title_vecs[i], item.title_weight, &body_vecs[i], 1.0 - item.title_weight)
                    }
                    (true, false) => title_vecs[i].clone(),
                    (false, true) => body_vecs[i].clone(),
                    (false, false) => vec![0.0; self.embedder.dim()],
                };
                vec_by_key.insert(item.key.clone(), vec.clone());
                to_upsert.push((item.key, item.hash, vec));
            }
            if let Err(err) = db.upsert_embeddings_batch(model_id, &to_upsert) {
                warn!("failed to persist cached text embeddings: {err}");
            }
        }

        // 2. Build node base vectors, online Rocchio EMA node refinement, query expansion,
        //    per-direction positive prototypes, and global negative prototypes.
        let mut node_vecs: Vec<Vec<f32>> = nodes
            .iter()
            .map(|n| {
                vec_by_key
                    .get(&n.cache_key)
                    .cloned()
                    .unwrap_or_else(|| vec![0.0; self.embedder.dim()])
            })
            .collect();

        let mut positive_pool: Vec<(Option<String>, String, Vec<f32>)> = Vec::new();
        let mut negative_vecs: Vec<Vec<f32>> = Vec::new();

        for doc in &corpus_docs {
            if let Some(v) = vec_by_key.get(&format!("corpus:{}", doc.id))
                && !is_zero_vec(v)
            {
                let snippet = format!(
                    "{} {}",
                    doc.title,
                    truncate_chars(&doc.extracted_text, BM25_BODY_MAX_CHARS)
                );
                positive_pool.push((None, snippet, v.clone()));
            }
        }
        for item in &feedback_items {
            let Some(v) = vec_by_key.get(&format!("feed:{}", item.id)) else {
                continue;
            };
            if is_zero_vec(v) {
                continue;
            }
            if item.read_state == "useless" {
                negative_vecs.push(v.clone());
            } else if item.read_state == "agreed" || item.is_bookmark {
                let snippet = format!(
                    "{} {}",
                    item.title,
                    truncate_chars(&item.raw_text, BM25_BODY_MAX_CHARS)
                );
                let matched = item
                    .jev_matched_node
                    .as_deref()
                    .filter(|s| !s.is_empty() && *s != "none")
                    .map(str::to_owned);
                positive_pool.push((matched, snippet, v.clone()));
            }
        }

        // Build per-node weighted lexical queries + online node EMA + TF-IDF expansion.
        let mut node_queries: Vec<HashMap<String, f64>> = Vec::with_capacity(nodes.len());
        let mut dir_pos_buckets: HashMap<String, Vec<Vec<f32>>> = HashMap::new();
        let mut all_pos_vecs: Vec<Vec<f32>> = Vec::with_capacity(positive_pool.len());

        // First compute document frequencies across positive_pool for TF-IDF query expansion.
        let pos_tokens: Vec<Vec<String>> = positive_pool
            .iter()
            .map(|(_, text, _)| tokenize_bilingual(text))
            .collect();
        let mut pos_df: HashMap<String, usize> = HashMap::new();
        for toks in &pos_tokens {
            let uniq: HashSet<&str> = toks.iter().map(String::as_str).collect();
            for t in uniq {
                *pos_df.entry(t.to_owned()).or_insert(0) += 1;
            }
        }
        let pos_total = positive_pool.len().max(1) as f64;

        // Assign each positive item to its best matching node/direction.
        let mut node_pos_indices: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
        for (p_idx, (explicit_node, _, pvec)) in positive_pool.iter().enumerate() {
            all_pos_vecs.push(pvec.clone());
            let matched_idx = if let Some(nid) = explicit_node {
                nodes.iter().position(|n| n.id == *nid)
            } else {
                nodes
                    .iter()
                    .enumerate()
                    .map(|(ni, _)| (ni, cosine_similarity(pvec, &node_vecs[ni])))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .filter(|(_, sim)| *sim >= 0.38)
                    .map(|(ni, _)| ni)
            };
            if let Some(ni) = matched_idx {
                node_pos_indices[ni].push(p_idx);
                dir_pos_buckets
                    .entry(nodes[ni].direction_id.clone())
                    .or_default()
                    .push(pvec.clone());
            }
        }

        for (ni, node) in nodes.iter().enumerate() {
            let mut q: HashMap<String, f64> = HashMap::new();
            add_weighted_tokens(&mut q, &node.name, 2.5);
            add_weighted_tokens(&mut q, &node.direction_name, 1.2);
            add_weighted_tokens(&mut q, &node.desc, 1.0);
            add_weighted_tokens(&mut q, &node.direction_desc, 0.5);

            // Blend positive feedback/corpus vectors into the node prototype & expand query terms.
            if !node_pos_indices[ni].is_empty() {
                let refs: Vec<&[f32]> = node_pos_indices[ni]
                    .iter()
                    .map(|&idx| positive_pool[idx].2.as_slice())
                    .collect();
                if let Some(mean_pos) = mean_normalized_vec(&refs) {
                    node_vecs[ni] = blend_vectors(&node_vecs[ni], 0.78, &mean_pos, 0.22);
                }

                // Extract top-10 TF-IDF terms from matched user writings / agreed items.
                let mut term_tfidf: HashMap<String, f64> = HashMap::new();
                for &idx in &node_pos_indices[ni] {
                    let mut tf: HashMap<&str, usize> = HashMap::new();
                    for tok in &pos_tokens[idx] {
                        *tf.entry(tok.as_str()).or_insert(0) += 1;
                    }
                    for (term, cnt) in tf {
                        let df = *pos_df.get(term).unwrap_or(&1) as f64;
                        let idf = (1.0 + (pos_total + 1.0) / (df + 1.0)).ln();
                        let score = (1.0 + (cnt as f64).ln()) * idf;
                        *term_tfidf.entry(term.to_owned()).or_insert(0.0) += score;
                    }
                }
                let mut ranked_terms: Vec<(String, f64)> = term_tfidf.into_iter().collect();
                ranked_terms.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for (term, _) in ranked_terms.into_iter().take(10) {
                    q.entry(term).or_insert(0.55);
                }
            }
            node_queries.push(q);
        }

        // Per-direction positive prototypes (multi-prototype avoids diluting distinct interests).
        let mut positive_prototypes: Vec<Vec<f32>> = Vec::new();
        for vecs in dir_pos_buckets.values() {
            let refs: Vec<&[f32]> = vecs.iter().map(Vec::as_slice).collect();
            if let Some(proto) = mean_normalized_vec(&refs) {
                positive_prototypes.push(proto);
            }
        }
        if positive_prototypes.is_empty() && !all_pos_vecs.is_empty() {
            let refs: Vec<&[f32]> = all_pos_vecs.iter().map(Vec::as_slice).collect();
            if let Some(proto) = mean_normalized_vec(&refs) {
                positive_prototypes.push(proto);
            }
        }

        let negative_centroid = if !negative_vecs.is_empty() {
            let refs: Vec<&[f32]> = negative_vecs.iter().map(Vec::as_slice).collect();
            mean_normalized_vec(&refs)
        } else {
            None
        };
        let recent_negative_samples: &[Vec<f32>] =
            &negative_vecs[..negative_vecs.len().min(64)];

        // Global criteria terms (light boost for content aligned with user's explicit judgment criteria).
        let mut criteria_terms: HashMap<String, f64> = HashMap::new();
        for c in &profile.criteria {
            add_weighted_tokens(&mut criteria_terms, &c.name, 0.5);
            add_weighted_tokens(&mut criteria_terms, &c.description, 0.25);
        }

        // Collect Wiki & recent 7-day vectors for semantic novelty.
        let wiki_vecs: Vec<Vec<f32>> = wiki_pages
            .iter()
            .filter_map(|(slug, _, _)| vec_by_key.get(&format!("wiki:{slug}")).cloned())
            .filter(|v| !is_zero_vec(v))
            .collect();
        let recent_vecs: Vec<Vec<f32>> = recent_items
            .iter()
            .filter_map(|it| vec_by_key.get(&format!("feed:{}", it.id)).cloned())
            .filter(|v| !is_zero_vec(v))
            .collect();

        // 3. Batch-encode all candidates (title-weighted) and build in-memory BM25F corpus.
        let cand_pairs: Vec<(String, String)> = candidates
            .iter()
            .map(|c| (c.title.clone(), c.content.clone()))
            .collect();
        let cand_vecs = self
            .embedder
            .embed_title_body_batch(&cand_pairs, 0.60, EMBED_BODY_MAX_CHARS);

        let bm25_corpus = Bm25FCorpus::build(candidates);

        // 4. Score every candidate across BM25F, semantic similarity, Rocchio, info_gain & novel signal.
        let mut results = Vec::with_capacity(candidates.len());
        for (ci, cand) in candidates.iter().enumerate() {
            let cvec = &cand_vecs[ci];

            let mut best_node_id = "none".to_owned();
            let mut best_select_score = -1.0_f64;
            let mut best_hybrid = 0.0_f64;
            let mut best_bm25 = 0.0_f64;
            let mut best_sem = 0.0_f64;

            for (ni, node) in nodes.iter().enumerate() {
                let s_bm25 = bm25_corpus.score_norm(ci, &node_queries[ni]);
                let raw_cos = cosine_similarity(cvec, &node_vecs[ni]);
                let s_sem = calibrate_node_cosine(raw_cos);

                // Probabilistic Noisy-OR fusion: lexical (BM25F) and semantic (model2vec) act as
                // complementary relevance detectors so cross-lingual semantic hits (s_bm25 == 0)
                // and exact product/acronym hits (s_sem low) both survive, while mutual agreement
                // rises smoothly toward 1.0.
                let s_hybrid = (1.0 - (1.0 - 0.92 * s_sem) * (1.0 - 0.85 * s_bm25))
                    .clamp(0.0, 1.0);
                // Bias node selection gently by user-assigned node weight without suppressing matches.
                let select_score = s_hybrid * (0.75 + 0.25 * node.weight);
                if select_score > best_select_score {
                    best_select_score = select_score;
                    best_node_id = node.id.clone();
                    best_hybrid = s_hybrid;
                    best_bm25 = s_bm25;
                    best_sem = s_sem;
                }
            }

            // Optional light criteria lexical match bonus.
            let criteria_bonus = if !criteria_terms.is_empty() {
                0.06 * bm25_corpus.score_norm(ci, &criteria_terms)
            } else {
                0.0
            };

            // Rocchio positive/negative affinity delta.
            let pos_raw_max = positive_prototypes
                .iter()
                .map(|p| cosine_similarity(cvec, p))
                .fold(0.0_f64, f64::max);
            let pos_cal = calibrate_profile_cosine(pos_raw_max);

            let neg_centroid_sim = negative_centroid
                .as_ref()
                .map(|neg| cosine_similarity(cvec, neg))
                .unwrap_or(0.0);
            let neg_sample_max = recent_negative_samples
                .iter()
                .map(|neg| cosine_similarity(cvec, neg))
                .fold(0.0_f64, f64::max);
            let neg_raw = neg_centroid_sim.max(neg_sample_max * 0.90);
            let neg_cal = calibrate_negative_cosine(neg_raw);

            let rocchio_delta = 0.16 * pos_cal - 0.35 * neg_cal;
            let is_relevant = (best_hybrid + criteria_bonus + rocchio_delta).clamp(0.0, 1.0);
            let matched_node = if is_relevant >= 0.22 && best_node_id != "none" {
                best_node_id
            } else {
                "none".to_owned()
            };

            // Pure-CPU info_gain: novelty against Wiki & recent 7d feed + lexical content richness.
            let wiki_max_raw = wiki_vecs
                .iter()
                .map(|wv| cosine_similarity(cvec, wv))
                .fold(0.0_f64, f64::max);
            let wiki_max_similarity = calibrate_similarity_unit(wiki_max_raw);

            let recent_max_raw = recent_vecs
                .iter()
                .map(|rv| cosine_similarity(cvec, rv))
                .fold(0.0_f64, f64::max);
            let recent_max_sim = calibrate_similarity_unit(recent_max_raw);

            let novelty_vs_seen = if wiki_vecs.is_empty() && recent_vecs.is_empty() {
                0.78
            } else {
                let seen_max = wiki_max_similarity.max(recent_max_sim);
                (1.0 - 0.85 * seen_max).clamp(0.10, 1.0)
            };
            let richness = content_richness_score(&cand.title, &cand.content, &bm25_corpus.docs[ci]);
            let info_gain = (0.55 * novelty_vs_seen + 0.45 * richness).clamp(0.0, 1.0);

            // Pure-CPU novel_topic_signal: strong alignment with user's broader cognitive profile
            // (personal corpus / positive feedback), yet sitting in an adjacent gap outside current nodes.
            let adjacent_gap = pos_cal >= 0.62 && best_sem < 0.55;
            let cluster_momentum = if cand.cluster_size >= 3 {
                0.20
            } else if cand.cluster_size == 2 {
                0.12
            } else {
                0.0
            };
            let novel_topic_signal = if adjacent_gap {
                (0.55 * pos_cal + 0.25 * info_gain + cluster_momentum).clamp(0.0, 1.0)
            } else {
                (0.25 * pos_cal + 0.15 * info_gain + cluster_momentum * 0.5).clamp(0.0, 0.65)
            };

            results.push(LocalRankResult {
                item_id: cand.item_id.clone(),
                eval: JevEvaluation {
                    is_relevant,
                    matched_node,
                    info_gain,
                    novel_topic_signal,
                    degraded: false,
                },
                embedding: cvec.clone(),
                bm25_score: best_bm25,
                semantic_score: best_sem,
                rocchio_delta,
                wiki_max_similarity,
            });
        }

        Ok(results)
    }
}

// ---------------------------------------------------------------------------
// Calibration curves (calibrated against blink-multilingual-64M-int8)
// ---------------------------------------------------------------------------

/// Maps raw static-embedding cosine similarity for `(article, interest_node)` into `[0.0, 1.0]`.
///
/// Empirically calibrated on `blink-multilingual-64M-int8` (256d I8):
/// unrelated pairs sit around `-0.05..0.08`, cross-lingual related pairs around `0.18..0.38`,
/// and same-language related pairs around `0.30..0.72`.
fn calibrate_node_cosine(raw_cos: f64) -> f64 {
    let t = smooth_ramp(raw_cos, 0.10, 0.45);
    if t <= 0.0 { 0.0 } else { t.powf(0.85) }
}

/// Maps raw cosine similarity against user's broader positive profile prototypes into `[0.0, 1.0]`.
fn calibrate_profile_cosine(raw_cos: f64) -> f64 {
    let t = smooth_ramp(raw_cos, 0.14, 0.52);
    if t <= 0.0 { 0.0 } else { t.powf(0.85) }
}

/// Maps raw cosine similarity against `useless` negative items into `[0.0, 1.0]` penalty strength.
fn calibrate_negative_cosine(raw_cos: f64) -> f64 {
    smooth_ramp(raw_cos, 0.34, 0.72)
}

/// Maps raw document-to-document similarity (Wiki / recent feed) into `[0.0, 1.0]`.
fn calibrate_similarity_unit(raw_cos: f64) -> f64 {
    smooth_ramp(raw_cos, 0.28, 0.78)
}

fn smooth_ramp(x: f64, lo: f64, hi: f64) -> f64 {
    if x <= lo {
        0.0
    } else if x >= hi {
        1.0
    } else {
        (x - lo) / (hi - lo)
    }
}

// ---------------------------------------------------------------------------
// Bilingual Tokenizer & In-Memory Multi-Field BM25F
// ---------------------------------------------------------------------------

/// Tokenizes mixed Chinese + English text using `jieba-rs` search mode plus lightweight
/// English lowercasing/suffix normalization and bilingual stopword filtering.
pub fn tokenize_bilingual(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let raw_words = jieba().cut_for_search(text, true);
    let mut out = Vec::with_capacity(raw_words.len());
    for raw in raw_words {
        let cleaned = raw.word.trim_matches(|c: char| !c.is_alphanumeric());
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.is_ascii() {
            let lower = cleaned.to_ascii_lowercase();
            if lower.len() < 2 || lower.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let norm = light_en_stem(&lower);
            if norm.len() < 2 || is_en_stopword(&norm) {
                continue;
            }
            out.push(norm);
        } else {
            let char_count = cleaned.chars().count();
            if char_count == 1 && is_zh_single_stopword(cleaned) {
                continue;
            }
            if is_zh_stopword(cleaned) {
                continue;
            }
            out.push(cleaned.to_lowercase());
        }
    }
    out
}

fn light_en_stem(word: &str) -> String {
    if word.len() >= 5 && word.ends_with("ies") {
        return format!("{}y", &word[..word.len() - 3]);
    }
    if word.len() >= 6 && word.ends_with("ing") {
        return word[..word.len() - 3].to_owned();
    }
    if word.len() >= 5 && word.ends_with("ed") && !word.ends_with("eed") {
        return word[..word.len() - 2].to_owned();
    }
    if word.len() >= 4
        && word.ends_with('s')
        && !word.ends_with("ss")
        && !word.ends_with("us")
        && !word.ends_with("is")
    {
        return word[..word.len() - 1].to_owned();
    }
    word.to_owned()
}

fn is_en_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "are"
            | "was"
            | "were"
            | "been"
            | "being"
            | "have"
            | "has"
            | "had"
            | "not"
            | "but"
            | "you"
            | "your"
            | "our"
            | "their"
            | "its"
            | "into"
            | "about"
            | "over"
            | "under"
            | "more"
            | "most"
            | "less"
            | "than"
            | "then"
            | "when"
            | "what"
            | "which"
            | "while"
            | "where"
            | "who"
            | "why"
            | "how"
            | "can"
            | "could"
            | "should"
            | "would"
            | "will"
            | "just"
            | "also"
            | "only"
            | "very"
            | "some"
            | "such"
            | "each"
            | "other"
            | "these"
            | "those"
            | "they"
            | "them"
            | "there"
            | "here"
            | "http"
            | "https"
            | "www"
            | "com"
            | "org"
            | "net"
            | "html"
    )
}

fn is_zh_single_stopword(w: &str) -> bool {
    matches!(
        w,
        "的" | "了"
            | "在"
            | "是"
            | "我"
            | "有"
            | "和"
            | "就"
            | "不"
            | "人"
            | "都"
            | "一"
            | "上"
            | "也"
            | "很"
            | "到"
            | "说"
            | "要"
            | "去"
            | "你"
            | "会"
            | "着"
            | "没"
            | "看"
            | "好"
            | "这"
            | "那"
            | "与"
            | "及"
            | "或"
            | "等"
            | "被"
            | "把"
            | "给"
            | "让"
            | "从"
            | "向"
            | "对"
            | "为"
            | "以"
            | "于"
            | "之"
            | "中"
            | "里"
            | "个"
            | "年"
            | "月"
            | "日"
    )
}

fn is_zh_stopword(w: &str) -> bool {
    matches!(
        w,
        "一个"
            | "我们"
            | "你们"
            | "他们"
            | "可以"
            | "以及"
            | "因为"
            | "所以"
            | "但是"
            | "如果"
            | "已经"
            | "通过"
            | "进行"
            | "关于"
            | "这个"
            | "那个"
            | "这些"
            | "那些"
            | "如何"
            | "为什么"
            | "什么"
            | "自己"
            | "现在"
            | "目前"
            | "需要"
            | "可能"
            | "就是"
            | "还是"
            | "或者"
            | "没有"
            | "不是"
            | "原文"
            | "链接"
            | "点击"
            | "阅读"
    )
}

fn add_weighted_tokens(target: &mut HashMap<String, f64>, text: &str, weight: f64) {
    for tok in tokenize_bilingual(text) {
        let entry = target.entry(tok).or_insert(0.0);
        if weight > *entry {
            *entry = weight;
        }
    }
}

struct Bm25FDoc {
    title_tf: HashMap<String, u32>,
    meta_tf: HashMap<String, u32>,
    body_tf: HashMap<String, u32>,
    title_len: usize,
    meta_len: usize,
    body_len: usize,
    total_tokens: usize,
    unique_tokens: usize,
}

struct Bm25FCorpus {
    docs: Vec<Bm25FDoc>,
    idf: HashMap<String, f64>,
    avg_title_len: f64,
    avg_meta_len: f64,
    avg_body_len: f64,
    default_idf: f64,
}

impl Bm25FCorpus {
    fn build(candidates: &[LocalRankCandidate]) -> Self {
        let mut docs = Vec::with_capacity(candidates.len());
        let mut df: HashMap<String, usize> = HashMap::new();
        let mut sum_t = 0usize;
        let mut sum_m = 0usize;
        let mut sum_b = 0usize;

        for c in candidates {
            let t_toks = tokenize_bilingual(&c.title);
            let meta_raw = format!("{} {}", c.author.as_deref().unwrap_or(""), c.platform);
            let m_toks = tokenize_bilingual(&meta_raw);
            let body_lead = truncate_chars(&c.content, BM25_BODY_MAX_CHARS);
            let b_toks = tokenize_bilingual(&body_lead);

            let title_len = t_toks.len();
            let meta_len = m_toks.len();
            let body_len = b_toks.len();
            sum_t += title_len;
            sum_m += meta_len;
            sum_b += body_len;

            let title_tf = count_tf(&t_toks);
            let meta_tf = count_tf(&m_toks);
            let body_tf = count_tf(&b_toks);

            let mut doc_terms: HashSet<&str> = HashSet::new();
            for k in title_tf.keys() {
                doc_terms.insert(k.as_str());
            }
            for k in meta_tf.keys() {
                doc_terms.insert(k.as_str());
            }
            for k in body_tf.keys() {
                doc_terms.insert(k.as_str());
            }
            let unique_tokens = doc_terms.len();
            for term in doc_terms {
                *df.entry(term.to_owned()).or_insert(0) += 1;
            }

            docs.push(Bm25FDoc {
                title_tf,
                meta_tf,
                body_tf,
                title_len,
                meta_len,
                body_len,
                total_tokens: title_len + body_len,
                unique_tokens,
            });
        }

        let n = docs.len().max(1) as f64;
        // Use a virtual floor of N >= 12 so tiny batches (e.g. 1–3 items) keep informative positive IDF.
        let eff_n = n.max(12.0);
        let mut idf = HashMap::with_capacity(df.len());
        for (term, doc_freq) in df {
            let df_f = doc_freq as f64;
            let val = (1.0 + (eff_n - df_f + 0.5).max(0.5) / (df_f + 0.5)).ln();
            idf.insert(term, val.max(0.35));
        }
        let default_idf = (1.0 + (eff_n + 0.5) / 0.5).ln();

        Self {
            avg_title_len: (sum_t as f64 / n).max(4.0),
            avg_meta_len: (sum_m as f64 / n).max(2.0),
            avg_body_len: (sum_b as f64 / n).max(30.0),
            docs,
            idf,
            default_idf,
        }
    }

    /// Computes normalized multi-field BM25F score in `[0.0, 1.0]` for document `doc_idx` against
    /// weighted query terms (`term -> weight`).
    fn score_norm(&self, doc_idx: usize, query: &HashMap<String, f64>) -> f64 {
        if query.is_empty() {
            return 0.0;
        }
        let doc = &self.docs[doc_idx];
        const K1: f64 = 1.2;
        const W_TITLE: f64 = 3.0;
        const W_META: f64 = 1.2;
        const W_BODY: f64 = 1.0;
        const B_TITLE: f64 = 0.5;
        const B_META: f64 = 0.4;
        const B_BODY: f64 = 0.75;

        let norm_t = 1.0 - B_TITLE + B_TITLE * (doc.title_len as f64 / self.avg_title_len);
        let norm_m = 1.0 - B_META + B_META * (doc.meta_len as f64 / self.avg_meta_len);
        let norm_b = 1.0 - B_BODY + B_BODY * (doc.body_len as f64 / self.avg_body_len);

        let mut raw_score = 0.0_f64;
        for (term, &q_weight) in query {
            let tf_t = *doc.title_tf.get(term).unwrap_or(&0) as f64;
            let tf_m = *doc.meta_tf.get(term).unwrap_or(&0) as f64;
            let tf_b = *doc.body_tf.get(term).unwrap_or(&0) as f64;
            if tf_t == 0.0 && tf_m == 0.0 && tf_b == 0.0 {
                continue;
            }
            let pseudo_tf =
                W_TITLE * (tf_t / norm_t) + W_META * (tf_m / norm_m) + W_BODY * (tf_b / norm_b);
            let idf = *self.idf.get(term).unwrap_or(&self.default_idf);
            raw_score += q_weight * idf * (pseudo_tf * (K1 + 1.0)) / (pseudo_tf + K1);
        }

        if raw_score <= 0.0 {
            return 0.0;
        }
        // Saturating normalization: ~10 raw score ≈ 0.59, ~25 ≈ 0.78 (independent of noisy long queries).
        (raw_score / (raw_score + 7.0)).clamp(0.0, 1.0)
    }
}

/// Candidate or existing item evaluated by [`dedupe_active_search_bm25`].
#[derive(Debug, Clone)]
pub struct ActiveSearchDedupItem {
    pub id: String,
    pub platform: String,
    pub author: Option<String>,
    pub title: String,
    pub content: String,
    /// Tie-breaker when dropping duplicates among new candidates (higher quality / length wins).
    pub quality_len: usize,
}

/// Result of high-similarity deduplication for active-search clusters.
#[derive(Debug, Clone, Default)]
pub struct ActiveSearchDedupReport {
    /// `(candidate_index, existing_db_item_id)` dropped against retained DB items (DB item always wins).
    pub dropped_against_existing: Vec<(usize, String)>,
    /// `(dropped_candidate_index, kept_candidate_index)` dropped against a higher-quality new candidate.
    pub dropped_against_new: Vec<(usize, usize)>,
}

/// High-similarity deduplication for active-search clusters using IdeaDig's built-in bilingual
/// BM25F scorer + token overlap guard, optionally augmented by `blink-multilingual-64M-int8`
/// title+body embeddings when the bundled model is available.
pub fn dedupe_active_search_bm25(
    candidates: &[ActiveSearchDedupItem],
    existing: &[ActiveSearchDedupItem],
    db: &Database,
    resource_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> ActiveSearchDedupReport {
    if candidates.is_empty() || (existing.is_empty() && candidates.len() < 2) {
        return ActiveSearchDedupReport::default();
    }
    let embedder = LocalEmbedder::load_bundled(resource_dir, data_dir).ok();
    dedupe_active_search_with_embedder(candidates, existing, db, embedder.as_ref())
}

fn dedupe_active_search_with_embedder(
    candidates: &[ActiveSearchDedupItem],
    existing: &[ActiveSearchDedupItem],
    db: &Database,
    embedder: Option<&LocalEmbedder>,
) -> ActiveSearchDedupReport {
    let mut report = ActiveSearchDedupReport::default();
    if candidates.is_empty() || (existing.is_empty() && candidates.len() < 2) {
        return report;
    }

    let ex_len = existing.len();
    let total_n = ex_len + candidates.len();
    let all_items: Vec<&ActiveSearchDedupItem> =
        existing.iter().chain(candidates.iter()).collect();

    let bm25_docs: Vec<LocalRankCandidate> = all_items
        .iter()
        .map(|item| LocalRankCandidate {
            item_id: item.id.clone(),
            platform: item.platform.clone(),
            author: item.author.clone(),
            title: item.title.clone(),
            content: item.content.clone(),
            cluster_size: 1,
            is_bookmark: false,
        })
        .collect();
    let corpus = Bm25FCorpus::build(&bm25_docs);

    let mut queries: Vec<HashMap<String, f64>> = Vec::with_capacity(total_n);
    let mut self_scores: Vec<f64> = Vec::with_capacity(total_n);
    let mut title_sets: Vec<HashSet<String>> = Vec::with_capacity(total_n);
    let mut token_sets: Vec<HashSet<String>> = Vec::with_capacity(total_n);

    for (i, item) in all_items.iter().enumerate() {
        let body_lead = truncate_chars(&item.content, BM25_BODY_MAX_CHARS);
        let mut q = HashMap::new();
        add_weighted_tokens(&mut q, &item.title, 1.6);
        add_weighted_tokens(&mut q, &body_lead, 0.7);
        let self_s = corpus.score_norm(i, &q);
        queries.push(q);
        self_scores.push(self_s);

        let t_set: HashSet<String> = tokenize_bilingual(&item.title).into_iter().collect();
        let mut all_set = t_set.clone();
        all_set.extend(tokenize_bilingual(&body_lead));
        title_sets.push(t_set);
        token_sets.push(all_set);
    }

    let embeddings: Option<Vec<Option<Vec<f32>>>> = embedder.map(|emb| {
        let mut vecs: Vec<Option<Vec<f32>>> = vec![None; total_n];
        let mut existing_keys: Vec<String> = Vec::with_capacity(ex_len);
        let mut existing_hashes: Vec<String> = Vec::with_capacity(ex_len);
        for item in existing {
            existing_keys.push(format!("feed:{}", item.id));
            let lead = truncate_chars(&item.content, EMBED_BODY_MAX_CHARS);
            existing_hashes.push(hash_pair("feed", &item.title, &lead));
        }
        let cached = db
            .get_embeddings_batch(emb.model_id(), &existing_keys)
            .unwrap_or_default();

        let mut missing_indices: Vec<usize> = Vec::new();
        let mut missing_pairs: Vec<(String, String)> = Vec::new();
        for (i, item) in existing.iter().enumerate() {
            if let Some((cached_hash, vec)) = cached.get(&existing_keys[i])
                && *cached_hash == existing_hashes[i]
                && !is_zero_vec(vec)
            {
                vecs[i] = Some(vec.clone());
            } else {
                missing_indices.push(i);
                missing_pairs.push((item.title.clone(), item.content.clone()));
            }
        }
        for (offset, item) in candidates.iter().enumerate() {
            missing_indices.push(ex_len + offset);
            missing_pairs.push((item.title.clone(), item.content.clone()));
        }
        if !missing_pairs.is_empty() {
            let computed =
                emb.embed_title_body_batch(&missing_pairs, 0.60, EMBED_BODY_MAX_CHARS);
            for (idx, vec) in missing_indices.into_iter().zip(computed) {
                if !is_zero_vec(&vec) {
                    vecs[idx] = Some(vec);
                }
            }
        }
        vecs
    });

    let is_duplicate = |a: usize, b: usize| -> bool {
        if self_scores[a] > 1e-6 && self_scores[b] > 1e-6 {
            let ratio_ab = corpus.score_norm(a, &queries[b]) / self_scores[b];
            let ratio_ba = corpus.score_norm(b, &queries[a]) / self_scores[a];
            let bm25_sym = ratio_ab.min(ratio_ba);
            let comb_dice = set_dice(&token_sets[a], &token_sets[b]);
            let comb_jaccard = set_jaccard(&token_sets[a], &token_sets[b]);
            let title_dice = set_dice(&title_sets[a], &title_sets[b]);
            let min_tokens = token_sets[a].len().min(token_sets[b].len());
            let min_title = title_sets[a].len().min(title_sets[b].len());
            if (min_tokens >= 4 && bm25_sym >= 0.78 && comb_dice >= 0.65 && comb_jaccard >= 0.48)
                || (min_title >= 4 && title_dice >= 0.88 && bm25_sym >= 0.72 && comb_dice >= 0.50)
            {
                return true;
            }
        }
        if let Some(vecs) = &embeddings
            && let (Some(va), Some(vb)) = (&vecs[a], &vecs[b])
            && cosine_similarity(va, vb) >= ACTIVE_SEARCH_DEDUP_EMBED_COS_THRESHOLD
        {
            return true;
        }
        false
    };

    // Pass 1: Existing retained DB items always win over new candidates.
    let mut surviving: Vec<usize> = Vec::with_capacity(candidates.len());
    for cand_idx in 0..candidates.len() {
        let doc_idx = ex_len + cand_idx;
        if let Some(ex_idx) = (0..ex_len).find(|&ex| is_duplicate(doc_idx, ex)) {
            report
                .dropped_against_existing
                .push((cand_idx, existing[ex_idx].id.clone()));
        } else {
            surviving.push(cand_idx);
        }
    }

    // Pass 2: Among surviving new candidates, higher quality / longer content always wins.
    surviving.sort_by(|&a, &b| {
        candidates[b]
            .quality_len
            .cmp(&candidates[a].quality_len)
            .then_with(|| a.cmp(&b))
    });
    let mut kept: Vec<usize> = Vec::with_capacity(surviving.len());
    for cand_idx in surviving {
        let doc_idx = ex_len + cand_idx;
        if let Some(&kept_idx) = kept.iter().find(|&&k| is_duplicate(doc_idx, ex_len + k)) {
            report.dropped_against_new.push((cand_idx, kept_idx));
        } else {
            kept.push(cand_idx);
        }
    }

    report
}

fn set_intersection_len(a: &HashSet<String>, b: &HashSet<String>) -> usize {
    if a.len() <= b.len() {
        a.iter().filter(|tok| b.contains(*tok)).count()
    } else {
        b.iter().filter(|tok| a.contains(*tok)).count()
    }
}

fn set_dice(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let denom = a.len() + b.len();
    if denom == 0 {
        return 0.0;
    }
    (2.0 * set_intersection_len(a, b) as f64) / denom as f64
}

fn set_jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let inter = set_intersection_len(a, b);
    let union = a.len() + b.len() - inter;
    if union == 0 {
        return 0.0;
    }
    inter as f64 / union as f64
}

fn count_tf(tokens: &[String]) -> HashMap<String, u32> {
    let mut map = HashMap::with_capacity(tokens.len());
    for tok in tokens {
        *map.entry(tok.clone()).or_insert(0) += 1;
    }
    map
}

fn content_richness_score(title: &str, content: &str, doc: &Bm25FDoc) -> f64 {
    let char_len = content.chars().filter(|c| !c.is_whitespace()).count();
    let title_len = title.chars().filter(|c| !c.is_whitespace()).count();

    // Smooth logarithmic length saturation over [0..2500] chars; short link-only stubs get damped.
    let len_score = if char_len < 40 {
        if title_len >= 12 { 0.35 } else { 0.20 }
    } else {
        (((1.0_f64 + char_len as f64 / 80.0).ln()) / ((1.0_f64 + 2500.0 / 80.0).ln())).clamp(0.25, 1.0)
    };

    // Guiraud's Root-TTR (`unique / sqrt(total)`) measures vocabulary richness without penalizing long articles.
    let diversity_score = if doc.total_tokens == 0 {
        0.25
    } else {
        let root_ttr = doc.unique_tokens as f64 / (doc.total_tokens as f64).sqrt();
        (root_ttr / 8.0).clamp(0.15, 1.0)
    };

    (0.55 * len_score + 0.45 * diversity_score).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// Vector & hashing helpers
// ---------------------------------------------------------------------------

fn l2_normalize_in_place(v: &mut [f32]) {
    let norm_sq: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let norm = norm_sq.sqrt();
    if norm > f64::EPSILON {
        let inv = (1.0 / norm) as f32;
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

fn blend_vectors(a: &[f32], wa: f32, b: &[f32], wb: f32) -> Vec<f32> {
    let len = a.len().min(b.len());
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(a[i] * wa + b[i] * wb);
    }
    l2_normalize_in_place(&mut out);
    out
}

fn mean_normalized_vec(vecs: &[&[f32]]) -> Option<Vec<f32>> {
    let first = vecs.first()?;
    if first.is_empty() {
        return None;
    }
    let dim = first.len();
    let mut sum = vec![0.0_f64; dim];
    let mut count = 0usize;
    for v in vecs {
        if v.len() == dim && !is_zero_vec(v) {
            for (i, &val) in v.iter().enumerate() {
                sum[i] += f64::from(val);
            }
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    let mut out: Vec<f32> = sum.into_iter().map(|s| (s / count as f64) as f32).collect();
    l2_normalize_in_place(&mut out);
    Some(out)
}

fn is_zero_vec(v: &[f32]) -> bool {
    v.iter().all(|&x| x.abs() <= f32::EPSILON)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn hash_pair(tag: &str, a: &str, b: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(a.as_bytes());
    hasher.update(b"\0");
    hasher.update(b.as_bytes());
    hex::encode(&hasher.finalize()[..12])
}

fn cache_hits(
    cache: &HashMap<String, (String, Vec<f32>)>,
    key: &str,
    expected_hash: &str,
) -> bool {
    cache
        .get(key)
        .is_some_and(|(h, v)| h == expected_hash && !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Direction, InterestNode};
    use crate::db::NewFeedItem;
    use std::time::Instant;

    #[test]
    fn bundled_model_calibration_and_speed_check() {
        let model_dir = resolve_bundled_model_dir(None, None)
            .expect("data/blink-multilingual-64M-int8 must resolve in workspace");
        let t0 = Instant::now();
        let embedder = LocalEmbedder::load(&model_dir).expect("load bundled model2vec");
        let load_ms = t0.elapsed().as_millis();
        assert_eq!(embedder.dim(), 256);

        let pairs = [
            (
                "ZH->ZH related",
                "AI基础设施 端侧大模型推理量化优化",
                "Apple Silicon MLX 4-bit 量化让本地大模型推理提速3倍并大幅降低显存占用",
            ),
            (
                "ZH->EN cross-lingual",
                "AI基础设施 端侧大模型推理量化优化",
                "Running 4-bit quantized local LLMs on Apple Silicon with MLX cuts memory usage in half",
            ),
            (
                "ZH->EN business cross-lingual",
                "全球化出海市场分层匹配与定价策略",
                "Tiered SaaS pricing strategies for emerging markets in Southeast Asia and Latin America",
            ),
            (
                "EN->ZH duplicate news",
                "OpenAI launches new reasoning model with lower API pricing",
                "OpenAI 发布新一代推理大模型并大幅下调 API 定价",
            ),
            (
                "ZH->ZH unrelated",
                "AI基础设施 端侧大模型推理量化优化",
                "春季家常红烧排骨怎么炖更软烂入味，分享三个厨房小窍门",
            ),
            (
                "ZH->EN unrelated",
                "AI基础设施 端侧大模型推理量化优化",
                "Best sourdough bread baking temperatures and fermentation tips for home kitchens",
            ),
        ];

        let mut all_texts = Vec::new();
        for (_, a, b) in &pairs {
            all_texts.push((*a).to_owned());
            all_texts.push((*b).to_owned());
        }
        let vecs = embedder.embed_batch(&all_texts);
        println!("=== blink-multilingual-64M-int8 loaded in {load_ms}ms (dim={}) ===", embedder.dim());
        for (i, (label, _, _)) in pairs.iter().enumerate() {
            let cos = cosine_similarity(&vecs[2 * i], &vecs[2 * i + 1]);
            println!("  {label:<30} raw_cos={cos:.4}  cal_node={:.4}", calibrate_node_cosine(cos));
        }

        // Benchmark 500 synthetic RSS items.
        let bench_pairs: Vec<(String, String)> = (0..500)
            .map(|i| {
                (
                    format!("Benchmark article #{i}: local LLM inference and quantized Rust agents"),
                    format!("Detailed engineering notes on SQLite WAL, BM25F, static embeddings, and multilingual search item {i}."),
                )
            })
            .collect();
        let t1 = Instant::now();
        let bench_vecs = embedder.embed_title_body_batch(&bench_pairs, 0.60, EMBED_BODY_MAX_CHARS);
        let bench_ms = t1.elapsed().as_millis();
        println!("=== 500 RSS title+body encoded in {bench_ms}ms ===");
        assert_eq!(bench_vecs.len(), 500);

        // Full hybrid ranking test with Rocchio positive & negative feedback.
        let db = Database::open_in_memory().expect("db");
        let interests = InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![
                Direction {
                    id: "dir_ai".to_owned(),
                    name: "AI 基础设施".to_owned(),
                    description: "推理加速、量化部署、端侧 Agent 架构".to_owned(),
                    weight: 0.9,
                    nodes: vec![InterestNode {
                        id: "node_infer".to_owned(),
                        name: "端侧大模型推理优化".to_owned(),
                        description: "量化、KV Cache、本地部署与低延迟推理引擎".to_owned(),
                        weight: 0.9,
                        source: "seed".to_owned(),
                    }],
                },
                Direction {
                    id: "dir_global".to_owned(),
                    name: "出海与全球化产品".to_owned(),
                    description: "海外市场分层、定价策略与本地化增长".to_owned(),
                    weight: 0.85,
                    nodes: vec![InterestNode {
                        id: "node_tier".to_owned(),
                        name: "出海市场分层匹配".to_owned(),
                        description: "欧美高客单与东南亚拉美新兴市场分层切入".to_owned(),
                        weight: 0.85,
                        source: "seed".to_owned(),
                    }],
                },
            ],
            pending_candidates: Vec::new(),
        };

        // Insert a historical "useless" spam item to verify Rocchio negative damping.
        db.upsert_feed_item(&NewFeedItem {
            external_id: "spam_1".to_owned(),
            canonical_url: "https://example.com/spam-horoscope".to_owned(),
            title: "今日十二星座运势排行与桃花运预测".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "水瓶座双鱼座今日幸运颜色与星座运势指南".to_owned(),
            read_state: Some("useless".to_owned()),
            ..Default::default()
        })
        .expect("insert spam");

        let candidates = vec![
            LocalRankCandidate {
                item_id: "c_zh_ai".to_owned(),
                platform: "rss".to_owned(),
                author: Some("TechBlog".to_owned()),
                title: "MLX 与 llama.cpp 端侧 4-bit 量化推理实测对比".to_owned(),
                content: "在 Apple Silicon 上对比 KV Cache 压缩与量化推理吞吐量，详细给出延迟基准测试与内存占用曲线。".to_owned(),
                cluster_size: 1,
                is_bookmark: false,
            },
            LocalRankCandidate {
                item_id: "c_en_ai".to_owned(),
                platform: "hn".to_owned(),
                author: Some("alice".to_owned()),
                title: "Sub-millisecond KV cache quantization for local LLM inference engines".to_owned(),
                content: "We benchmark INT4 weight-only quantization and speculative decoding on edge devices for fast local inference.".to_owned(),
                cluster_size: 1,
                is_bookmark: false,
            },
            LocalRankCandidate {
                item_id: "c_en_global".to_owned(),
                platform: "rss".to_owned(),
                author: Some("saas_weekly".to_owned()),
                title: "How consumer AI apps price tiers across North America vs Southeast Asia".to_owned(),
                content: "Regional purchasing power parity, subscription conversion benchmarks in US, LATAM, and SEA markets.".to_owned(),
                cluster_size: 1,
                is_bookmark: false,
            },
            LocalRankCandidate {
                item_id: "c_cook".to_owned(),
                platform: "rss".to_owned(),
                author: Some("food".to_owned()),
                title: "春季家常红烧排骨怎么炖更软烂入味".to_owned(),
                content: "冷水下锅焯水去腥，加入冰糖炒糖色，小火慢炖四十分钟收汁即可。".to_owned(),
                cluster_size: 1,
                is_bookmark: false,
            },
            LocalRankCandidate {
                item_id: "c_spam".to_owned(),
                platform: "rss".to_owned(),
                author: Some("astro".to_owned()),
                title: "本周十二星座事业与财运运势全面解析".to_owned(),
                content: "白羊座金牛座双子座本周运势与幸运指南。".to_owned(),
                cluster_size: 1,
                is_bookmark: false,
            },
        ];

        let ranker = LocalSemanticRanker::new(embedder);
        let res = ranker
            .evaluate_batch(&candidates, &interests, &ProfileConfig::default(), &db, None)
            .expect("evaluate_batch");

        for r in &res {
            println!(
                "  {:<12} node={:<12} rel={:.3} (bm25={:.3} sem={:.3} rocc={:+.3}) gain={:.3} novel={:.3}",
                r.item_id,
                r.eval.matched_node,
                r.eval.is_relevant,
                r.bm25_score,
                r.semantic_score,
                r.rocchio_delta,
                r.eval.info_gain,
                r.eval.novel_topic_signal
            );
        }

        assert_eq!(res[0].eval.matched_node, "node_infer");
        assert_eq!(res[1].eval.matched_node, "node_infer");
        assert_eq!(res[2].eval.matched_node, "node_tier");
        assert!(res[0].eval.is_relevant > res[3].eval.is_relevant + 0.25);
        assert!(res[1].eval.is_relevant > res[3].eval.is_relevant + 0.15);
        assert!(res[4].rocchio_delta < -0.05, "spam should receive negative Rocchio penalty");
    }

    #[test]
    fn test_local_ranker_scores_with_only_custom_keywords() {
        let model_dir = resolve_bundled_model_dir(None, None)
            .expect("data/blink-multilingual-64M-int8 must resolve in workspace");
        let embedder = LocalEmbedder::load(&model_dir).expect("load bundled model2vec");
        let db = Database::open_in_memory().expect("db");
        let interests = InterestsConfig {
            custom_keywords: vec![InterestNode {
                id: "kw_rust_audio".to_owned(),
                name: "Rust 端侧音频转写与推理".to_owned(),
                description: "纯 Rust MP3 编码、ASR 语音转写与本地大模型推理".to_owned(),
                weight: 0.9,
                source: "user".to_owned(),
            }],
            directions: Vec::new(),
            pending_candidates: Vec::new(),
        };
        let candidates = vec![
            LocalRankCandidate {
                item_id: "c_match".to_owned(),
                platform: "rss".to_owned(),
                author: Some("dev".to_owned()),
                title: "Pure Rust MP3 audio transcription and local LLM inference pipeline"
                    .to_owned(),
                content: "Building a 16kHz MP3 speech transcription pipeline in Rust for local AI workflows."
                    .to_owned(),
                cluster_size: 1,
                is_bookmark: false,
            },
            LocalRankCandidate {
                item_id: "c_unrelated".to_owned(),
                platform: "rss".to_owned(),
                author: Some("chef".to_owned()),
                title: "春季家常红烧排骨怎么炖更软烂入味".to_owned(),
                content: "冷水下锅焯水去腥，加入冰糖炒糖色，小火慢炖四十分钟收汁。".to_owned(),
                cluster_size: 1,
                is_bookmark: false,
            },
        ];

        let ranker = LocalSemanticRanker::new(embedder);
        let res = ranker
            .evaluate_batch(&candidates, &interests, &ProfileConfig::default(), &db, None)
            .expect("evaluate_batch with only custom_keywords");

        assert_eq!(res.len(), 2);
        assert_eq!(res[0].eval.matched_node, "kw_rust_audio");
        assert!(
            res[0].eval.is_relevant > res[1].eval.is_relevant + 0.2,
            "matching candidate ({}) must beat unrelated ({})",
            res[0].eval.is_relevant,
            res[1].eval.is_relevant
        );
    }

    #[test]
    fn test_dedupe_active_search_bm25_pure_mode() {
        let db = Database::open_in_memory().expect("db");
        let existing = vec![ActiveSearchDedupItem {
            id: "db_1".to_owned(),
            platform: "hackernews".to_owned(),
            author: Some("alice".to_owned()),
            title: "DeepSeek releases sparse attention weights for local GPU inference".to_owned(),
            content: "DeepSeek released open-source sparse attention weights today, lowering memory bandwidth and improving token throughput for local GPU inference.".to_owned(),
            quality_len: 120,
        }];

        let candidates = vec![
            // Near-duplicate mirror of existing DB item -> must drop against existing "db_1".
            ActiveSearchDedupItem {
                id: "c_mirror_db".to_owned(),
                platform: "reddit".to_owned(),
                author: Some("bob".to_owned()),
                title: "DeepSeek releases sparse attention weights for local GPU inference mirror"
                    .to_owned(),
                content: "DeepSeek released open-source sparse attention weights today, lowering memory bandwidth and improving token throughput for local GPU inference on consumer cards.".to_owned(),
                quality_len: 180,
            },
            // Distinct same-topic article sharing generic keywords -> must survive.
            ActiveSearchDedupItem {
                id: "c_distinct_topic".to_owned(),
                platform: "arxiv".to_owned(),
                author: Some("carol".to_owned()),
                title: "Benchmarking KV cache quantization policies on mobile NPU inference"
                    .to_owned(),
                content: "We evaluate INT4 and FP8 KV cache compression strategies across edge NPU accelerators, comparing latency spikes, perplexity degradation, and thermal throttling.".to_owned(),
                quality_len: 160,
            },
            // Short copy of new item c_new_rich -> must drop against c_new_rich (higher quality_len wins).
            ActiveSearchDedupItem {
                id: "c_new_short".to_owned(),
                platform: "twitter".to_owned(),
                author: Some("dave".to_owned()),
                title: "OpenAI launches sandboxed Codex CLI written in Rust".to_owned(),
                content: "OpenAI launches sandboxed Codex CLI written in Rust with local file permissions and command execution.".to_owned(),
                quality_len: 140,
            },
            // Richer version of the same announcement -> must win pairwise dedup.
            ActiveSearchDedupItem {
                id: "c_new_rich".to_owned(),
                platform: "hackernews".to_owned(),
                author: Some("eve".to_owned()),
                title: "OpenAI launches sandboxed Codex CLI written in Rust".to_owned(),
                content: "OpenAI launches sandboxed Codex CLI written in Rust with local file permissions, command execution, and reproducible developer workflows.".to_owned(),
                quality_len: 210,
            },
            // Identical short title keyword phrase with totally different bodies -> must survive.
            ActiveSearchDedupItem {
                id: "c_shared_short_title_a".to_owned(),
                platform: "reddit".to_owned(),
                author: Some("frank".to_owned()),
                title: "AI Agent Architecture".to_owned(),
                content: "Comparing episodic recall graphs, BM25 lexical retrieval, and semantic reranking for autonomous software engineering agents.".to_owned(),
                quality_len: 140,
            },
            ActiveSearchDedupItem {
                id: "c_shared_short_title_b".to_owned(),
                platform: "zhihu".to_owned(),
                author: Some("grace".to_owned()),
                title: "AI Agent Architecture".to_owned(),
                content: "Securing OAuth token scoping, container network isolation, and human approval gates in enterprise deployment pipelines.".to_owned(),
                quality_len: 145,
            },
        ];

        let report = dedupe_active_search_with_embedder(&candidates, &existing, &db, None);
        assert_eq!(report.dropped_against_existing, vec![(0, "db_1".to_owned())]);
        assert_eq!(report.dropped_against_new, vec![(2, 3)]);
    }
}
