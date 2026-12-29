//! Horizon-compatible Content Profile definitions, registry, runtime rules,
//! route helpers, and bounded content sampling.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::config::{load_settings, save_settings, write_file_atomic};
use crate::db::Database;
use crate::error::{CoreError, Result};
use crate::paths::AppPaths;

const DEFAULT_HALF_LIFE_DAYS: f64 = 7.0;
const MIN_CONTENT_CHARS: usize = 500;
const MAX_CONTENT_CHARS: usize = 100_000;
const OPENING_MARKER: &str = "[Opening excerpt]\n";
const MIDDLE_MARKER: &str = "\n\n[Middle excerpt]\n";
const CLOSING_MARKER: &str = "\n\n[Closing excerpt]\n";
const MARKER_TOTAL_CHARS: usize = 57; // 18 + 19 + 20

fn d_1000() -> usize {
    1000
}

fn d_8000() -> usize {
    8000
}

fn d_section() -> String {
    "section".to_owned()
}

fn d_default_profile() -> String {
    "tech-news".to_owned()
}

fn d_40() -> usize {
    40
}

fn d_025() -> f64 {
    0.25
}

/// Horizon-compatible `profile.json` root definition.
/// Strictly rejects unknown fields so imported Horizon profiles stay compatible.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContentProfileDefinition {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub display_names: BTreeMap<String, String>,
    pub r#match: String,
    pub analysis: String,
    #[serde(default)]
    pub content: ContentProfileContent,
    pub enrichment: ContentProfileEnrichment,
}

impl ContentProfileDefinition {
    /// Returns localized Chinese display name when present, otherwise `name`.
    pub fn display_name(&self) -> &str {
        self.display_names
            .get("zh")
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.name)
    }

    /// Returns localized display name for `locale`, falling back through script/legacy `zh`
    /// tags and finally to `self.name`.
    pub fn display_name_for_locale(&self, locale: &str) -> String {
        let pick = |key: &str| {
            self.display_names
                .get(key)
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
        };
        if let Some(exact) = pick(locale) {
            return exact.to_owned();
        }
        let fallback = match locale {
            "zh-TW" => pick("zh-Hant").or_else(|| pick("zh")),
            "zh-CN" => pick("zh-Hans").or_else(|| pick("zh")),
            _ => None,
        };
        fallback.unwrap_or(&self.name).to_owned()
    }
}

/// Content truncation and sampling settings inside `profile.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContentProfileContent {
    #[serde(default = "d_1000")]
    pub analysis_max_chars: usize,
    #[serde(default = "d_8000")]
    pub enrichment_max_chars: usize,
    #[serde(default)]
    pub sampling: ContentSampling,
}

impl Default for ContentProfileContent {
    fn default() -> Self {
        Self {
            analysis_max_chars: 1000,
            enrichment_max_chars: 8000,
            sampling: ContentSampling::Prefix,
        }
    }
}

/// Sampling strategy for bounding article text before analysis/enrichment.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum ContentSampling {
    #[default]
    #[serde(rename = "prefix")]
    Prefix,
    #[serde(rename = "head-middle-tail")]
    HeadMiddleTail,
}

/// Enrichment prompt and output block contract inside `profile.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContentProfileEnrichment {
    pub prompt: String,
    pub blocks: Vec<ContentProfileBlock>,
}

/// Single output section block contract inside `profile.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContentProfileBlock {
    pub id: String,
    #[serde(default = "d_section")]
    pub r#type: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub primary: bool,
}

/// Origin of a loaded Content Profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ContentProfileOrigin {
    Builtin,
    Override,
    Custom,
}

impl ContentProfileOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Override => "override",
            Self::Custom => "custom",
        }
    }
}

/// Fully loaded Content Profile with parsed definition and trimmed prompt Markdown.
#[derive(Debug, Clone)]
pub struct LoadedContentProfile {
    pub definition: ContentProfileDefinition,
    pub match_md: String,
    pub analysis_md: String,
    pub enrichment_md: String,
    pub dir: PathBuf,
    pub origin: ContentProfileOrigin,
}

/// In-memory registry of built-in profiles overlaid by user profiles.
#[derive(Debug, Clone, Default)]
pub struct ContentProfileRegistry {
    pub profiles: BTreeMap<String, LoadedContentProfile>,
}

impl ContentProfileRegistry {
    /// Loads built-in profiles from `resolve_builtin_profiles_dir` and overlays user
    /// directories from `paths.content_profiles_dir()`.
    ///
    /// Invalid built-in profiles fail hard with `CoreError::Config`. Invalid user directories
    /// are skipped and returned in the second tuple element as `(dir_name, error_message)`.
    pub fn load(
        paths: &AppPaths,
        resource_dir: Option<&Path>,
    ) -> Result<(Self, Vec<(String, String)>)> {
        let builtin_dir = resolve_builtin_profiles_dir(resource_dir).ok_or_else(|| {
            CoreError::Config("未找到内置内容 Profile 目录（docs/profile）".to_owned())
        })?;

        let deleted_builtins = load_catalog_config_file(paths)
            .map(|cfg| cfg.deleted_builtins)
            .unwrap_or_default();

        let mut profiles = BTreeMap::new();
        for (dir_name, entry_path) in sorted_subdirs(&builtin_dir).map_err(|err| {
            CoreError::Config(format!(
                "读取内置内容 Profile 目录失败（{}）：{err}",
                builtin_dir.display()
            ))
        })? {
            let loaded =
                load_profile_dir(&entry_path, &dir_name, ContentProfileOrigin::Builtin)?;
            if !deleted_builtins.contains(&loaded.definition.id) {
                profiles.insert(loaded.definition.id.clone(), loaded);
            }
        }

        let mut load_errors = Vec::new();
        let user_dir = paths.content_profiles_dir();
        if user_dir.is_dir() {
            match sorted_subdirs(&user_dir) {
                Ok(entries) => {
                    for (dir_name, entry_path) in entries {
                        let origin = if profiles.contains_key(&dir_name) {
                            ContentProfileOrigin::Override
                        } else {
                            ContentProfileOrigin::Custom
                        };
                        match load_profile_dir(&entry_path, &dir_name, origin) {
                            Ok(mut loaded) => {
                                loaded.origin = if profiles.contains_key(&loaded.definition.id) {
                                    ContentProfileOrigin::Override
                                } else {
                                    ContentProfileOrigin::Custom
                                };
                                profiles.insert(loaded.definition.id.clone(), loaded);
                            }
                            Err(err) => {
                                load_errors.push((dir_name, err.to_string()));
                            }
                        }
                    }
                }
                Err(err) => {
                    load_errors.push((
                        user_dir.display().to_string(),
                        format!("读取用户 Profile 目录失败：{err}"),
                    ));
                }
            }
        }

        Ok((Self { profiles }, load_errors))
    }
}

