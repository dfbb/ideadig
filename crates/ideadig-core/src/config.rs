//! Configuration models, atomic persistence, default methodology, and secret storage.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf::{HKDF_SHA256, Salt};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, Result};
use crate::paths::AppPaths;

pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_LLM_BASE_MODEL: &str = "qwen/qwen4-35b-a3b";
pub const DEFAULT_LLM_MODEL: &str = "qwen/qwen4-35b-a3b:floor";
pub const DEFAULT_ASR_BASE_MODEL: &str = "cohere/transcribe-2-nano";
pub const DEFAULT_ASR_MODEL: &str = "cohere/transcribe-2-nano:floor";
pub const CUSTOM_KEYWORDS_DIRECTION_ID: &str = "__custom_keywords__";
pub const CUSTOM_KEYWORDS_DIRECTION_NAME: &str = "自定义关键词";
pub const MAX_BOOKMARKS_HARD_CAP: usize = 500;
pub const ALL_SEARCH_PLATFORMS: [&str; 6] =
    ["twitter", "zhihu", "reddit", "hn", "arxiv", "youtube"];
pub const ALL_BOOKMARK_PLATFORMS: [&str; 4] = ["twitter", "zhihu", "weibo", "reddit"];
pub const DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR: u32 = 15;
pub const DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS: u32 = 2;
pub const ALLOWED_SCHEDULE_INTERVAL_MINS: [u32; 8] = [0, 30, 60, 120, 240, 360, 720, 1440];
pub const DEFAULT_RSS_INTERVAL_MINS: u32 = 60;
pub const DEFAULT_BOOKMARK_INTERVAL_MINS: u32 = 240;
pub const DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS: u32 = 720;
pub const DEFAULT_PREFILTER_MULTIPLIER: usize = 5;
pub const DEFAULT_RERANK_BUDGET_M: usize = 60;
pub const NO_INTERESTS_ERROR: &str =
    "尚未生成关注点，请先选择本地个人文档目录、上传写作内容或抓取社媒收藏，待关注点生成后再开始抓取";

const SECRETS_MAGIC: &[u8; 8] = b"IDGSEC01";
const SECRETS_SALT_LEN: usize = 16;
const SECRETS_KDF_INFO: &[u8] = b"ideadig-local-secrets-v1";
const SECRETS_DOMAIN: &[u8] = b"ai.ideadig.desktop.secrets";
const SECRET_OPENROUTER_TOKEN: &str = "openrouter_token";
const SECRET_TRANSLATE_API_KEY: &str = "translate_api_key";
const SECRET_ASR_API_KEY: &str = "asr_api_key";
const SECRET_LOCAL_LLM_API_KEY: &str = "local_llm_api_key";
const SECRET_LOCAL_TRANSLATE_API_KEY: &str = "local_translate_api_key";
const SECRET_LOCAL_ASR_API_KEY: &str = "local_asr_api_key";
const SECRET_DEEPLX_TOKEN: &str = "deeplx_token";

/// Default 8 thinking methodologies from Spec §2, editable by the user at `config/methodology.md`.
pub const DEFAULT_METHODOLOGY_MD: &str = r#"# 个人思维方法论（Methodology）

> 系统在分析信息、维护 LLM Wiki 与生成创作大纲时，会根据内容类型自动从中挑选 1–3 种最适用的方法，并在输出中显式标注所用方法名称与证伪条件。你可随时增删或改写本文件。

## 1. 第一性原理（First Principles）
- 剥离行业惯例、类比包装与二手叙事，回到不可再分的物理/工程/经济基本约束重新推导。
- 适用场景：架构选型、技术范式迁移、商业模式本质拆解。

## 2. 因果推理（Causal Reasoning）
- 严格区分相关性与因果性，识别混淆变量、反向因果与幸存者偏差，追问作用机制与反事实。
- 适用场景：行业趋势归因、实验数据解读、成败案例复盘。

## 3. 贝叶斯更新（Bayesian Updating）
- 把观点视为带置信度（0.0–1.0）的概率分布；面对新证据时，按似然比平滑更新先验，而非非黑即白地摇摆或固守成见。
- 适用场景：长期赛道判断、个人立场演化与信心校准。

## 4. 证伪主义（Falsificationism）
- 为每个核心主张显式写下「如果出现什么证据，则该观点不成立」；主动寻找反例与边界条件，而非只收集佐证。
- 适用场景：反对意见吸收、认知矛盾审计、高风险决策预演。

## 5. 系统思维（Systems Thinking）
- 关注要素之间的正负反馈回路、延迟效应、瓶颈转移与涌现行为，避免孤立看待局部优化。
- 适用场景：生态竞争格局、组织与产品飞轮、宏观技术演进。

## 6. 二阶思维（Second-order Thinking）
- 不止步于直接的一阶结果，继续追问「然后呢？对手、用户与供应链会如何反制？长期均衡点在哪里？」。
- 适用场景：政策/定价/平台规则变化、新技术普及后的产业链重构。

## 7. 类比推理（Analogical Reasoning）
- 在不同领域之间抽取同构的结构关系而非表面相似点，同时明确指出类比失效的边界。
- 适用场景：跨行业模式迁移、历史技术周期对照、新概念快速定位。

## 8. 组合式创新（Combinatorial Innovation）
- 观察两条原本独立演进的技术、需求或分发曲线的交汇点，识别低成本重组产生的新物种与潜在机会。
- 适用场景：新选题发掘、产品机会洞察、跨领域知识连接。
"#;

