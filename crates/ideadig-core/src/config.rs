//! Configuration models, atomic persistence, default methodology, and secret storage.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, Result};
use crate::jev::JevMode;
use crate::paths::AppPaths;

pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_LLM_MODEL: &str = "qwen/qwen4-35b-a3b";
pub const DEFAULT_JEV_MODEL: &str = "cloudflare/clef-flash";
pub const DEFAULT_TYPESAFE_BASE_URL: &str = "https://api.typesafe.ai";
pub const MAX_BOOKMARKS_HARD_CAP: usize = 500;

const KEYRING_SERVICE: &str = "ai.ideadig.desktop";
const KEYRING_OPENROUTER_TOKEN: &str = "openrouter_token";
const KEYRING_TYPESAFE_API_KEY: &str = "typesafe_api_key";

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

fn default_max_bookmarks() -> usize {
    MAX_BOOKMARKS_HARD_CAP
}

fn default_search_platforms() -> Vec<String> {
    vec![
        "twitter".to_owned(),
        "zhihu".to_owned(),
        "reddit".to_owned(),
        "hn".to_owned(),
        "arxiv".to_owned(),
        "youtube".to_owned(),
    ]
}

fn default_bookmark_platforms() -> Vec<String> {
    vec![
        "twitter".to_owned(),
        "zhihu".to_owned(),
        "weibo".to_owned(),
        "reddit".to_owned(),
    ]
}

fn default_fetch_timeout_secs() -> u64 {
    60
}

/// Application settings stored in `<data_dir>/config/settings.toml`.
/// Strictly contains NO API keys or secrets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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
    // Table-serialized field must come last for TOML serialization.
    #[serde(default)]
    pub jev_mode: JevMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schedule_cron: default_schedule_cron(),
            daily_time: default_daily_time(),
            llm_base_url: default_openrouter_base_url(),
            llm_model: default_llm_model(),
            jev_mode: JevMode::default(),
            max_bookmarks_per_platform: MAX_BOOKMARKS_HARD_CAP,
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
        if self.llm_base_url.trim().is_empty() {
            self.llm_base_url = DEFAULT_OPENROUTER_BASE_URL.to_owned();
        } else {
            self.llm_base_url = self.llm_base_url.trim().trim_end_matches('/').to_owned();
        }
        if self.llm_model.trim().is_empty() {
            self.llm_model = DEFAULT_LLM_MODEL.to_owned();
        }
        if self.fetch_timeout_secs == 0 {
            self.fetch_timeout_secs = default_fetch_timeout_secs();
        }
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
    pub topic: String,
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
    #[serde(default)]
    pub keywords_zh: Vec<String>,
    #[serde(default)]
    pub keywords_en: Vec<String>,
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
    pub keywords_zh: Vec<String>,
    #[serde(default)]
    pub keywords_en: Vec<String>,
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
    pub fn all_nodes(&self) -> Vec<&InterestNode> {
        self.directions
            .iter()
            .flat_map(|dir| dir.nodes.iter())
            .collect()
    }

    pub fn find_node(&self, node_id: &str) -> Option<&InterestNode> {
        self.directions
            .iter()
            .flat_map(|dir| dir.nodes.iter())
            .find(|node| node.id == node_id)
    }

    pub fn find_node_mut(&mut self, node_id: &str) -> Option<&mut InterestNode> {
        self.directions
            .iter_mut()
            .flat_map(|dir| dir.nodes.iter_mut())
            .find(|node| node.id == node_id)
    }

    /// Adjusts an interest node's weight, clamping to `[0.05, 1.0]`.
    pub fn adjust_node_weight(&mut self, node_id: &str, delta: f64) -> Option<f64> {
        let node = self.find_node_mut(node_id)?;
        node.weight = (node.weight + delta).clamp(0.05, 1.0);
        Some(node.weight)
    }

    /// Returns up to `limit` highest-weight interest nodes sorted descending by weight.
    pub fn top_nodes(&self, limit: usize) -> Vec<&InterestNode> {
        let mut nodes = self.all_nodes();
        nodes.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.id.cmp(&b.id)));
        nodes.truncate(limit);
        nodes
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