/// Clean C5 per-profile policy (no per-profile ranking weights or local dedupe flags).
/// Scalar fields precede table fields for TOML serialization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContentProfilePolicy {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<f64>,
    pub decay_half_life_days: f64,
    pub tools: ProfileToolRules,
    pub quota: ProfileQuotaRules,
}

impl ContentProfilePolicy {
    fn disabled_default() -> Self {
        Self {
            enabled: false,
            min_score: None,
            decay_half_life_days: DEFAULT_HALF_LIFE_DAYS,
            tools: ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            },
            quota: ProfileQuotaRules::default(),
        }
    }

    fn validate(&self, id: &str) -> Result<()> {
        if let Some(min_score) = self.min_score
            && (!min_score.is_finite() || !(0.0..=10.0).contains(&min_score))
        {
            return Err(CoreError::InvalidInput(format!(
                "Profile `{id}` 的 min_score 必须在 0..=10 范围内"
            )));
        }
        if !self.decay_half_life_days.is_finite()
            || !(0.5..=365.0).contains(&self.decay_half_life_days)
        {
            return Err(CoreError::InvalidInput(format!(
                "Profile `{id}` 的 decay_half_life_days 必须在 0.5..=365 范围内"
            )));
        }
        if let Some(max_daily) = self.quota.max_daily_items
            && !(1..=500).contains(&max_daily)
        {
            return Err(CoreError::InvalidInput(format!(
                "Profile `{id}` 的 quota.max_daily_items 必须在 1..=500 范围内"
            )));
        }
        if let Some(max_per_source) = self.quota.max_per_source
            && !(1..=500).contains(&max_per_source)
        {
            return Err(CoreError::InvalidInput(format!(
                "Profile `{id}` 的 quota.max_per_source 必须在 1..=500 范围内"
            )));
        }
        if let Some(ratio) = self.quota.max_topic_ratio
            && (!ratio.is_finite() || ratio <= 0.0 || ratio > 1.0)
        {
            return Err(CoreError::InvalidInput(format!(
                "Profile `{id}` 的 quota.max_topic_ratio 必须在 (0, 1] 范围内"
            )));
        }
        Ok(())
    }
}

/// Clean C5 runtime configuration stored in `<data_root>/config/content_profiles.toml`.
/// Deprecated `weights` and `dedupe` fields from legacy TOML files are silently ignored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContentProfileCatalogConfig {
    #[serde(default = "d_default_profile")]
    pub default_profile: String,
    #[serde(default = "d_40")]
    pub daily_max_items: usize,
    #[serde(default = "d_025")]
    pub max_topic_ratio: f64,
    #[serde(default)]
    pub deleted_builtins: BTreeSet<String>,
    // Table field must come last for TOML serialization.
    #[serde(default)]
    pub profiles: BTreeMap<String, ContentProfilePolicy>,
}

impl Default for ContentProfileCatalogConfig {
    fn default() -> Self {
        Self {
            default_profile: d_default_profile(),
            daily_max_items: d_40(),
            max_topic_ratio: d_025(),
            deleted_builtins: BTreeSet::new(),
            profiles: BTreeMap::new(),
        }
    }
}

impl ContentProfileCatalogConfig {
    /// Returns effective policy for `id`: explicit override -> built-in default -> disabled fallback.
    pub fn policy_for(&self, id: &str) -> ContentProfilePolicy {
        if let Some(policy) = self.profiles.get(id) {
            return policy.clone();
        }
        if let Some(policy) = builtin_default_policy(id) {
            return policy;
        }
        ContentProfilePolicy::disabled_default()
    }

    /// Validates global bounds, per-profile policies, and that `default_profile` exists and is enabled.
    pub fn validate(&self, profiles: &BTreeMap<String, LoadedContentProfile>) -> Result<()> {
        if !profiles.contains_key(&self.default_profile) {
            return Err(CoreError::InvalidInput(format!(
                "默认 Profile `{}` 不存在",
                self.default_profile
            )));
        }
        if !self.policy_for(&self.default_profile).enabled {
            return Err(CoreError::InvalidInput(format!(
                "默认 Profile `{}` 必须保持启用状态",
                self.default_profile
            )));
        }
        if !(1..=500).contains(&self.daily_max_items) {
            return Err(CoreError::InvalidInput(
                "daily_max_items 必须在 1..=500 范围内".to_owned(),
            ));
        }
        if !self.max_topic_ratio.is_finite()
            || self.max_topic_ratio <= 0.0
            || self.max_topic_ratio > 1.0
        {
            return Err(CoreError::InvalidInput(
                "max_topic_ratio 必须在 (0, 1] 范围内".to_owned(),
            ));
        }
        for (id, policy) in &self.profiles {
            policy.validate(id)?;
        }
        Ok(())
    }
}

/// Read-only snapshot returned by `ContentProfileCatalog` for thin DTO forwarding.
#[derive(Debug, Clone)]
pub struct ContentProfileCatalogSnapshot {
    pub config: ContentProfileCatalogConfig,
    pub profiles: Vec<LoadedContentProfile>,
    pub load_errors: Vec<(String, String)>,
}

struct CatalogState {
    profiles: BTreeMap<String, LoadedContentProfile>,
    config: ContentProfileCatalogConfig,
    load_errors: Vec<(String, String)>,
}

/// Deep module owning Content Profile loading, in-memory cache, policy & half-life lookup,
/// and runtime configuration persistence.
pub struct ContentProfileCatalog {
    paths: AppPaths,
    resource_dir: Option<PathBuf>,
    state: RwLock<CatalogState>,
}

impl ContentProfileCatalog {
    /// Loads built-in and user profiles plus `content_profiles.toml` into an in-memory cache.
    pub fn load(paths: AppPaths, resource_dir: Option<PathBuf>) -> Result<Self> {
        let initial = load_catalog_state(&paths, resource_dir.as_deref())?;
        Ok(Self {
            paths,
            resource_dir,
            state: RwLock::new(initial),
        })
    }

    /// Refreshes the in-memory cache from disk.
    pub fn reload(&self) -> Result<()> {
        let next = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = next;
        Ok(())
    }

