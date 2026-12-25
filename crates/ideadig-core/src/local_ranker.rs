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

use jieba_rs::Jieba;
use model2vec_rs::model::StaticModel;

use crate::db::Database;
use crate::error::{CoreError, Result};
use crate::ranking::cosine_similarity;

pub mod interest_model;
pub use interest_model::*;

/// Canonical bundled model name.
pub const BUNDLED_MODEL_NAME: &str = "blink-multilingual-64M-int8";

/// Relative resource path inside packaged desktop bundles (`resource_dir/<subpath>`).
pub const BUNDLED_MODEL_RESOURCE_SUBPATH: &str = "models/blink-multilingual-64M-int8";

/// Default maximum non-bookmark daily items promoted past local CPU ranking into hydration + P06.
pub const DEFAULT_DAILY_TOP_N: usize = 40;

pub(crate) const EMBED_BODY_MAX_CHARS: usize = 500;
pub(crate) const CORPUS_BODY_MAX_CHARS: usize = 1200;
const BM25_BODY_MAX_CHARS: usize = 800;
const ACTIVE_SEARCH_DEDUP_EMBED_COS_THRESHOLD: f64 = 0.88;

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

/// Candidate item indexed by [`Bm25FCorpus`].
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

pub(crate) fn add_weighted_tokens(target: &mut HashMap<String, f64>, text: &str, weight: f64) {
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
}

pub(crate) struct Bm25FCorpus {
    docs: Vec<Bm25FDoc>,
    idf: HashMap<String, f64>,
    avg_title_len: f64,
    avg_meta_len: f64,
    avg_body_len: f64,
    default_idf: f64,
}

impl Bm25FCorpus {
    pub(crate) fn build(candidates: &[LocalRankCandidate]) -> Self {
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
    pub(crate) fn score_norm(&self, doc_idx: usize, query: &HashMap<String, f64>) -> f64 {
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

// ---------------------------------------------------------------------------
// Vector & hashing helpers
// ---------------------------------------------------------------------------

pub(crate) fn l2_normalize_in_place(v: &mut [f32]) {
    let norm_sq: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let norm = norm_sq.sqrt();
    if norm > f64::EPSILON {
        let inv = (1.0 / norm) as f32;
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

pub(crate) fn blend_vectors(a: &[f32], wa: f32, b: &[f32], wb: f32) -> Vec<f32> {
    let len = a.len().min(b.len());
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(a[i] * wa + b[i] * wb);
    }
    l2_normalize_in_place(&mut out);
    out
}

pub(crate) fn mean_normalized_vec(vecs: &[&[f32]]) -> Option<Vec<f32>> {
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

pub(crate) fn is_zero_vec(v: &[f32]) -> bool {
    v.iter().all(|&x| x.abs() <= f32::EPSILON)
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn hash_pair(tag: &str, a: &str, b: &str) -> String {
    canonical_embedding_hash(tag, a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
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
            println!("  {label:<30} raw_cos={cos:.4}");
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