/// Reads `OPENROUTER_BASE_URL` if set and non-empty, otherwise returns `DEFAULT_OPENROUTER_BASE_URL`.
pub fn default_openrouter_base_url() -> String {
    std::env::var("OPENROUTER_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_OPENROUTER_BASE_URL.to_owned())
}

fn default_schedule_cron() -> String {
    "0 0 7 * * *".to_owned()
}

fn default_daily_time() -> String {
    "07:00".to_owned()
}

fn default_llm_model() -> String {
    DEFAULT_LLM_MODEL.to_owned()
}

fn default_asr_model() -> String {
    DEFAULT_ASR_MODEL.to_owned()
}

fn default_max_bookmarks() -> usize {
    MAX_BOOKMARKS_HARD_CAP
}

fn default_search_platforms() -> Vec<String> {
    ALL_SEARCH_PLATFORMS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

fn default_bookmark_platforms() -> Vec<String> {
    ALL_BOOKMARK_PLATFORMS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

fn default_fetch_timeout_secs() -> u64 {
    60
}

fn default_diting_auto_update() -> bool {
    true
}

fn default_free_llm_fallback_enabled() -> bool {
    true
}

fn default_free_llm_auto_discover() -> bool {
    true
}

fn default_active_search_max_per_hour() -> u32 {
    DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR
}

fn default_active_search_interval_mins() -> u32 {
    DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS
}

fn default_rss_interval_mins() -> u32 {
    DEFAULT_RSS_INTERVAL_MINS
}

fn default_bookmark_interval_mins() -> u32 {
    DEFAULT_BOOKMARK_INTERVAL_MINS
}

fn default_active_search_schedule_mins() -> u32 {
    DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS
}

fn default_rerank_budget_m() -> usize {
    DEFAULT_RERANK_BUDGET_M
}

fn default_rank_quality() -> f64 {
    0.25
}

fn default_rank_local_interest() -> f64 {
    0.30
}

fn default_rank_llm_semantic() -> f64 {
    0.25
}

fn default_rank_info_gain() -> f64 {
    0.10
}

fn default_rank_exploration() -> f64 {
    0.10
}

fn default_fb_strong() -> f64 {
    1.0
}

fn default_fb_effective_read() -> f64 {
    0.6
}

fn default_fb_weak() -> f64 {
    0.2
}

fn default_fb_not_interested() -> f64 {
    1.5
}

fn default_fb_ignored_impression() -> f64 {
    0.05
}

/// Global five-factor recommendation score weights (Spec §二.4).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct GlobalRankWeights {
    #[serde(default = "default_rank_quality")]
    pub quality: f64,
    #[serde(default = "default_rank_local_interest")]
    pub local_interest: f64,
    #[serde(default = "default_rank_llm_semantic")]
    pub llm_semantic: f64,
    #[serde(default = "default_rank_info_gain")]
    pub info_gain: f64,
    #[serde(default = "default_rank_exploration")]
    pub exploration: f64,
}

impl Default for GlobalRankWeights {
    fn default() -> Self {
        Self {
            quality: default_rank_quality(),
            local_interest: default_rank_local_interest(),
            llm_semantic: default_rank_llm_semantic(),
            info_gain: default_rank_info_gain(),
            exploration: default_rank_exploration(),
        }
    }
}

impl GlobalRankWeights {
    pub fn validate(&self) -> Result<()> {
        let values = [
            self.quality,
            self.local_interest,
            self.llm_semantic,
            self.info_gain,
            self.exploration,
        ];
        if values.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err(CoreError::InvalidInput(
                "全局推荐分权重各项必须为非负有限数".to_owned(),
            ));
        }
        let sum: f64 = values.iter().sum();
        if !sum.is_finite() || sum <= 0.0 {
            return Err(CoreError::InvalidInput(
                "全局推荐分权重之和必须大于 0".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Configurable training weights for user feedback signals (Spec §三.2).
/// Source/topic blocking is a hard filter rule and carries no training weight.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct FeedbackSignalWeights {
    #[serde(default = "default_fb_strong")]
    pub like: f64,
    #[serde(default = "default_fb_strong")]
    pub favorite: f64,
    #[serde(default = "default_fb_strong")]
    pub external_bookmark: f64,
    #[serde(default = "default_fb_effective_read")]
    pub effective_read: f64,
    #[serde(default = "default_fb_weak")]
    pub click: f64,
    #[serde(default = "default_fb_weak")]
    pub disagree: f64,
    #[serde(default = "default_fb_strong")]
    pub dislike: f64,
    #[serde(default = "default_fb_not_interested")]
    pub not_interested: f64,
    #[serde(default = "default_fb_ignored_impression")]
    pub ignored_impression: f64,
}

impl Default for FeedbackSignalWeights {
    fn default() -> Self {
        Self {
            like: default_fb_strong(),
            favorite: default_fb_strong(),
            external_bookmark: default_fb_strong(),
            effective_read: default_fb_effective_read(),
            click: default_fb_weak(),
            disagree: default_fb_weak(),
            dislike: default_fb_strong(),
            not_interested: default_fb_not_interested(),
            ignored_impression: default_fb_ignored_impression(),
        }
    }
}

impl FeedbackSignalWeights {
    pub fn validate(&self) -> Result<()> {
        let values = [
            self.like,
            self.favorite,
            self.external_bookmark,
            self.effective_read,
            self.click,
            self.disagree,
            self.dislike,
            self.not_interested,
            self.ignored_impression,
        ];
        if values.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err(CoreError::InvalidInput(
                "反馈信号权重各项必须为非负有限数".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Global recommendation budget (`K`, `M`), score weights, and feedback weights.
/// Scalar fields precede table fields for TOML serialization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecommendationConfig {
    /// Daily vector prefilter budget ceiling `K`. `None` derives `daily_max_items * 5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefilter_budget_k: Option<usize>,
    /// Daily LLM rerank candidate ceiling `M` (default `60`).
    #[serde(default = "default_rerank_budget_m")]
    pub rerank_budget_m: usize,
    // Table-serialized fields must come last for TOML serialization.
    #[serde(default)]
    pub rank_weights: GlobalRankWeights,
    #[serde(default)]
    pub feedback_weights: FeedbackSignalWeights,
}

impl Default for RecommendationConfig {
    fn default() -> Self {
        Self {
            prefilter_budget_k: None,
            rerank_budget_m: default_rerank_budget_m(),
            rank_weights: GlobalRankWeights::default(),
            feedback_weights: FeedbackSignalWeights::default(),
        }
    }
}

impl RecommendationConfig {
    pub fn effective_prefilter_budget_k(&self, daily_max_items: usize) -> usize {
        self.prefilter_budget_k
            .unwrap_or_else(|| daily_max_items.saturating_mul(DEFAULT_PREFILTER_MULTIPLIER))
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(k) = self.prefilter_budget_k
            && k == 0
        {
            return Err(CoreError::InvalidInput(
                "prefilter_budget_k 必须大于 0".to_owned(),
            ));
        }
        if self.rerank_budget_m == 0 {
            return Err(CoreError::InvalidInput(
                "rerank_budget_m 必须大于 0".to_owned(),
            ));
        }
        self.rank_weights.validate()?;
        self.feedback_weights.validate()?;
        Ok(())
    }
}

fn normalize_schedule_interval_mins(value: u32, fallback: u32) -> u32 {
    if ALLOWED_SCHEDULE_INTERVAL_MINS.contains(&value) {
        value
    } else {
        fallback
    }
}

/// Application settings stored in `<data_dir>/config/settings.toml`.
/// Strictly contains NO API keys or secrets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    #[serde(default = "default_schedule_cron")]
    pub schedule_cron: String,
    #[serde(default = "default_daily_time")]
    pub daily_time: String,
    #[serde(default = "default_openrouter_base_url")]
    pub llm_base_url: String,
    #[serde(default = "default_llm_model")]
    pub llm_model: String,
    #[serde(default = "default_max_bookmarks")]
    pub max_bookmarks_per_platform: usize,
    #[serde(default = "default_active_search_max_per_hour")]
    pub active_search_max_per_hour: u32,
    #[serde(default = "default_active_search_interval_mins")]
    pub active_search_interval_mins: u32,
    #[serde(default = "default_rss_interval_mins")]
    pub rss_interval_mins: u32,
    #[serde(default = "default_bookmark_interval_mins")]
    pub bookmark_interval_mins: u32,
    #[serde(default = "default_active_search_schedule_mins")]
    pub active_search_schedule_mins: u32,
    #[serde(default = "default_search_platforms")]
    pub enabled_search_platforms: Vec<String>,
    #[serde(default = "default_bookmark_platforms")]
    pub enabled_bookmark_platforms: Vec<String>,
    #[serde(default)]
    pub corpus_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub extra_skill_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub python_path: Option<PathBuf>,
    #[serde(default = "default_fetch_timeout_secs")]
    pub fetch_timeout_secs: u64,
    #[serde(default = "default_openrouter_base_url")]
    pub asr_base_url: String,
    #[serde(default = "default_asr_model")]
    pub asr_model: String,
    #[serde(default)]
    pub local_llm_base_url: String,
    #[serde(default)]
    pub local_llm_model: String,
    #[serde(default)]
    pub local_asr_base_url: String,
    #[serde(default)]
    pub local_asr_model: String,
    #[serde(default = "default_diting_auto_update")]
    pub diting_auto_update: bool,
    #[serde(default)]
    pub debug_recommendation_log: bool,
    #[serde(default = "default_free_llm_fallback_enabled")]
    pub free_llm_fallback_enabled: bool,
    #[serde(default = "default_free_llm_auto_discover")]
    pub free_llm_auto_discover: bool,
    #[serde(default)]
    pub deeplx_urls: Vec<String>,
    // Table-serialized fields must come last for TOML serialization.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub search_platform_profiles: BTreeMap<String, String>,
    #[serde(default)]
    pub recommendation: RecommendationConfig,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schedule_cron: default_schedule_cron(),
            daily_time: default_daily_time(),
            llm_base_url: default_openrouter_base_url(),
            llm_model: default_llm_model(),
            asr_base_url: default_openrouter_base_url(),
            asr_model: default_asr_model(),
            local_llm_base_url: String::new(),
            local_llm_model: String::new(),
            local_asr_base_url: String::new(),
            local_asr_model: String::new(),
            diting_auto_update: true,
            debug_recommendation_log: false,
            free_llm_fallback_enabled: default_free_llm_fallback_enabled(),
            free_llm_auto_discover: default_free_llm_auto_discover(),
            deeplx_urls: Vec::new(),
            search_platform_profiles: BTreeMap::new(),
            recommendation: RecommendationConfig::default(),
            max_bookmarks_per_platform: MAX_BOOKMARKS_HARD_CAP,
            active_search_max_per_hour: DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR,
            active_search_interval_mins: DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS,
            rss_interval_mins: DEFAULT_RSS_INTERVAL_MINS,
            bookmark_interval_mins: DEFAULT_BOOKMARK_INTERVAL_MINS,
            active_search_schedule_mins: DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS,
            enabled_search_platforms: default_search_platforms(),
            enabled_bookmark_platforms: default_bookmark_platforms(),
            corpus_dirs: Vec::new(),
            extra_skill_dirs: Vec::new(),
            python_path: None,
            fetch_timeout_secs: default_fetch_timeout_secs(),
        }
    }
}

impl Settings {
    /// Enforces spec hard bounds (e.g., bookmark cap `<= 500`, non-empty defaults).
    pub fn normalize(&mut self) {
        self.max_bookmarks_per_platform = self
            .max_bookmarks_per_platform
            .clamp(1, MAX_BOOKMARKS_HARD_CAP);
        self.active_search_max_per_hour = self.active_search_max_per_hour.clamp(1, 500);
        self.active_search_interval_mins = self.active_search_interval_mins.min(60);
        self.rss_interval_mins =
            normalize_schedule_interval_mins(self.rss_interval_mins, DEFAULT_RSS_INTERVAL_MINS);
        self.bookmark_interval_mins = normalize_schedule_interval_mins(
            self.bookmark_interval_mins,
            DEFAULT_BOOKMARK_INTERVAL_MINS,
        );
        self.active_search_schedule_mins = normalize_schedule_interval_mins(
            self.active_search_schedule_mins,
            DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS,
        );
        if self.llm_base_url.trim().is_empty() {
            self.llm_base_url = DEFAULT_OPENROUTER_BASE_URL.to_owned();
        } else {
            self.llm_base_url = self.llm_base_url.trim().trim_end_matches('/').to_owned();
        }
        self.llm_model = ensure_openrouter_floor_model(&self.llm_base_url, &self.llm_model);
        if self.asr_base_url.trim().is_empty() {
            self.asr_base_url = DEFAULT_OPENROUTER_BASE_URL.to_owned();
        } else {
            self.asr_base_url = self.asr_base_url.trim().trim_end_matches('/').to_owned();
        }
        self.asr_model = ensure_openrouter_floor_asr_model(&self.asr_base_url, &self.asr_model);

        self.local_llm_base_url = self
            .local_llm_base_url
            .trim()
            .trim_end_matches('/')
            .to_owned();
        self.local_llm_model = self.local_llm_model.trim().to_owned();
        if !self.local_llm_base_url.is_empty() && is_openrouter_origin(&self.local_llm_base_url) {
            self.local_llm_model =
                ensure_openrouter_floor_model(&self.local_llm_base_url, &self.local_llm_model);
        }

        self.local_asr_base_url = self
            .local_asr_base_url
            .trim()
            .trim_end_matches('/')
            .to_owned();
        self.local_asr_model = self.local_asr_model.trim().to_owned();
        if !self.local_asr_base_url.is_empty() && is_openrouter_origin(&self.local_asr_base_url) {
            self.local_asr_model =
                ensure_openrouter_floor_asr_model(&self.local_asr_base_url, &self.local_asr_model);
        }

        self.deeplx_urls = self
            .deeplx_urls
            .iter()
            .map(|u| u.trim().trim_end_matches('/').to_owned())
            .filter(|u| !u.is_empty())
            .collect();

        if self.fetch_timeout_secs == 0 {
            self.fetch_timeout_secs = default_fetch_timeout_secs();
        }
    }

    pub fn has_local_llm(&self) -> bool {
        !self.local_llm_base_url.trim().is_empty() && !self.local_llm_model.trim().is_empty()
    }

    pub fn has_local_asr(&self) -> bool {
        !self.local_asr_base_url.trim().is_empty() && !self.local_asr_model.trim().is_empty()
    }
}

/// Authoritative personal cognitive profile stored in `<data_dir>/config/profile.yaml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProfileConfig {
    #[serde(default)]
    pub worldview: Vec<WorldviewItem>,
    #[serde(default)]
    pub stances: Vec<StanceItem>,
    #[serde(default)]
    pub criteria: Vec<CriterionItem>,
    #[serde(default)]
    pub writing_style: WritingStyle,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorldviewItem {
    pub id: String,
    pub statement: String,
    #[serde(default)]
    pub source_doc_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StanceItem {
    pub id: String,
    pub position: String,
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    #[serde(default)]
    pub source_doc_ids: Vec<String>,
}

fn default_confidence() -> f64 {
    0.75
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CriterionItem {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub source_doc_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WritingStyle {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tone: String,
    #[serde(default)]
    pub structure_rules: Vec<String>,
    #[serde(default)]
    pub ppt_rules: Vec<String>,
    #[serde(default)]
    pub samples: Vec<WritingSample>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WritingSample {
    pub doc_id: String,
    pub excerpt: String,
}

/// Two-level hierarchical interest tree stored in `<data_dir>/config/interests.yaml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct InterestsConfig {
    #[serde(default)]
    pub custom_keywords: Vec<InterestNode>,
    #[serde(default)]
    pub directions: Vec<Direction>,
    #[serde(default)]
    pub pending_candidates: Vec<PendingInterestCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Direction {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_weight")]
    pub weight: f64,
    #[serde(default)]
    pub nodes: Vec<InterestNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterestNode {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_weight")]
    pub weight: f64,
    #[serde(default = "default_node_source")]
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingInterestCandidate {
    pub id: String,
    #[serde(default)]
    pub suggested_direction_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub source_item_id: Option<String>,
    #[serde(default)]
    pub created_at: String,
}

fn default_weight() -> f64 {
    0.75
}

fn default_node_source() -> String {
    "seed".to_owned()
}

impl InterestsConfig {
    /// Returns `true` when at least one interest node exists across custom keywords or directions.
    pub fn has_interest_nodes(&self) -> bool {
        !self.custom_keywords.is_empty() || self.directions.iter().any(|dir| !dir.nodes.is_empty())
    }

    pub fn all_nodes(&self) -> Vec<&InterestNode> {
        self.custom_keywords
            .iter()
            .chain(self.directions.iter().flat_map(|dir| dir.nodes.iter()))
            .collect()
    }

    pub fn find_node(&self, node_id: &str) -> Option<&InterestNode> {
        self.custom_keywords
            .iter()
            .chain(self.directions.iter().flat_map(|dir| dir.nodes.iter()))
            .find(|node| node.id == node_id)
    }

    pub fn find_node_mut(&mut self, node_id: &str) -> Option<&mut InterestNode> {
        self.custom_keywords
            .iter_mut()
            .chain(
                self.directions
                    .iter_mut()
                    .flat_map(|dir| dir.nodes.iter_mut()),
            )
            .find(|node| node.id == node_id)
    }

    /// Returns up to `limit` highest-weight interest nodes sorted descending by weight.
    pub fn top_nodes(&self, limit: usize) -> Vec<&InterestNode> {
        let mut nodes = self.all_nodes();
        nodes.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.id.cmp(&b.id)));
        nodes.truncate(limit);
        nodes
    }
}

/// Normalizes search platform aliases to canonical configuration keys.
pub fn normalize_search_platform(platform: &str) -> String {
    match platform.trim().to_ascii_lowercase().as_str() {
        "x" => "twitter".to_owned(),
        "hn" | "hacker_news" => "hackernews".to_owned(),
        other => other.to_owned(),
    }
}

/// Atomically writes `content` to `path` via a sibling temporary file + rename.
pub fn write_file_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config"),
        Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, content)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

pub fn load_settings(paths: &AppPaths) -> Result<Settings> {
    let path = paths.settings_path();
    if !path.exists() {
        let mut s = Settings::default();
        s.normalize();
        return Ok(s);
    }
    let raw = fs::read_to_string(&path)?;
    let mut settings: Settings = toml::from_str(&raw)?;
    settings.normalize();
    Ok(settings)
}

pub fn save_settings(paths: &AppPaths, settings: &Settings) -> Result<()> {
    let mut normalized = settings.clone();
    normalized.normalize();
    normalized.recommendation.validate()?;
    let encoded = toml::to_string_pretty(&normalized)?;
    write_file_atomic(&paths.settings_path(), &encoded)
}

pub fn load_profile(paths: &AppPaths) -> Result<ProfileConfig> {
    let path = paths.profile_path();
    if !path.exists() {
        return Ok(ProfileConfig::default());
    }
    let raw = fs::read_to_string(&path)?;
    if raw.trim().is_empty() {
        return Ok(ProfileConfig::default());
    }
    Ok(serde_yaml::from_str(&raw)?)
}

pub fn save_profile(paths: &AppPaths, profile: &ProfileConfig) -> Result<()> {
    let encoded = serde_yaml::to_string(profile)?;
    write_file_atomic(&paths.profile_path(), &encoded)
}

fn interests_io_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

fn load_interests_unlocked(paths: &AppPaths) -> Result<InterestsConfig> {
    let path = paths.interests_path();
    if !path.exists() {
        return Ok(InterestsConfig::default());
    }
    let raw = fs::read_to_string(&path)?;
    if raw.trim().is_empty() {
        return Ok(InterestsConfig::default());
    }
    Ok(serde_yaml::from_str(&raw)?)
}

fn save_interests_unlocked(paths: &AppPaths, interests: &InterestsConfig) -> Result<()> {
    let encoded = serde_yaml::to_string(interests)?;
    write_file_atomic(&paths.interests_path(), &encoded)
}

pub fn load_interests(paths: &AppPaths) -> Result<InterestsConfig> {
    let _guard = interests_io_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    load_interests_unlocked(paths)
}

pub fn save_interests(paths: &AppPaths, interests: &InterestsConfig) -> Result<()> {
    let _guard = interests_io_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    save_interests_unlocked(paths, interests)
}

/// Atomically loads, mutates, and (when `f` returns `(true, out)`) persists `interests.yaml`
/// under the process-wide `interests.yaml` mutex so concurrent background tracks never
/// overwrite each other's weight or candidate updates.
pub fn update_interests<R, F>(paths: &AppPaths, f: F) -> Result<R>
where
    F: FnOnce(&mut InterestsConfig) -> (bool, R),
{
    let _guard = interests_io_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut cfg = load_interests_unlocked(paths)?;
    let (changed, out) = f(&mut cfg);
    if changed {
        save_interests_unlocked(paths, &cfg)?;
    }
    Ok(out)
}

pub fn load_methodology(paths: &AppPaths) -> Result<String> {
    let path = paths.methodology_path();
    if !path.exists() {
        return Ok(DEFAULT_METHODOLOGY_MD.to_owned());
    }
    Ok(fs::read_to_string(&path)?)
}

pub fn save_methodology(paths: &AppPaths, markdown: &str) -> Result<()> {
    write_file_atomic(&paths.methodology_path(), markdown)
}

/// Ensures default config files exist on disk without overwriting user edits.
pub fn ensure_default_configs(paths: &AppPaths) -> Result<()> {
    paths.ensure_dirs()?;
    if !paths.settings_path().exists() {
        save_settings(paths, &Settings::default())?;
    }
    if !paths.profile_path().exists() {
        save_profile(paths, &ProfileConfig::default())?;
    }
    if !paths.interests_path().exists() {
        save_interests(paths, &InterestsConfig::default())?;
    }
    if !paths.methodology_path().exists() {
        save_methodology(paths, DEFAULT_METHODOLOGY_MD)?;
    }
    Ok(())
}

fn local_key_material() -> Vec<u8> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    let mut material = Vec::with_capacity(SECRETS_DOMAIN.len() + 1 + home.len());
    material.extend_from_slice(SECRETS_DOMAIN);
    material.push(0);
    material.extend_from_slice(home.as_bytes());
    material
}

fn derive_cipher_key(salt_bytes: &[u8]) -> Result<LessSafeKey> {
    let salt = Salt::new(HKDF_SHA256, salt_bytes);
    let ikm = local_key_material();
    let prk = salt.extract(&ikm);
    let okm = prk
        .expand(&[SECRETS_KDF_INFO], &AES_256_GCM)
        .map_err(|_| CoreError::SecretStore("failed to expand encryption key".to_owned()))?;
    let mut key_bytes = [0u8; 32];
    okm.fill(&mut key_bytes)
        .map_err(|_| CoreError::SecretStore("failed to derive AES-256 key".to_owned()))?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
        .map_err(|_| CoreError::SecretStore("failed to construct AES-256-GCM key".to_owned()))?;
    key_bytes.fill(0);
    Ok(LessSafeKey::new(unbound))
}

fn encrypt_secrets_map(map: &BTreeMap<String, String>) -> Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let mut salt = [0u8; SECRETS_SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut salt)
        .map_err(|_| CoreError::SecretStore("failed to generate random salt".to_owned()))?;
    rng.fill(&mut nonce_bytes)
        .map_err(|_| CoreError::SecretStore("failed to generate random nonce".to_owned()))?;

    let aad_len = SECRETS_MAGIC.len() + SECRETS_SALT_LEN;
    let mut out = Vec::with_capacity(aad_len + NONCE_LEN + 128);
    out.extend_from_slice(SECRETS_MAGIC);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce_bytes);

    let cipher = derive_cipher_key(&salt)?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut plaintext = serde_json::to_vec(map)?;
    cipher
        .seal_in_place_append_tag(nonce, Aad::from(&out[..aad_len]), &mut plaintext)
        .map_err(|_| CoreError::SecretStore("AES-256-GCM encryption failed".to_owned()))?;
    out.extend_from_slice(&plaintext);
    Ok(out)
}

fn decrypt_secrets_map(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    let aad_len = SECRETS_MAGIC.len() + SECRETS_SALT_LEN;
    let header_len = aad_len + NONCE_LEN;
    if bytes.len() < header_len + AES_256_GCM.tag_len() {
        return Err(CoreError::SecretStore(
            "encrypted secrets file is truncated".to_owned(),
        ));
    }
    if &bytes[..SECRETS_MAGIC.len()] != SECRETS_MAGIC {
        return Err(CoreError::SecretStore(
            "unrecognized encrypted secrets file header".to_owned(),
        ));
    }
    let salt = &bytes[SECRETS_MAGIC.len()..aad_len];
    let nonce_bytes = &bytes[aad_len..header_len];
    let cipher = derive_cipher_key(salt)?;
    let nonce = Nonce::try_assume_unique_for_key(nonce_bytes)
        .map_err(|_| CoreError::SecretStore("invalid AES-256-GCM nonce".to_owned()))?;
    let mut buf = bytes[header_len..].to_vec();
    let plaintext = cipher
        .open_in_place(nonce, Aad::from(&bytes[..aad_len]), &mut buf)
        .map_err(|_| CoreError::SecretStore("AES-256-GCM decryption/auth failed".to_owned()))?;
    serde_json::from_slice(plaintext)
        .map_err(|e| CoreError::SecretStore(format!("corrupt decrypted secrets payload: {e}")))
}

fn write_secret_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("secrets"),
        Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

#[derive(Debug, Clone)]
enum SecretBackend {
    EncryptedFile {
        path: PathBuf,
        cache: Arc<Mutex<Option<BTreeMap<String, String>>>>,
    },
    Memory(Arc<Mutex<BTreeMap<String, String>>>),
    EnvOnly,
}

/// Secret store backed by a local AES-256-GCM encrypted file (`config/secrets.enc`)
/// with environment-variable fallback.
/// Tests can construct `SecretStore::in_memory()` or `SecretStore::env_only()`.
#[derive(Debug, Clone)]
pub struct SecretStore {
    backend: SecretBackend,
}

impl Default for SecretStore {
    fn default() -> Self {
        Self::encrypted_file(AppPaths::new(AppPaths::default_user_dir()).secrets_path())
    }
}

impl SecretStore {
    /// Uses a local AES-256-GCM encrypted file at `path` with environment-variable fallback
    /// (`OPENROUTER_TOKEN`, `OPENROUTER_ASR_API_KEY`, `DEEPLX_TOKEN`).
    pub fn encrypted_file(path: impl Into<PathBuf>) -> Self {
        Self {
            backend: SecretBackend::EncryptedFile {
                path: path.into(),
                cache: Arc::new(Mutex::new(None)),
            },
        }
    }

    /// Reads secrets exclusively from process environment variables (no disk I/O).
    pub fn env_only() -> Self {
        Self {
            backend: SecretBackend::EnvOnly,
        }
    }

    /// Uses an in-memory map with environment-variable fallback (ideal for tests).
    pub fn in_memory() -> Self {
        Self {
            backend: SecretBackend::Memory(Arc::new(Mutex::new(BTreeMap::new()))),
        }
    }

    /// Reads and decrypts a local secrets file directly, returning an error if unreadable or tampered.
    pub fn load_encrypted_file(path: &Path) -> Result<BTreeMap<String, String>> {
        let bytes = fs::read(path)?;
        decrypt_secrets_map(&bytes)
    }

    fn ensure_file_cache<'a>(
        path: &Path,
        guard: &'a mut Option<BTreeMap<String, String>>,
    ) -> Result<&'a mut BTreeMap<String, String>> {
        if guard.is_none() {
            let loaded = match fs::read(path) {
                Ok(bytes) => decrypt_secrets_map(&bytes)?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                Err(err) => return Err(err.into()),
            };
            *guard = Some(loaded);
        }
        Ok(guard.as_mut().expect("secret cache initialized"))
    }

    fn get_secret(&self, key: &str, env_var: &str) -> Option<String> {
        let stored = match &self.backend {
            SecretBackend::EncryptedFile { path, cache } => cache.lock().ok().and_then(|mut guard| {
                match Self::ensure_file_cache(path, &mut guard) {
                    Ok(map) => map.get(key).cloned(),
                    Err(err) => {
                        tracing::warn!(
                            "failed to load local secrets file {}: {err}",
                            path.display()
                        );
                        None
                    }
                }
            }),
            SecretBackend::Memory(map) => map.lock().ok().and_then(|guard| guard.get(key).cloned()),
            SecretBackend::EnvOnly => None,
        };

        if let Some(val) = stored.filter(|s| !s.trim().is_empty()) {
            return Some(val);
        }

        std::env::var(env_var)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn set_secret(&self, key: &str, value: &str) -> Result<()> {
        match &self.backend {
            SecretBackend::EncryptedFile { path, cache } => {
                let mut guard = cache
                    .lock()
                    .map_err(|_| CoreError::SecretStore("secret store lock poisoned".to_owned()))?;
                let mut next = Self::ensure_file_cache(path, &mut guard)?.clone();
                next.insert(key.to_owned(), value.to_owned());
                let encrypted = encrypt_secrets_map(&next)?;
                write_secret_file_atomic(path, &encrypted)?;
                *guard = Some(next);
                Ok(())
            }
            SecretBackend::Memory(map) => {
                let mut guard = map
                    .lock()
                    .map_err(|_| CoreError::SecretStore("secret store lock poisoned".to_owned()))?;
                guard.insert(key.to_owned(), value.to_owned());
                Ok(())
            }
            SecretBackend::EnvOnly => Err(CoreError::SecretStore(
                "cannot persist secret in env-only mode".to_owned(),
            )),
        }
    }

    fn delete_secret(&self, key: &str) -> Result<()> {
        match &self.backend {
            SecretBackend::EncryptedFile { path, cache } => {
                let mut guard = cache
                    .lock()
                    .map_err(|_| CoreError::SecretStore("secret store lock poisoned".to_owned()))?;
                let mut next = Self::ensure_file_cache(path, &mut guard)?.clone();
                next.remove(key);
                let encrypted = encrypt_secrets_map(&next)?;
                write_secret_file_atomic(path, &encrypted)?;
                *guard = Some(next);
                Ok(())
            }
            SecretBackend::Memory(map) => {
                let mut guard = map
                    .lock()
                    .map_err(|_| CoreError::SecretStore("secret store lock poisoned".to_owned()))?;
                guard.remove(key);
                Ok(())
            }
            SecretBackend::EnvOnly => Ok(()),
        }
    }

    pub fn get_openrouter_token(&self) -> Option<String> {
        self.get_secret(SECRET_OPENROUTER_TOKEN, "OPENROUTER_TOKEN")
    }

    pub fn set_openrouter_token(&self, token: &str) -> Result<()> {
        self.set_secret(SECRET_OPENROUTER_TOKEN, token)
    }

    pub fn delete_openrouter_token(&self) -> Result<()> {
        self.delete_secret(SECRET_OPENROUTER_TOKEN)
    }

    pub fn get_asr_api_key(&self) -> Option<String> {
        self.get_secret(SECRET_ASR_API_KEY, "OPENROUTER_ASR_API_KEY")
    }

    pub fn set_asr_api_key(&self, api_key: &str) -> Result<()> {
        self.set_secret(SECRET_ASR_API_KEY, api_key)
    }

    pub fn delete_asr_api_key(&self) -> Result<()> {
        self.delete_secret(SECRET_ASR_API_KEY)
    }

    pub fn get_local_llm_api_key(&self) -> Option<String> {
        self.get_secret(SECRET_LOCAL_LLM_API_KEY, "LOCAL_LLM_API_KEY")
    }

    pub fn set_local_llm_api_key(&self, api_key: &str) -> Result<()> {
        self.set_secret(SECRET_LOCAL_LLM_API_KEY, api_key)
    }

    pub fn delete_local_llm_api_key(&self) -> Result<()> {
        self.delete_secret(SECRET_LOCAL_LLM_API_KEY)
    }

    pub fn get_local_asr_api_key(&self) -> Option<String> {
        self.get_secret(SECRET_LOCAL_ASR_API_KEY, "LOCAL_ASR_API_KEY")
    }

    pub fn set_local_asr_api_key(&self, api_key: &str) -> Result<()> {
        self.set_secret(SECRET_LOCAL_ASR_API_KEY, api_key)
    }

    pub fn delete_local_asr_api_key(&self) -> Result<()> {
        self.delete_secret(SECRET_LOCAL_ASR_API_KEY)
    }

    pub fn get_deeplx_token(&self) -> Option<String> {
        self.get_secret(SECRET_DEEPLX_TOKEN, "DEEPLX_TOKEN")
    }

    pub fn set_deeplx_token(&self, token: &str) -> Result<()> {
        self.set_secret(SECRET_DEEPLX_TOKEN, token)
    }

    pub fn delete_deeplx_token(&self) -> Result<()> {
        self.delete_secret(SECRET_DEEPLX_TOKEN)
    }

    /// Removes legacy cloud and local translate API keys from the secret store.
    /// Retained long-term so host save paths stay independent of deprecated delete methods.
    pub fn purge_legacy_translate_keys(&self) -> Result<()> {
        match &self.backend {
            SecretBackend::EncryptedFile { path, cache } => {
                let mut guard = cache
                    .lock()
                    .map_err(|_| CoreError::SecretStore("secret store lock poisoned".to_owned()))?;
                let mut next = Self::ensure_file_cache(path, &mut guard)?.clone();
                let removed_cloud = next.remove(SECRET_TRANSLATE_API_KEY).is_some();
                let removed_local = next.remove(SECRET_LOCAL_TRANSLATE_API_KEY).is_some();
                if removed_cloud || removed_local {
                    let encrypted = encrypt_secrets_map(&next)?;
                    write_secret_file_atomic(path, &encrypted)?;
                    *guard = Some(next);
                }
                Ok(())
            }
            SecretBackend::Memory(map) => {
                let mut guard = map
                    .lock()
                    .map_err(|_| CoreError::SecretStore("secret store lock poisoned".to_owned()))?;
                guard.remove(SECRET_TRANSLATE_API_KEY);
                guard.remove(SECRET_LOCAL_TRANSLATE_API_KEY);
                Ok(())
            }
            SecretBackend::EnvOnly => Ok(()),
        }
    }

    /// Resolves OpenRouter base URL from configured setting or `OPENROUTER_BASE_URL` env fallback.
    pub fn resolve_openrouter_base_url(configured: Option<&str>) -> String {
        if let Some(url) = configured
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty())
        {
            return url.to_owned();
        }
        default_openrouter_base_url()
    }
}

/// Authoritative schema for RSS rows in `sources.config_json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssSourceConfig {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub xml_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_route: Option<String>,
}

/// Parses an RSS `sources.config_json` payload, falling back to legacy `url` for `xml_url`
/// and to `xml_url` when `title` is empty.
pub fn parse_rss_source_config(raw: &str) -> RssSourceConfig {
    let parsed: serde_json::Value = serde_json::from_str(raw).unwrap_or(serde_json::Value::Null);
    let xml_url = parsed
        .get("xml_url")
        .or_else(|| parsed.get("url"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let title = parsed
        .get("title")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| xml_url.clone());
    let html_url = parsed
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let profile_route = parsed
        .get("profile_route")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    RssSourceConfig {
        title,
        xml_url,
        html_url,
        profile_route,
    }
}

/// Encodes an [`RssSourceConfig`] into canonical `sources.config_json` format.
pub fn encode_rss_source_config(cfg: &RssSourceConfig) -> String {
    let normalized = RssSourceConfig {
        title: cfg.title.clone(),
        xml_url: cfg.xml_url.clone(),
        html_url: cfg
            .html_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        profile_route: cfg
            .profile_route
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    serde_json::to_string(&normalized).expect("RssSourceConfig JSON serialization is infallible")
}

/// Splits comma- or newline-delimited DeepLX endpoint lists and drops empty entries.
pub fn split_deeplx_urls(raw: &[String]) -> Vec<String> {
    raw.iter()
        .flat_map(|s| s.split([',', '\n']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Returns `true` iff `candidates` is non-empty and every URL shares `(scheme, host, port)`
/// with at least one URL in `saved`.
pub fn all_urls_share_origin_with(candidates: &[String], saved: &[String]) -> bool {
    !candidates.is_empty()
        && candidates
            .iter()
            .all(|cand| saved.iter().any(|prev| same_url_origin(cand, prev)))
}

/// Compares the `(scheme, host, port)` origin of two URLs without falling back to substring checks.
pub fn same_url_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a.trim()), url::Url::parse(b.trim())) {
        (Ok(ua), Ok(ub)) => {
            ua.host_str().is_some()
                && ua.scheme() == ub.scheme()
                && ua.host_str() == ub.host_str()
                && ua.port_or_known_default() == ub.port_or_known_default()
        }
        _ => false,
    }
}

/// Returns `true` iff `raw` parses as an HTTPS/HTTP origin on `openrouter.ai` (default port).
pub fn is_openrouter_origin(raw: &str) -> bool {
    same_url_origin(raw, "https://openrouter.ai")
}

/// Appends `:floor` by default when `base_url` points to OpenRouter (`openrouter.ai`) and `model`
/// does not already specify a variant suffix (`:...`) or OpenRouter meta-router (`openrouter/auto`).
pub fn ensure_openrouter_floor_model(base_url: &str, model: &str) -> String {
    let trimmed = model.trim();
    if is_openrouter_origin(base_url) {
        if trimmed.is_empty() {
            return DEFAULT_LLM_MODEL.to_owned();
        }
        if !trimmed.contains(':')
            && !trimmed.eq_ignore_ascii_case("openrouter/auto")
            && !trimmed.eq_ignore_ascii_case("auto")
            && !trimmed.eq_ignore_ascii_case("openrouter/free")
        {
            return format!("{trimmed}:floor");
        }
        trimmed.to_owned()
    } else if trimmed.is_empty() {
        DEFAULT_LLM_BASE_MODEL.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Appends `:floor` by default for OpenRouter ASR model IDs when `base_url` points to OpenRouter.
pub fn ensure_openrouter_floor_asr_model(base_url: &str, model: &str) -> String {
    let trimmed = model.trim();
    if is_openrouter_origin(base_url) {
        if trimmed.is_empty() {
            return DEFAULT_ASR_MODEL.to_owned();
        }
        if !trimmed.contains(':') {
            return format!("{trimmed}:floor");
        }
        trimmed.to_owned()
    } else if trimmed.is_empty() {
        DEFAULT_ASR_BASE_MODEL.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Resolves the effective API key for OpenRouter ASR without sending keys across origins.
/// Returns `(api_key, is_dedicated_key)`.
pub fn resolve_asr_api_key(
    settings: &Settings,
    secrets: &SecretStore,
) -> Result<(Option<String>, bool)> {
    if let Some(dedicated) = secrets.get_asr_api_key() {
        return Ok((Some(dedicated), true));
    }
    if !is_openrouter_origin(&settings.asr_base_url) {
        return Ok((None, false));
    }
    if same_url_origin(&settings.asr_base_url, &settings.llm_base_url)
        && let Some(primary) = secrets.get_openrouter_token()
    {
        return Ok((Some(primary), false));
    }
    Ok((None, false))
}

/// Resolves the effective API key for the local ASR endpoint.
/// Prefers `local_asr_api_key`, otherwise reuses `local_llm_api_key` when sharing the same origin.
pub fn resolve_local_asr_api_key(
    settings: &Settings,
    secrets: &SecretStore,
) -> Result<(Option<String>, bool)> {
    if let Some(dedicated) = secrets.get_local_asr_api_key() {
        return Ok((Some(dedicated), true));
    }
    if same_url_origin(&settings.local_asr_base_url, &settings.local_llm_base_url)
        && let Some(local_llm_key) = secrets.get_local_llm_api_key()
    {
        return Ok((Some(local_llm_key), false));
    }
    Ok((None, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settings_toml_roundtrip_and_ignores_legacy_jev_tables() {
        let mut settings = Settings {
            llm_base_url: "http://127.0.0.1:30000/v1/".to_owned(),
            llm_model: "local-main".to_owned(),
            asr_base_url: "https://openrouter.ai/api/v1/".to_owned(),
            asr_model: DEFAULT_ASR_MODEL.to_owned(),
            ..Settings::default()
        };
        settings.normalize();
        assert_eq!(settings.llm_base_url, "http://127.0.0.1:30000/v1");
        assert_eq!(settings.asr_base_url, "https://openrouter.ai/api/v1");
        assert_eq!(settings.asr_model, DEFAULT_ASR_MODEL);

        let encoded = toml::to_string_pretty(&settings).expect("toml serialize must succeed");
        let decoded: Settings = toml::from_str(&encoded).expect("toml deserialize");
        assert_eq!(decoded, settings);

        let legacy = format!(
            "{encoded}\n[jev_mode]\nkind = \"open_router_decisions\"\nbase_url = \"https://openrouter.ai/api/v1\"\nmodel = \"cloudflare/clef-flash\"\n\n[local_jev_mode]\nkind = \"local_cpu\"\nmodel_name = \"blink\"\n"
        );
        let from_legacy: Settings = toml::from_str(&legacy).expect("legacy TOML must deserialize");
        assert_eq!(from_legacy, settings);
    }

    #[test]
    fn test_ensure_openrouter_floor_model_routing() {
        assert_eq!(
            ensure_openrouter_floor_model("https://openrouter.ai/api/v1", "meta-llama/llama-3.3-70b-instruct"),
            "meta-llama/llama-3.3-70b-instruct:floor"
        );
        assert_eq!(
            ensure_openrouter_floor_model("https://openrouter.ai/api/v1", "meta-llama/llama-3.3-70b-instruct:floor"),
            "meta-llama/llama-3.3-70b-instruct:floor"
        );
        assert_eq!(
            ensure_openrouter_floor_model("https://openrouter.ai/api/v1", "deepseek/deepseek-r1:free"),
            "deepseek/deepseek-r1:free"
        );
        assert_eq!(
            ensure_openrouter_floor_model("https://openrouter.ai/api/v1", "openrouter/auto"),
            "openrouter/auto"
        );
        assert_eq!(
            ensure_openrouter_floor_model("https://api.siliconflow.cn/v1", "deepseek-ai/DeepSeek-V4-Flash"),
            "deepseek-ai/DeepSeek-V4-Flash"
        );
        assert_eq!(
            ensure_openrouter_floor_asr_model("https://openrouter.ai/api/v1", "cohere/transcribe-2-nano"),
            "cohere/transcribe-2-nano:floor"
        );
    }

    #[test]
    fn test_resolve_asr_api_key_no_cross_domain_leak() {
        let secrets = SecretStore::in_memory();
        secrets
            .set_openrouter_token("primary-local-key")
            .expect("set primary");

        // Primary on local proxy, ASR on different domain -> must NOT leak primary key.
        let mut settings = Settings {
            llm_base_url: "http://127.0.0.1:30000/v1".to_owned(),
            asr_base_url: "https://openrouter.ai/api/v1".to_owned(),
            ..Settings::default()
        };
        assert_eq!(
            resolve_asr_api_key(&settings, &secrets).unwrap(),
            (None, false)
        );

        // Origin check must reject query-string spoofing.
        settings.asr_base_url = "https://thirdparty-asr.example.com/v1?ref=openrouter.ai".to_owned();
        assert_eq!(
            resolve_asr_api_key(&settings, &secrets).unwrap(),
            (None, false)
        );

        // Same OpenRouter origin without dedicated ASR key reuses primary key.
        settings.llm_base_url = "https://openrouter.ai/api/v1".to_owned();
        settings.asr_base_url = "https://openrouter.ai/api/v1".to_owned();
        assert_eq!(
            resolve_asr_api_key(&settings, &secrets).unwrap(),
            (Some("primary-local-key".to_owned()), false)
        );

        // Dedicated ASR key takes priority over primary key reuse.
        secrets.set_asr_api_key("or-asr-key").expect("set asr");
        assert_eq!(
            resolve_asr_api_key(&settings, &secrets).unwrap(),
            (Some("or-asr-key".to_owned()), true)
        );
    }

    #[test]
    fn purge_legacy_translate_keys_removes_encrypted_legacy_keys_and_keeps_others() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets_path = AppPaths::new(dir.path()).secrets_path();

        let mut seeded = BTreeMap::new();
        seeded.insert(SECRET_OPENROUTER_TOKEN.to_owned(), "sk-llm-keep-123".to_owned());
        seeded.insert(SECRET_TRANSLATE_API_KEY.to_owned(), "legacy-cloud-tr".to_owned());
        seeded.insert(SECRET_LOCAL_TRANSLATE_API_KEY.to_owned(), "legacy-local-tr".to_owned());
        seeded.insert(SECRET_DEEPLX_TOKEN.to_owned(), "dlx-secret-token-999".to_owned());
        let encrypted = encrypt_secrets_map(&seeded).expect("encrypt seeded map");
        write_secret_file_atomic(&secrets_path, &encrypted).expect("write seeded secrets");

        let reopened = SecretStore::encrypted_file(&secrets_path);
        reopened
            .purge_legacy_translate_keys()
            .expect("purge legacy translate keys");
        let decrypted = SecretStore::load_encrypted_file(&secrets_path).expect("decrypt");
        assert!(!decrypted.contains_key(SECRET_TRANSLATE_API_KEY));
        assert!(!decrypted.contains_key(SECRET_LOCAL_TRANSLATE_API_KEY));
        assert_eq!(
            decrypted.get(SECRET_OPENROUTER_TOKEN).map(String::as_str),
            Some("sk-llm-keep-123")
        );
        assert_eq!(
            decrypted.get(SECRET_DEEPLX_TOKEN).map(String::as_str),
            Some("dlx-secret-token-999")
        );

        let mut mem_map = BTreeMap::new();
        mem_map.insert(SECRET_TRANSLATE_API_KEY.to_owned(), "mem-old-cloud".to_owned());
        mem_map.insert(SECRET_LOCAL_TRANSLATE_API_KEY.to_owned(), "mem-old-local".to_owned());
        mem_map.insert(SECRET_DEEPLX_TOKEN.to_owned(), "mem-dlx".to_owned());
        let mem_arc = Arc::new(Mutex::new(mem_map));
        let mem = SecretStore {
            backend: SecretBackend::Memory(Arc::clone(&mem_arc)),
        };
        mem.purge_legacy_translate_keys().expect("mem purge");
        let remaining = mem_arc.lock().expect("lock").clone();
        assert!(!remaining.contains_key(SECRET_TRANSLATE_API_KEY));
        assert!(!remaining.contains_key(SECRET_LOCAL_TRANSLATE_API_KEY));
        assert_eq!(remaining.get(SECRET_DEEPLX_TOKEN).map(String::as_str), Some("mem-dlx"));
    }

    #[test]
    fn test_interests_config_custom_keywords_methods() {
        let cfg = InterestsConfig {
            custom_keywords: vec![InterestNode {
                id: "kw_custom_1".to_owned(),
                name: "端侧推理".to_owned(),
                description: "本地量化部署".to_owned(),
                weight: 0.9,
                source: "user".to_owned(),
            }],
            directions: Vec::new(),
            pending_candidates: Vec::new(),
        };
        assert!(cfg.has_interest_nodes());
        assert_eq!(cfg.all_nodes().len(), 1);
        assert_eq!(
            cfg.find_node("kw_custom_1").map(|n| n.name.as_str()),
            Some("端侧推理")
        );
        assert!((cfg.find_node("kw_custom_1").unwrap().weight - 0.9).abs() < 1e-9);
        assert_eq!(cfg.top_nodes(5).len(), 1);
        assert_eq!(cfg.top_nodes(5)[0].id, "kw_custom_1");

        // Old YAML without custom_keywords deserializes cleanly to empty vec.
        let legacy: InterestsConfig =
            serde_yaml::from_str("directions: []\npending_candidates: []\n").expect("legacy yaml");
        assert!(legacy.custom_keywords.is_empty());
        assert!(!legacy.has_interest_nodes());
    }

    #[test]
    fn test_legacy_settings_toml_defaults_intervals_to_60_240_720() {
        let legacy_toml = r#"
schedule_cron = "0 0 7 * * *"
daily_time = "07:00"
"#;
        let mut settings: Settings = toml::from_str(legacy_toml).expect("parse legacy toml");
        assert_eq!(settings.rss_interval_mins, 60);
        assert_eq!(settings.bookmark_interval_mins, 240);
        assert_eq!(settings.active_search_schedule_mins, 720);
        settings.normalize();
        assert_eq!(settings.rss_interval_mins, 60);
        assert_eq!(settings.bookmark_interval_mins, 240);
        assert_eq!(settings.active_search_schedule_mins, 720);

        let manual_and_invalid = r#"
rss_interval_mins = 0
bookmark_interval_mins = 45
active_search_schedule_mins = 1440
"#;
        let mut custom: Settings =
            toml::from_str(manual_and_invalid).expect("parse custom interval toml");
        custom.normalize();
        assert_eq!(custom.rss_interval_mins, 0);
        assert_eq!(custom.bookmark_interval_mins, 240);
        assert_eq!(custom.active_search_schedule_mins, 1440);
    }

    #[test]
    fn settings_diting_auto_update_defaults_true_and_roundtrips() {
        assert!(Settings::default().diting_auto_update);

        let legacy_toml = r#"
schedule_cron = "0 0 7 * * *"
daily_time = "07:00"
"#;
        let legacy: Settings = toml::from_str(legacy_toml).expect("parse legacy toml");
        assert!(legacy.diting_auto_update);

        let tmp_dir = std::env::temp_dir().join(format!("ideadig-config-test-{}", Uuid::new_v4()));
        let paths = AppPaths::new(&tmp_dir);
        let settings = Settings {
            diting_auto_update: false,
            ..Settings::default()
        };
        save_settings(&paths, &settings).expect("save settings");
        let reloaded = load_settings(&paths).expect("load settings");
        let _ = fs::remove_dir_all(&tmp_dir);

        assert!(!reloaded.diting_auto_update);
    }

    #[test]
    fn settings_debug_recommendation_log_defaults_false_and_serializes_before_tables() {
        assert!(!Settings::default().debug_recommendation_log);

        let legacy_toml = r#"
schedule_cron = "0 0 7 * * *"
daily_time = "07:00"
"#;
        let legacy: Settings = toml::from_str(legacy_toml).expect("parse legacy toml");
        assert!(!legacy.debug_recommendation_log);

        let settings = Settings {
            debug_recommendation_log: true,
            ..Settings::default()
        };
        let encoded = toml::to_string_pretty(&settings).expect("toml serialize must succeed");
        let decoded: Settings = toml::from_str(&encoded).expect("toml deserialize");
        assert!(decoded.debug_recommendation_log);
        assert_eq!(decoded, settings);
    }

    #[test]
    fn settings_free_service_fields_default_normalize_and_serialize_before_tables() {
        let defaults = Settings::default();
        assert!(defaults.free_llm_fallback_enabled);
        assert!(defaults.free_llm_auto_discover);
        assert!(defaults.deeplx_urls.is_empty());

        let legacy_toml = r#"
schedule_cron = "0 0 7 * * *"
daily_time = "07:00"
translate_base_url = "https://legacy-translate.example.com/v1"
translate_model = "legacy-mt"
local_translate_base_url = "http://127.0.0.1:11434/v1"
local_translate_model = "hy-mt:7b"
"#;
        let mut legacy: Settings = toml::from_str(legacy_toml).expect("parse legacy toml");
        legacy.normalize();
        assert!(legacy.free_llm_fallback_enabled);
        assert!(legacy.free_llm_auto_discover);
        assert!(legacy.deeplx_urls.is_empty());

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(dir.path());
        save_settings(&paths, &legacy).expect("save normalized legacy settings");
        let saved_toml =
            std::fs::read_to_string(paths.settings_path()).expect("read saved settings.toml");
        for removed in [
            "translate_base_url",
            "translate_model",
            "local_translate_base_url",
            "local_translate_model",
        ] {
            assert!(
                !saved_toml.contains(removed),
                "save_settings must drop legacy field `{removed}`, got:\n{saved_toml}"
            );
        }

        let mut profiles = BTreeMap::new();
        profiles.insert("zhihu".to_owned(), "tech".to_owned());
        let mut settings = Settings {
            free_llm_fallback_enabled: false,
            free_llm_auto_discover: false,
            deeplx_urls: vec![
                "  https://dlx-a.example.com///  ".to_owned(),
                "   ".to_owned(),
                "/".to_owned(),
                "http://127.0.0.1:1188/translate/".to_owned(),
            ],
            search_platform_profiles: profiles,
            ..Settings::default()
        };
        settings.normalize();
        assert_eq!(
            settings.deeplx_urls,
            vec![
                "https://dlx-a.example.com".to_owned(),
                "http://127.0.0.1:1188/translate".to_owned(),
            ]
        );

        let encoded = toml::to_string_pretty(&settings).expect("toml serialize must succeed");
        let rec_table_pos = encoded
            .find("[recommendation]")
            .expect("recommendation table present");
        let profiles_table_pos = encoded
            .find("[search_platform_profiles]")
            .expect("search_platform_profiles table present");
        let first_table_pos = rec_table_pos.min(profiles_table_pos);
        for field in [
            "free_llm_fallback_enabled",
            "free_llm_auto_discover",
            "deeplx_urls",
        ] {
            let pos = encoded.find(field).expect("field serialized");
            assert!(
                pos < first_table_pos,
                "{field} must serialize before TOML tables"
            );
        }

        let decoded: Settings = toml::from_str(&encoded).expect("toml deserialize");
        assert_eq!(decoded, settings);
    }

    #[test]
    fn test_same_url_origin_rejects_malformed_urls() {
        assert!(same_url_origin(
            "https://openrouter.ai/api/v1",
            "https://openrouter.ai/api/v2"
        ));
        assert!(same_url_origin(
            "  https://openrouter.ai:443/api/v1  ",
            "https://openrouter.ai/api/v1"
        ));
        assert!(!same_url_origin(
            "https://openrouter.ai/api/v1",
            "http://openrouter.ai/api/v1"
        ));
        assert!(!same_url_origin("not-a-url", "not-a-url"));
        assert!(!same_url_origin("  NOT-A-URL  ", "not-a-url"));
        assert!(!same_url_origin("", ""));
        assert!(!same_url_origin(
            "https://openrouter.ai/api/v1",
            "openrouter.ai/api/v1"
        ));
    }
}