    /// Returns a cloned snapshot with profiles sorted by `(origin, id)`.
    pub fn snapshot(&self) -> ContentProfileCatalogSnapshot {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut profiles: Vec<LoadedContentProfile> = guard.profiles.values().cloned().collect();
        profiles.sort_by(|a, b| {
            a.origin
                .cmp(&b.origin)
                .then_with(|| a.definition.id.cmp(&b.definition.id))
        });
        ContentProfileCatalogSnapshot {
            config: guard.config.clone(),
            profiles,
            load_errors: guard.load_errors.clone(),
        }
    }

    pub fn config(&self) -> ContentProfileCatalogConfig {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone()
    }

    pub fn get(&self, id: &str) -> Option<LoadedContentProfile> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .profiles
            .get(id)
            .cloned()
    }

    pub fn policy_for(&self, id: &str) -> ContentProfilePolicy {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .policy_for(id)
    }

    /// Single source of truth for decay half-life in days (`7.0` for `None` or unknown IDs).
    pub fn half_life_days(&self, profile_id: Option<&str>) -> f64 {
        let Some(id) = profile_id else {
            return DEFAULT_HALF_LIFE_DAYS;
        };
        let guard = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.profiles.contains_key(id) {
            return DEFAULT_HALF_LIFE_DAYS;
        }
        guard.config.policy_for(id).decay_half_life_days
    }

    /// Returns effective background enrichment tool rules; disabled or unknown profiles get none.
    pub fn tool_policy(&self, profile_id: &str) -> ProfileToolRules {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.profiles.contains_key(profile_id) {
            return ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            };
        }
        let policy = guard.config.policy_for(profile_id);
        if policy.enabled {
            policy.tools
        } else {
            ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            }
        }
    }

    /// Validates, atomically writes clean `content_profiles.toml`, and refreshes the cache.
    pub fn save_config(
        &self,
        config: ContentProfileCatalogConfig,
    ) -> Result<ContentProfileCatalogSnapshot> {
        let loaded = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
        config.validate(&loaded.profiles)?;
        save_catalog_config_file(&self.paths, &config)?;
        {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = CatalogState {
                profiles: loaded.profiles,
                config,
                load_errors: loaded.load_errors,
            };
        }
        Ok(self.snapshot())
    }

    /// Saves prompt Markdown edits for a profile (creating a user Override if Builtin).
    pub fn save_profile(
        &self,
        id: &str,
        match_md: &str,
        analysis_md: &str,
        enrichment_md: &str,
    ) -> Result<ContentProfileCatalogSnapshot> {
        let target_dir = safe_user_profile_dir(&self.paths, id)?;
        let loaded_state = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
        let loaded = loaded_state
            .profiles
            .get(id)
            .ok_or_else(|| CoreError::InvalidInput(format!("未找到内容 Profile：`{id}`")))?;

        let match_dst = safe_profile_subpath(&target_dir, &loaded.definition.r#match)?;
        let analysis_dst = safe_profile_subpath(&target_dir, &loaded.definition.analysis)?;
        let enrichment_dst =
            safe_profile_subpath(&target_dir, &loaded.definition.enrichment.prompt)?;

        if loaded.origin == ContentProfileOrigin::Builtin {
            let raw_def = fs::read_to_string(loaded.dir.join("profile.json")).map_err(|err| {
                CoreError::Config(format!("读取内置 profile.json 失败：{err}"))
            })?;
            write_file_atomic(&target_dir.join("profile.json"), &raw_def)?;
        } else if !target_dir.join("profile.json").is_file() {
            return Err(CoreError::Config(format!(
                "用户 Profile `{id}` 缺少 profile.json"
            )));
        }

        write_file_atomic(&match_dst, match_md)?;
        write_file_atomic(&analysis_dst, analysis_md)?;
        write_file_atomic(&enrichment_dst, enrichment_md)?;

        self.reload()?;
        Ok(self.snapshot())
    }

    /// Clones an existing profile into a new enabled Custom profile directory.
    pub fn clone_profile(
        &self,
        source_id: &str,
        new_id: &str,
        new_name: &str,
    ) -> Result<ContentProfileCatalogSnapshot> {
        let target_dir = safe_user_profile_dir(&self.paths, new_id)?;
        let trimmed_name = new_name.trim();
        if trimmed_name.is_empty() {
            return Err(CoreError::InvalidInput("新 Profile 名称不能为空".to_owned()));
        }

        let mut loaded_state = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
        if loaded_state.profiles.contains_key(new_id) || target_dir.exists() {
            return Err(CoreError::InvalidInput(format!(
                "Profile ID `{new_id}` 已存在"
            )));
        }
        let source = loaded_state
            .profiles
            .get(source_id)
            .ok_or_else(|| CoreError::InvalidInput(format!("未找到源 Profile：`{source_id}`")))?;

        let raw_def = fs::read_to_string(source.dir.join("profile.json"))
            .map_err(|err| CoreError::Config(format!("读取源 profile.json 失败：{err}")))?;
        let mut def_val: serde_json::Value = serde_json::from_str(&raw_def)
            .map_err(|err| CoreError::Config(format!("解析源 profile.json 失败：{err}")))?;
        let obj = def_val
            .as_object_mut()
            .ok_or_else(|| CoreError::Config("源 profile.json 顶层必须为对象".to_owned()))?;
        obj.insert(
            "id".to_owned(),
            serde_json::Value::String(new_id.to_owned()),
        );
        obj.insert(
            "name".to_owned(),
            serde_json::Value::String(trimmed_name.to_owned()),
        );
        obj.remove("display_names");

        let new_def_json = serde_json::to_string_pretty(&def_val)?;
        let parsed_def: ContentProfileDefinition = serde_json::from_str(&new_def_json)
            .map_err(|err| CoreError::Config(format!("新 profile.json 校验失败：{err}")))?;
        validate_definition(&parsed_def)?;

        let match_raw = read_prompt_raw_checked(&source.dir, &source.definition.r#match)?;
        let analysis_raw = read_prompt_raw_checked(&source.dir, &source.definition.analysis)?;
        let enrichment_raw =
            read_prompt_raw_checked(&source.dir, &source.definition.enrichment.prompt)?;

        let match_dst = safe_profile_subpath(&target_dir, &parsed_def.r#match)?;
        let analysis_dst = safe_profile_subpath(&target_dir, &parsed_def.analysis)?;
        let enrichment_dst = safe_profile_subpath(&target_dir, &parsed_def.enrichment.prompt)?;

        write_file_atomic(&target_dir.join("profile.json"), &new_def_json)?;
        write_file_atomic(&match_dst, &match_raw)?;
        write_file_atomic(&analysis_dst, &analysis_raw)?;
        write_file_atomic(&enrichment_dst, &enrichment_raw)?;

        let mut new_policy = loaded_state.config.policy_for(source_id);
        new_policy.enabled = true;
        loaded_state.config.deleted_builtins.remove(new_id);
        loaded_state.config.profiles.insert(new_id.to_owned(), new_policy);

        let save_res = (|| -> Result<()> {
            let reloaded = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
            loaded_state.config.validate(&reloaded.profiles)?;
            save_catalog_config_file(&self.paths, &loaded_state.config)
        })();
        if let Err(err) = save_res {
            let _ = fs::remove_dir_all(&target_dir);
            return Err(err);
        }

        self.reload()?;
        Ok(self.snapshot())
    }

    /// Imports an external profile directory after validating definition and prompt paths.
    pub fn import_profile(&self, src_dir: &Path) -> Result<ContentProfileCatalogSnapshot> {
        if !src_dir.is_dir() {
            return Err(CoreError::InvalidInput(format!(
                "导入目录不存在：{}",
                src_dir.display()
            )));
        }

        let def_path = src_dir.join("profile.json");
        let raw_def = fs::read_to_string(&def_path)
            .map_err(|err| CoreError::Config(format!("读取 {} 失败：{err}", def_path.display())))?;
        let def: ContentProfileDefinition = serde_json::from_str(&raw_def)
            .map_err(|err| CoreError::Config(format!("解析 {} 失败：{err}", def_path.display())))?;
        validate_definition(&def)?;

        let target_dir = safe_user_profile_dir(&self.paths, &def.id)?;
        if target_dir.exists() {
            return Err(CoreError::InvalidInput(format!(
                "用户目录中已存在 Profile `{}`",
                def.id
            )));
        }

        let match_raw = read_prompt_raw_checked(src_dir, &def.r#match)?;
        let analysis_raw = read_prompt_raw_checked(src_dir, &def.analysis)?;
        let enrichment_raw = read_prompt_raw_checked(src_dir, &def.enrichment.prompt)?;

        let match_dst = safe_profile_subpath(&target_dir, &def.r#match)?;
        let analysis_dst = safe_profile_subpath(&target_dir, &def.analysis)?;
        let enrichment_dst = safe_profile_subpath(&target_dir, &def.enrichment.prompt)?;

        write_file_atomic(&target_dir.join("profile.json"), &raw_def)?;
        write_file_atomic(&match_dst, &match_raw)?;
        write_file_atomic(&analysis_dst, &analysis_raw)?;
        write_file_atomic(&enrichment_dst, &enrichment_raw)?;

        let mut cfg = load_catalog_config_file(&self.paths)?;
        let was_deleted_builtin = cfg.deleted_builtins.remove(&def.id);
        if was_deleted_builtin || !cfg.profiles.contains_key(&def.id) {
            if !cfg.profiles.contains_key(&def.id) {
                let mut policy = cfg.policy_for(&def.id);
                policy.enabled = true;
                cfg.profiles.insert(def.id.clone(), policy);
            }
            let save_res = (|| -> Result<()> {
                let reloaded = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
                cfg.validate(&reloaded.profiles)?;
                save_catalog_config_file(&self.paths, &cfg)
            })();
            if let Err(err) = save_res {
                let _ = fs::remove_dir_all(&target_dir);
                return Err(err);
            }
        }

        self.reload()?;
        Ok(self.snapshot())
    }

    /// Resolves an optional JSON `profile_route` against cached profiles.
    /// Returns `None` for missing, empty, `"auto"`, unknown, or disabled profiles.
    pub fn resolve_route(&self, route: Option<&serde_json::Value>) -> Option<String> {
        let id = parse_profile_route(route)?;
        let guard = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if guard.profiles.contains_key(&id) && guard.config.policy_for(&id).enabled {
            Some(id)
        } else {
            None
        }
    }

    /// Validates an optional `profile_route` against cached profiles.
    /// Disabled known profiles are permitted (they degrade to auto at runtime).
    pub fn validate_route(&self, route: Option<&str>) -> Result<()> {
        let Some(id) = route else {
            return Ok(());
        };
        let trimmed = id.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return Err(CoreError::InvalidInput(
                "profile_route 不能为 \"\" 或 \"auto\"（请传入 None）".to_owned(),
            ));
        }
        let guard = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.profiles.contains_key(trimmed) {
            return Err(CoreError::InvalidInput(format!(
                "未知的内容 Profile 路由：`{trimmed}`"
            )));
        }
        Ok(())
    }

    /// Deletes a Custom or non-default Builtin profile (cascading dangling route cleanup in
    /// `settings.toml` and SQLite `sources`), or removes a user Override to restore Builtin.
    pub fn delete_profile(
        &self,
        id: &str,
        db: &Database,
    ) -> Result<ContentProfileCatalogSnapshot> {
        let target_dir = safe_user_profile_dir(&self.paths, id)?;
        let mut loaded_state = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
        let origin = loaded_state
            .profiles
            .get(id)
            .ok_or_else(|| CoreError::InvalidInput(format!("未找到内容 Profile：`{id}`")))?
            .origin;

        let mut purge_routes = false;
        match origin {
            ContentProfileOrigin::Builtin => {
                if loaded_state.config.default_profile == id {
                    return Err(CoreError::InvalidInput(format!(
                        "不能删除当前默认 Profile `{id}`"
                    )));
                }
                loaded_state.config.deleted_builtins.insert(id.to_owned());
                loaded_state.config.profiles.remove(id);
                loaded_state.profiles.remove(id);
                loaded_state.config.validate(&loaded_state.profiles)?;
                save_catalog_config_file(&self.paths, &loaded_state.config)?;
                purge_routes = true;
            }
            ContentProfileOrigin::Override => {
                if target_dir.exists() {
                    fs::remove_dir_all(&target_dir).map_err(|err| {
                        CoreError::Config(format!("恢复内置 Profile `{id}` 失败：{err}"))
                    })?;
                }
            }
            ContentProfileOrigin::Custom => {
                if loaded_state.config.default_profile == id {
                    return Err(CoreError::InvalidInput(format!(
                        "不能删除当前默认 Profile `{id}`"
                    )));
                }
                if target_dir.exists() {
                    fs::remove_dir_all(&target_dir).map_err(|err| {
                        CoreError::Config(format!("删除自定义 Profile `{id}` 失败：{err}"))
                    })?;
                }
                if loaded_state.config.profiles.remove(id).is_some() {
                    let reloaded = load_catalog_state(&self.paths, self.resource_dir.as_deref())?;
                    loaded_state.config.validate(&reloaded.profiles)?;
                    save_catalog_config_file(&self.paths, &loaded_state.config)?;
                }
                purge_routes = true;
            }
        }

        if purge_routes {
            purge_dangling_routes(&self.paths, db, id)?;
        }

        self.reload()?;
        Ok(self.snapshot())
    }
}

fn purge_dangling_routes(paths: &AppPaths, db: &Database, id: &str) -> Result<()> {
    let mut settings = load_settings(paths)?;
    let before_len = settings.search_platform_profiles.len();
    settings.search_platform_profiles.retain(|_, v| v != id);
    if settings.search_platform_profiles.len() != before_len {
        save_settings(paths, &settings)?;
    }

    for mut src in db.list_sources(Some("rss"))? {
        if let Ok(serde_json::Value::Object(mut map)) =
            serde_json::from_str::<serde_json::Value>(&src.config_json)
            && parse_profile_route(map.get("profile_route")).as_deref() == Some(id)
        {
            map.remove("profile_route");
            src.config_json = serde_json::Value::Object(map).to_string();
            src.last_sync_at = None;
            src.last_error = None;
            db.upsert_source(&src)?;
        }
    }
    Ok(())
}

/// Background enrichment tool switches for a profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProfileToolRules {
    pub web_search: bool,
    pub history_search: bool,
    pub max_requests: u8,
}

/// Optional per-profile quota overrides.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProfileQuotaRules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_items: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_topic_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_source: Option<usize>,
}

/// Returns clean C5 built-in default policy for known built-in profiles.
pub fn builtin_default_policy(id: &str) -> Option<ContentProfilePolicy> {
    let policy = match id {
        "tech-news" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 3.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: true,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        "tech-blog" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(5.5),
            decay_half_life_days: 21.0,
            tools: ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            },
            quota: ProfileQuotaRules::default(),
        },
        "finance-news" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 2.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: false,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        "ai-creator" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 5.0,
            tools: ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            },
            quota: ProfileQuotaRules::default(),
        },
        "ai-research" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 14.0,
            tools: ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            },
            quota: ProfileQuotaRules::default(),
        },
        "open-source" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(6.5),
            decay_half_life_days: 10.0,
            tools: ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            },
            quota: ProfileQuotaRules::default(),
        },
        "content-industry" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(6.5),
            decay_half_life_days: 7.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: false,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        "hardware" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 7.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: true,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        "biomed-life-sciences" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 14.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: false,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        "politics-economy" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 3.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: true,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        "world-news" => ContentProfilePolicy {
            enabled: true,
            min_score: Some(7.0),
            decay_half_life_days: 2.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: true,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        "flightsim-news" => ContentProfilePolicy {
            enabled: false,
            min_score: Some(7.0),
            decay_half_life_days: 7.0,
            tools: ProfileToolRules {
                web_search: true,
                history_search: true,
                max_requests: 2,
            },
            quota: ProfileQuotaRules::default(),
        },
        _ => return None,
    };
    Some(policy)
}