pub fn load_interests(paths: &AppPaths) -> Result<InterestsConfig> {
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

pub fn save_interests(paths: &AppPaths, interests: &InterestsConfig) -> Result<()> {
    let encoded = serde_yaml::to_string(interests)?;
    write_file_atomic(&paths.interests_path(), &encoded)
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

#[derive(Debug, Clone)]
enum SecretBackend {
    SystemKeyring,
    Memory(Arc<Mutex<HashMap<String, String>>>),
    EnvOnly,
}

/// Secret store backed by OS keyring (`keyring` crate) with environment-variable fallback.
/// Tests can construct `SecretStore::in_memory()` or `SecretStore::env_only()` to avoid
/// triggering macOS Keychain prompts.
#[derive(Debug, Clone)]
pub struct SecretStore {
    service: String,
    backend: SecretBackend,
}

impl Default for SecretStore {
    fn default() -> Self {
        Self::system()
    }
}

impl SecretStore {
    /// Uses OS keyring with environment-variable fallback (`OPENROUTER_TOKEN`, `TYPESAFE_API_KEY`).
    pub fn system() -> Self {
        Self {
            service: KEYRING_SERVICE.to_owned(),
            backend: SecretBackend::SystemKeyring,
        }
    }

    /// Reads secrets exclusively from process environment variables (no OS keychain I/O).
    pub fn env_only() -> Self {
        Self {
            service: KEYRING_SERVICE.to_owned(),
            backend: SecretBackend::EnvOnly,
        }
    }

    /// Uses an in-memory map with environment-variable fallback (ideal for tests).
    pub fn in_memory() -> Self {
        Self {
            service: KEYRING_SERVICE.to_owned(),
            backend: SecretBackend::Memory(Arc::new(Mutex::new(HashMap::new()))),
        }
    }

    fn get_secret(&self, key: &str, env_var: &str) -> Option<String> {
        let stored = match &self.backend {
            SecretBackend::SystemKeyring => keyring::Entry::new(&self.service, key)
                .ok()
                .and_then(|entry| entry.get_password().ok()),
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
            SecretBackend::SystemKeyring => {
                let entry = keyring::Entry::new(&self.service, key)
                    .map_err(|e| CoreError::Keyring(e.to_string()))?;
                entry
                    .set_password(value)
                    .map_err(|e| CoreError::Keyring(e.to_string()))?;
                Ok(())
            }
            SecretBackend::Memory(map) => {
                let mut guard = map
                    .lock()
                    .map_err(|_| CoreError::Keyring("secret store lock poisoned".to_owned()))?;
                guard.insert(key.to_owned(), value.to_owned());
                Ok(())
            }
            SecretBackend::EnvOnly => Err(CoreError::Keyring(
                "cannot persist secret in env-only mode".to_owned(),
            )),
        }
    }

    fn delete_secret(&self, key: &str) -> Result<()> {
        match &self.backend {
            SecretBackend::SystemKeyring => {
                let entry = keyring::Entry::new(&self.service, key)
                    .map_err(|e| CoreError::Keyring(e.to_string()))?;
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(e) => Err(CoreError::Keyring(e.to_string())),
                }
            }
            SecretBackend::Memory(map) => {
                let mut guard = map
                    .lock()
                    .map_err(|_| CoreError::Keyring("secret store lock poisoned".to_owned()))?;
                guard.remove(key);
                Ok(())
            }
            SecretBackend::EnvOnly => Ok(()),
        }
    }

    pub fn get_openrouter_token(&self) -> Option<String> {
        self.get_secret(KEYRING_OPENROUTER_TOKEN, "OPENROUTER_TOKEN")
    }

    pub fn set_openrouter_token(&self, token: &str) -> Result<()> {
        self.set_secret(KEYRING_OPENROUTER_TOKEN, token)
    }

    pub fn delete_openrouter_token(&self) -> Result<()> {
        self.delete_secret(KEYRING_OPENROUTER_TOKEN)
    }

    pub fn get_typesafe_api_key(&self) -> Option<String> {
        self.get_secret(KEYRING_TYPESAFE_API_KEY, "TYPESAFE_API_KEY")
    }

    pub fn set_typesafe_api_key(&self, api_key: &str) -> Result<()> {
        self.set_secret(KEYRING_TYPESAFE_API_KEY, api_key)
    }

    pub fn delete_typesafe_api_key(&self) -> Result<()> {
        self.delete_secret(KEYRING_TYPESAFE_API_KEY)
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