/// Returns the default decay half-life map (in days) for all 12 built-in profiles.
pub fn builtin_default_half_lives() -> HashMap<String, f64> {
    [
        "tech-news",
        "tech-blog",
        "finance-news",
        "ai-creator",
        "ai-research",
        "open-source",
        "content-industry",
        "hardware",
        "biomed-life-sciences",
        "politics-economy",
        "world-news",
        "flightsim-news",
    ]
    .into_iter()
    .filter_map(|id| builtin_default_policy(id).map(|p| (id.to_owned(), p.decay_half_life_days)))
    .collect()
}

/// Returns the fallback Chinese section title for a known block ID.
pub fn default_block_title(block_id: &str) -> &str {
    match block_id {
        "summary" => "摘要",
        "background" => "背景",
        "impact" => "影响",
        "solution" => "方案",
        "takeaway" => "启示",
        "why_now" => "为何值得关注",
        "content_angle" => "选题切入点",
        "what_it_means_for_simmers" => "玩家行动参考",
        "method" => "方法与突破",
        "limitations" => "局限与复现",
        "highlights" => "核心能力与差异",
        "adoption" => "上手与生态",
        "specs_and_bench" => "规格与实测",
        "evidence" => "研究证据",
        "clinical_impact" => "临床与产业影响",
        other => other,
    }
}

/// Resolves the built-in `docs/profile` (or bundled `profiles`) directory.
pub fn resolve_builtin_profiles_dir(resource_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(res) = resource_dir {
        candidates.push(res.join("profiles"));
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join("..").join("Resources").join("profiles"));
        candidates.push(exe_dir.join("profiles"));
        candidates.push(exe_dir.join("resources").join("profiles"));
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for anc in manifest_dir.ancestors().take(5) {
        candidates.push(anc.join("docs").join("profile"));
    }

    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(5) {
            candidates.push(anc.join("docs").join("profile"));
        }
    }

    for cand in candidates {
        if cand.join("tech-news").join("profile.json").is_file() {
            return Some(cand.canonicalize().unwrap_or(cand));
        }
    }
    None
}

/// Checks whether `id` matches `^[a-z][a-z0-9_-]*$`.
pub fn is_valid_profile_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

/// Validates a `ContentProfileDefinition` against the Horizon schema constraints.
pub fn validate_definition(def: &ContentProfileDefinition) -> Result<()> {
    if !is_valid_profile_id(&def.id) {
        return Err(CoreError::Config(format!(
            "Profile ID `{}` 不合法（需匹配 ^[a-z][a-z0-9_-]*$）",
            def.id
        )));
    }
    if def.name.trim().is_empty() {
        return Err(CoreError::Config(format!(
            "Profile `{}` 的 name 不能为空",
            def.id
        )));
    }
    if !(MIN_CONTENT_CHARS..=MAX_CONTENT_CHARS).contains(&def.content.analysis_max_chars) {
        return Err(CoreError::Config(format!(
            "Profile `{}` 的 analysis_max_chars 必须在 {MIN_CONTENT_CHARS}..={MAX_CONTENT_CHARS} 范围内",
            def.id
        )));
    }
    if !(MIN_CONTENT_CHARS..=MAX_CONTENT_CHARS).contains(&def.content.enrichment_max_chars) {
        return Err(CoreError::Config(format!(
            "Profile `{}` 的 enrichment_max_chars 必须在 {MIN_CONTENT_CHARS}..={MAX_CONTENT_CHARS} 范围内",
            def.id
        )));
    }
    if def.r#match.trim().is_empty()
        || def.analysis.trim().is_empty()
        || def.enrichment.prompt.trim().is_empty()
    {
        return Err(CoreError::Config(format!(
            "Profile `{}` 的 prompt 路径不能为空",
            def.id
        )));
    }
    if def.enrichment.blocks.is_empty() {
        return Err(CoreError::Config(format!(
            "Profile `{}` 的 enrichment.blocks 不能为空",
            def.id
        )));
    }

    let mut seen_ids = HashSet::new();
    let mut primary_count = 0usize;
    for block in &def.enrichment.blocks {
        if !is_valid_profile_id(&block.id) {
            return Err(CoreError::Config(format!(
                "Profile `{}` 的 block id `{}` 不合法",
                def.id, block.id
            )));
        }
        if !seen_ids.insert(block.id.as_str()) {
            return Err(CoreError::Config(format!(
                "Profile `{}` 存在重复的 block id `{}`",
                def.id, block.id
            )));
        }
        if block.r#type != "section" {
            return Err(CoreError::Config(format!(
                "Profile `{}` 的 block `{}` 类型 `{}` 不受支持（仅允许 \"section\"）",
                def.id, block.id, block.r#type
            )));
        }
        if block.primary {
            primary_count += 1;
            if block.optional {
                return Err(CoreError::Config(format!(
                    "Profile `{}` 的 primary block `{}` 不能为 optional",
                    def.id, block.id
                )));
            }
        }
    }
    if primary_count > 1 {
        return Err(CoreError::Config(format!(
            "Profile `{}` 最多允许 1 个 primary block",
            def.id
        )));
    }
    Ok(())
}

/// Safely reads a relative prompt Markdown file contained within `dir` (prevents traversal).
pub fn read_prompt(dir: &Path, rel: &str) -> Result<String> {
    read_prompt_raw_checked(dir, rel).map(|content| content.trim().to_owned())
}

fn safe_user_profile_dir(paths: &AppPaths, id: &str) -> Result<PathBuf> {
    if !is_valid_profile_id(id) {
        return Err(CoreError::InvalidInput(format!(
            "Profile ID `{id}` 不合法（需匹配 ^[a-z][a-z0-9_-]*$）"
        )));
    }
    let root = paths.content_profiles_dir();
    let target = root.join(id);
    if !target.starts_with(&root) || target.parent() != Some(root.as_path()) {
        return Err(CoreError::InvalidInput(format!(
            "Profile 目标路径越界：{}",
            target.display()
        )));
    }
    Ok(target)
}

fn safe_profile_subpath(dir: &Path, rel: &str) -> Result<PathBuf> {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Config("prompt 路径不能为空".to_owned()));
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute()
        || rel_path.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(CoreError::Config(format!(
            "prompt 路径不合法或越界：{trimmed}"
        )));
    }
    let full = dir.join(rel_path);
    if !full.starts_with(dir) {
        return Err(CoreError::Config(format!(
            "prompt 路径越界：{trimmed}"
        )));
    }
    Ok(full)
}

fn read_prompt_raw_checked(dir: &Path, rel: &str) -> Result<String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Config("prompt 路径不能为空".to_owned()));
    }
    if Path::new(trimmed).is_absolute() {
        return Err(CoreError::Config(format!(
            "prompt 路径必须为相对路径：{trimmed}"
        )));
    }
    let canon_dir = dir.canonicalize().map_err(|err| {
        CoreError::Config(format!("无法访问 Profile 目录 {}：{err}", dir.display()))
    })?;
    let candidate = canon_dir.join(trimmed);
    let canon_file = candidate.canonicalize().map_err(|err| {
        CoreError::Config(format!(
            "无法读取 prompt 文件 {}：{err}",
            candidate.display()
        ))
    })?;
    if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
        return Err(CoreError::Config(format!(
            "prompt 路径越界或不是文件：{trimmed}"
        )));
    }
    fs::read_to_string(&canon_file).map_err(|err| {
        CoreError::Config(format!(
            "读取 prompt 文件失败（{}）：{err}",
            canon_file.display()
        ))
    })
}

/// Returns a bounded excerpt by Unicode scalar value count (`char`), matching Horizon's
/// `content.py::select_content`. Falls back to prefix truncation when `max_chars <= 57`.
pub fn select_content(text: &str, max_chars: usize, sampling: ContentSampling) -> String {
    debug_assert_eq!(
        OPENING_MARKER.chars().count()
            + MIDDLE_MARKER.chars().count()
            + CLOSING_MARKER.chars().count(),
        MARKER_TOTAL_CHARS
    );

    let trimmed = text.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= max_chars {
        return trimmed.to_owned();
    }
    if sampling == ContentSampling::Prefix || max_chars <= MARKER_TOTAL_CHARS {
        return chars[..max_chars]
            .iter()
            .collect::<String>()
            .trim_end()
            .to_owned();
    }

    let available = max_chars - MARKER_TOTAL_CHARS;
    let opening_size = (available as f64 * 0.4) as usize;
    let middle_size = (available as f64 * 0.3) as usize;
    let closing_size = available - opening_size - middle_size;
    let midpoint = chars.len() / 2;
    let max_middle_start = chars.len() - closing_size - middle_size;
    let middle_start = midpoint
        .saturating_sub(middle_size / 2)
        .max(opening_size)
        .min(max_middle_start);

    let opening: String = chars[..opening_size].iter().collect();
    let middle: String = chars[middle_start..middle_start + middle_size]
        .iter()
        .collect();
    let closing: String = chars[chars.len() - closing_size..].iter().collect();

    format!(
        "{OPENING_MARKER}{}{MIDDLE_MARKER}{}{CLOSING_MARKER}{}",
        opening.trim_end(),
        middle.trim(),
        closing.trim_start()
    )
}

/// Parses an optional JSON `profile_route` value into `Option<String>`.
/// `None`, `null`, empty strings, and `"auto"` map to `None` (automatic routing).
pub fn parse_profile_route(v: Option<&serde_json::Value>) -> Option<String> {
    let raw = v?.as_str()?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(raw.to_owned())
    }
}

/// Validates a `profile_route` value against `registry`.
/// Disabled known profiles are allowed (they degrade to auto at runtime).
pub fn validate_profile_route(
    route: Option<&str>,
    registry: &ContentProfileRegistry,
) -> Result<()> {
    let Some(id) = route else {
        return Ok(());
    };
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Err(CoreError::InvalidInput(
            "profile_route 不能为 \"\" 或 \"auto\"（请传入 None）".to_owned(),
        ));
    }
    if !registry.profiles.contains_key(trimmed) {
        return Err(CoreError::InvalidInput(format!(
            "未知的内容 Profile 路由：`{trimmed}`"
        )));
    }
    Ok(())
}

fn load_catalog_config_file(paths: &AppPaths) -> Result<ContentProfileCatalogConfig> {
    let path = paths.content_profiles_config_path();
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ContentProfileCatalogConfig::default());
        }
        Err(err) => {
            return Err(CoreError::Config(format!(
                "读取 {} 失败：{err}",
                path.display()
            )));
        }
    };
    toml::from_str::<ContentProfileCatalogConfig>(&raw).map_err(|err| {
        CoreError::Config(format!("解析 {} 失败：{err}", path.display()))
    })
}

fn save_catalog_config_file(
    paths: &AppPaths,
    cfg: &ContentProfileCatalogConfig,
) -> Result<()> {
    let encoded = toml::to_string_pretty(cfg)?;
    write_file_atomic(&paths.content_profiles_config_path(), &encoded)
}

fn load_catalog_state(paths: &AppPaths, resource_dir: Option<&Path>) -> Result<CatalogState> {
    let builtin_dir = resolve_builtin_profiles_dir(resource_dir).ok_or_else(|| {
        CoreError::Config("未找到内置内容 Profile 目录（docs/profile）".to_owned())
    })?;
    let config = load_catalog_config_file(paths)?;

    let mut profiles = BTreeMap::new();
    for (dir_name, entry_path) in sorted_subdirs(&builtin_dir).map_err(|err| {
        CoreError::Config(format!(
            "读取内置内容 Profile 目录失败（{}）：{err}",
            builtin_dir.display()
        ))
    })? {
        let loaded = load_profile_dir(&entry_path, &dir_name, ContentProfileOrigin::Builtin)?;
        if !config.deleted_builtins.contains(&loaded.definition.id) {
            profiles.insert(loaded.definition.id.clone(), loaded);
        }
    }

    let mut load_errors = Vec::new();
    let user_dir = paths.content_profiles_dir();
    if user_dir.is_dir() {
        match sorted_subdirs(&user_dir) {
            Ok(entries) => {
                for (dir_name, entry_path) in entries {
                    let origin = if profiles.contains_key(&dir_name) {
                        ContentProfileOrigin::Override
                    } else {
                        ContentProfileOrigin::Custom
                    };
                    match load_profile_dir(&entry_path, &dir_name, origin) {
                        Ok(mut loaded) => {
                            loaded.origin = if profiles.contains_key(&loaded.definition.id) {
                                ContentProfileOrigin::Override
                            } else {
                                ContentProfileOrigin::Custom
                            };
                            profiles.insert(loaded.definition.id.clone(), loaded);
                        }
                        Err(err) => {
                            load_errors.push((dir_name, err.to_string()));
                        }
                    }
                }
            }
            Err(err) => {
                load_errors.push((
                    user_dir.display().to_string(),
                    format!("读取用户 Profile 目录失败：{err}"),
                ));
            }
        }
    }

    Ok(CatalogState {
        profiles,
        config,
        load_errors,
    })
}

fn sorted_subdirs(dir: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        entries.push((name, path));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn load_profile_dir(
    dir: &Path,
    dir_name: &str,
    origin: ContentProfileOrigin,
) -> Result<LoadedContentProfile> {
    let def_path = dir.join("profile.json");
    let raw = fs::read_to_string(&def_path).map_err(|err| {
        CoreError::Config(format!("读取 {} 失败：{err}", def_path.display()))
    })?;
    let definition: ContentProfileDefinition = serde_json::from_str(&raw).map_err(|err| {
        CoreError::Config(format!("解析 {} 失败：{err}", def_path.display()))
    })?;
    validate_definition(&definition)?;
    if definition.id != dir_name {
        return Err(CoreError::Config(format!(
            "Profile 目录名 `{dir_name}` 与 profile.json 中的 id `{}` 不一致",
            definition.id
        )));
    }
    let match_md = read_prompt(dir, &definition.r#match)?;
    let analysis_md = read_prompt(dir, &definition.analysis)?;
    let enrichment_md = read_prompt(dir, &definition.enrichment.prompt)?;
    Ok(LoadedContentProfile {
        definition,
        match_md,
        analysis_md,
        enrichment_md,
        dir: dir.to_path_buf(),
        origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_profile_json(id: &str, extra: &str) -> String {
        format!(
            r#"{{
  "id": "{id}",
  "name": "Test Profile",
  "match": "match.md",
  "analysis": "analysis.md",
  "enrichment": {{
    "prompt": "enrichment.md",
    "blocks": [
      {{ "id": "summary", "type": "section", "primary": true }}
    ]
  }}{extra}
}}"#
        )
    }

    fn write_profile_files(dir: &Path, json: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("profile.json"), json).unwrap();
        fs::write(dir.join("match.md"), "match prompt\n").unwrap();
        fs::write(dir.join("analysis.md"), "analysis prompt\n").unwrap();
        fs::write(dir.join("enrichment.md"), "enrichment prompt\n").unwrap();
    }

    #[test]
    fn loads_all_twelve_builtin_profiles() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let (registry, errors) = ContentProfileRegistry::load(&paths, None).unwrap();
        assert!(errors.is_empty(), "unexpected load errors: {errors:?}");
        for id in [
            "tech-news",
            "tech-blog",
            "finance-news",
            "ai-creator",
            "ai-research",
            "open-source",
            "content-industry",
            "hardware",
            "biomed-life-sciences",
            "politics-economy",
            "world-news",
            "flightsim-news",
        ] {
            let p = registry.profiles.get(id).unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(p.origin, ContentProfileOrigin::Builtin);
            assert!(!p.match_md.is_empty());
            assert!(!p.analysis_md.is_empty());
            assert!(!p.enrichment_md.is_empty());
        }
        assert_eq!(registry.profiles["ai-creator"].definition.display_name(), "AI创作者");
        assert_eq!(registry.profiles.len(), 12);
    }

    #[test]
    fn display_name_for_locale_resolves_all_five_locales_with_fallbacks() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let (registry, errors) = ContentProfileRegistry::load(&paths, None).unwrap();
        assert!(errors.is_empty(), "unexpected load errors: {errors:?}");
        for (id, profile) in &registry.profiles {
            for locale in ["zh", "zh-CN", "zh-TW", "ja", "ko", "en"] {
                let val = profile
                    .definition
                    .display_names
                    .get(locale)
                    .map(|s| s.trim())
                    .unwrap_or("");
                assert!(
                    !val.is_empty(),
                    "profile {id} missing non-empty display_names[{locale}]"
                );
            }
            assert_eq!(
                profile.definition.display_name_for_locale("en"),
                profile.definition.display_names["en"]
            );
            assert_eq!(
                profile.definition.display_name_for_locale("ja"),
                profile.definition.display_names["ja"]
            );
            assert_eq!(
                profile.definition.display_name_for_locale("ko"),
                profile.definition.display_names["ko"]
            );
        }
        assert_eq!(
            registry.profiles["hardware"]
                .definition
                .display_name_for_locale("zh-TW"),
            "硬體"
        );
        assert_eq!(
            registry.profiles["tech-blog"]
                .definition
                .display_name_for_locale("zh-TW"),
            "科技部落格"
        );
        // Fallback check for custom profile containing only legacy `zh`.
        let mut custom = registry.profiles["tech-news"].definition.clone();
        custom.display_names.clear();
        custom.display_names.insert("zh".to_owned(), "科技新闻".to_owned());
        assert_eq!(custom.display_name_for_locale("zh-CN"), "科技新闻");
        assert_eq!(custom.display_name_for_locale("zh-TW"), "科技新闻");
        assert_eq!(custom.display_name_for_locale("en"), "Technology News");
        assert_eq!(custom.display_name_for_locale("fr"), "Technology News");
    }

    #[test]
    fn rejects_unknown_profile_json_field() {
        let raw = sample_profile_json("tech-news", r#", "unknown_field": true"#);
        let parsed = serde_json::from_str::<ContentProfileDefinition>(&raw);
        assert!(parsed.is_err());
    }

    #[test]
    fn rejects_duplicate_and_optional_primary_blocks() {
        let dup_primary = r#"{
  "id": "p1",
  "name": "Dup",
  "match": "match.md",
  "analysis": "analysis.md",
  "enrichment": {
    "prompt": "enrichment.md",
    "blocks": [
      { "id": "a", "primary": true },
      { "id": "b", "primary": true }
    ]
  }
}"#;
        let def: ContentProfileDefinition = serde_json::from_str(dup_primary).unwrap();
        assert!(validate_definition(&def).is_err());

        let opt_primary = r#"{
  "id": "p2",
  "name": "Opt",
  "match": "match.md",
  "analysis": "analysis.md",
  "enrichment": {
    "prompt": "enrichment.md",
    "blocks": [
      { "id": "a", "primary": true, "optional": true }
    ]
  }
}"#;
        let def: ContentProfileDefinition = serde_json::from_str(opt_primary).unwrap();
        assert!(validate_definition(&def).is_err());
    }

    #[test]
    fn rejects_prompt_path_traversal() {
        let tmp = tempdir().unwrap();
        let sub = tmp.path().join("profile");
        fs::create_dir_all(&sub).unwrap();
        fs::write(tmp.path().join("secret.md"), "nope").unwrap();
        assert!(read_prompt(&sub, "../secret.md").is_err());
    }

    #[test]
    fn user_override_beats_builtin() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let override_dir = paths.content_profiles_dir().join("tech-news");
        write_profile_files(&override_dir, &sample_profile_json("tech-news", ""));
        fs::write(override_dir.join("match.md"), "overridden match").unwrap();

        let (registry, errors) = ContentProfileRegistry::load(&paths, None).unwrap();
        assert!(errors.is_empty());
        let loaded = &registry.profiles["tech-news"];
        assert_eq!(loaded.origin, ContentProfileOrigin::Override);
        assert_eq!(loaded.match_md, "overridden match");
    }

    #[test]
    fn select_content_prefix_hmt_and_short_guard() {
        let text = "你好世界abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ结尾";
        let prefix = select_content(text, 10, ContentSampling::Prefix);
        assert_eq!(prefix.chars().count(), 10);
        assert!(prefix.starts_with("你好世界"));

        let hmt = select_content(text, 65, ContentSampling::HeadMiddleTail);
        assert!(hmt.contains("[Opening excerpt]"));
        assert!(hmt.contains("[Middle excerpt]"));
        assert!(hmt.contains("[Closing excerpt]"));
        assert!(hmt.chars().count() <= 65);
        assert!(hmt.ends_with("结尾"));

        // max_chars <= 57 must fall back to prefix without usize underflow
        let fallback_57 = select_content(text, 57, ContentSampling::HeadMiddleTail);
        assert_eq!(fallback_57, select_content(text, 57, ContentSampling::Prefix));
        let fallback_20 = select_content(text, 20, ContentSampling::HeadMiddleTail);
        assert_eq!(fallback_20, select_content(text, 20, ContentSampling::Prefix));
    }

    #[test]
    fn parse_profile_route_handles_null_auto_and_id() {
        assert_eq!(parse_profile_route(None), None);
        assert_eq!(parse_profile_route(Some(&serde_json::json!(null))), None);
        assert_eq!(parse_profile_route(Some(&serde_json::json!("auto"))), None);
        assert_eq!(
            parse_profile_route(Some(&serde_json::json!("tech-news"))),
            Some("tech-news".to_owned())
        );
    }

    #[test]
    fn missing_config_uses_defaults_and_rejects_disabled_default_profile() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let cfg = load_catalog_config_file(&paths).unwrap();
        assert_eq!(cfg.default_profile, "tech-news");
        assert!(cfg.policy_for("tech-news").enabled);
        assert_eq!(cfg.policy_for("tech-blog").decay_half_life_days, 21.0);
        assert_eq!(cfg.policy_for("finance-news").min_score, Some(7.0));
        assert!(cfg.policy_for("ai-creator").enabled);
        assert!(!cfg.policy_for("flightsim-news").enabled);

        let (registry, _) = ContentProfileRegistry::load(&paths, None).unwrap();
        let mut bad = cfg.clone();
        bad.default_profile = "flightsim-news".to_owned();
        assert!(bad.validate(&registry.profiles).is_err());
    }

    #[test]
    fn content_profiles_config_toml_roundtrip() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let (registry, _) = ContentProfileRegistry::load(&paths, None).unwrap();
        let mut cfg = ContentProfileCatalogConfig::default();
        cfg.profiles.insert(
            "tech-news".to_owned(),
            builtin_default_policy("tech-news").unwrap(),
        );
        cfg.validate(&registry.profiles).unwrap();
        save_catalog_config_file(&paths, &cfg).unwrap();
        let loaded = load_catalog_config_file(&paths).unwrap();
        assert_eq!(loaded, cfg);
    }
}
