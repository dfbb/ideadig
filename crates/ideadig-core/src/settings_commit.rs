//! Transactional core settings commit: pure pre-write validation, table-driven
//! 5-slot `same_url_origin` secret invalidation, and ordered persistence.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{
    MAX_BOOKMARKS_HARD_CAP, RecommendationConfig, RssSourceConfig, SecretStore, Settings,
    all_urls_share_origin_with, encode_rss_source_config, load_settings,
    normalize_search_platform, same_url_origin, save_settings, split_deeplx_urls,
};
use crate::content_profile::ContentProfileCatalog;
use crate::db::{Database, SourceRow};
use crate::error::{CoreError, Result};
use crate::paths::AppPaths;

#[derive(Debug, Clone)]
pub struct RssFeedDraft {
    pub id: String,
    pub title: String,
    pub xml_url: String,
    pub category: Option<String>,
    pub enabled: bool,
    pub profile_route: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlatformToggleDraft {
    pub platform: String,
    pub enabled: bool,
    pub profile_route: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SettingsCommitDraft {
    pub schedule_cron: String,
    pub daily_time: Option<String>,
    pub rss_interval_mins: u32,
    pub bookmark_interval_mins: u32,
    pub active_search_schedule_mins: u32,
    pub diting_auto_update: bool,
    pub debug_recommendation_log: bool,
    pub llm_base_url: String,
    pub llm_model: String,
    pub asr_base_url: String,
    pub asr_model: String,
    pub local_llm_base_url: String,
    pub local_llm_model: String,
    pub local_asr_base_url: String,
    pub local_asr_model: String,
    pub free_llm_fallback_enabled: bool,
    pub free_llm_auto_discover: bool,
    pub deeplx_urls: Vec<String>,
    pub recommendation: RecommendationConfig,
    pub max_bookmarks_per_platform: usize,
    pub active_search_max_per_hour: u32,
    pub active_search_interval_mins: u32,
    pub active_search_platforms: Vec<PlatformToggleDraft>,
    pub bookmark_platforms: Vec<PlatformToggleDraft>,
    pub corpus_dirs: Vec<String>,
    pub skill_dirs: Vec<String>,
    pub rss_feeds: Vec<RssFeedDraft>,
    pub llm_api_key_input: Option<String>,
    pub deeplx_token_input: Option<String>,
    pub asr_api_key_input: Option<String>,
    pub local_llm_api_key_input: Option<String>,
    pub local_asr_api_key_input: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsChangeSummary {
    pub reset_llm_concurrency_limiters: bool,
    pub reset_local_llm_health: bool,
    pub reset_local_asr_health: bool,
    pub free_translation_config_changed: bool,
    pub added_corpus_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct SettingsCommitOutcome {
    pub saved: Settings,
    pub changes: SettingsChangeSummary,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SecretSlot {
    OpenRouter,
    DeepLx,
    CloudAsr,
    LocalLlm,
    LocalAsr,
}

enum SecretOp {
    Set(String),
    Delete,
    Keep,
}

struct SecretSlotPlan {
    slot: SecretSlot,
    op: SecretOp,
}

fn plan_secret_op(input: Option<&str>, keep_when_empty: bool) -> SecretOp {
    if let Some(val) = input.map(str::trim).filter(|s| !s.is_empty()) {
        SecretOp::Set(val.to_owned())
    } else if keep_when_empty {
        SecretOp::Keep
    } else {
        SecretOp::Delete
    }
}

fn build_secret_plan(prev: &Settings, next: &Settings, draft: &SettingsCommitDraft) -> [SecretSlotPlan; 5] {
    let prev_deeplx_urls = split_deeplx_urls(&prev.deeplx_urls);
    [
        SecretSlotPlan {
            slot: SecretSlot::OpenRouter,
            op: plan_secret_op(
                draft.llm_api_key_input.as_deref(),
                same_url_origin(&prev.llm_base_url, &next.llm_base_url),
            ),
        },
        SecretSlotPlan {
            slot: SecretSlot::DeepLx,
            op: plan_secret_op(
                draft.deeplx_token_input.as_deref(),
                !next.deeplx_urls.is_empty()
                    && all_urls_share_origin_with(&next.deeplx_urls, &prev_deeplx_urls),
            ),
        },
        SecretSlotPlan {
            slot: SecretSlot::CloudAsr,
            op: plan_secret_op(
                draft.asr_api_key_input.as_deref(),
                same_url_origin(&prev.asr_base_url, &next.asr_base_url),
            ),
        },
        SecretSlotPlan {
            slot: SecretSlot::LocalLlm,
            op: plan_secret_op(
                draft.local_llm_api_key_input.as_deref(),
                !next.local_llm_base_url.trim().is_empty()
                    && same_url_origin(&prev.local_llm_base_url, &next.local_llm_base_url),
            ),
        },
        SecretSlotPlan {
            slot: SecretSlot::LocalAsr,
            op: plan_secret_op(
                draft.local_asr_api_key_input.as_deref(),
                !next.local_asr_base_url.trim().is_empty()
                    && same_url_origin(&prev.local_asr_base_url, &next.local_asr_base_url),
            ),
        },
    ]
}

fn apply_secret_plan(secrets: &SecretStore, plan: &[SecretSlotPlan; 5]) -> Result<()> {
    for entry in plan {
        match (entry.slot, &entry.op) {
            (SecretSlot::OpenRouter, SecretOp::Set(v)) => secrets.set_openrouter_token(v)?,
            (SecretSlot::OpenRouter, SecretOp::Delete) => secrets.delete_openrouter_token()?,
            (SecretSlot::DeepLx, SecretOp::Set(v)) => secrets.set_deeplx_token(v)?,
            (SecretSlot::DeepLx, SecretOp::Delete) => secrets.delete_deeplx_token()?,
            (SecretSlot::CloudAsr, SecretOp::Set(v)) => secrets.set_asr_api_key(v)?,
            (SecretSlot::CloudAsr, SecretOp::Delete) => secrets.delete_asr_api_key()?,
            (SecretSlot::LocalLlm, SecretOp::Set(v)) => secrets.set_local_llm_api_key(v)?,
            (SecretSlot::LocalLlm, SecretOp::Delete) => secrets.delete_local_llm_api_key()?,
            (SecretSlot::LocalAsr, SecretOp::Set(v)) => secrets.set_local_asr_api_key(v)?,
            (SecretSlot::LocalAsr, SecretOp::Delete) => secrets.delete_local_asr_api_key()?,
            (_, SecretOp::Keep) => {}
        }
    }
    Ok(())
}

/// Validates and commits settings, RSS sources, and encrypted secret slots.
///
/// Phase A runs purely in memory so any validation error aborts before modifying
/// SQLite, `secrets.enc`, or `settings.toml`.
/// Phase B persists in order: transactional RSS replacement, secret table update,
/// then atomic `settings.toml` write.
pub fn commit_settings(
    paths: &AppPaths,
    secrets: &SecretStore,
    db: &Database,
    catalog: &ContentProfileCatalog,
    draft: SettingsCommitDraft,
) -> Result<SettingsCommitOutcome> {
    // Phase A: Pure pre-write validation & normalization (zero writes).
    let prev = load_settings(paths)?;
    for feed in &draft.rss_feeds {
        if let Some(ref route_id) = feed.profile_route {
            catalog.validate_route(Some(route_id.as_str())).map_err(|e| {
                CoreError::InvalidInput(format!(
                    "RSS 源「{}」的内容 Profile 路由无效：{e}",
                    feed.title
                ))
            })?;
        }
    }
    let mut next_search_platform_profiles = BTreeMap::new();
    for plat in &draft.active_search_platforms {
        if let Some(ref route_id) = plat.profile_route {
            catalog.validate_route(Some(route_id.as_str())).map_err(|e| {
                CoreError::InvalidInput(format!(
                    "搜索平台「{}」的内容 Profile 路由无效：{e}",
                    plat.platform
                ))
            })?;
            next_search_platform_profiles.insert(
                normalize_search_platform(&plat.platform),
                route_id.trim().to_owned(),
            );
        }
    }
    draft.recommendation.validate()?;

    let mut next = prev.clone();
    next.search_platform_profiles = next_search_platform_profiles;
    next.schedule_cron = draft.schedule_cron.clone();
    if let Some(ref hhmm) = draft.daily_time {
        next.daily_time = hhmm.clone();
    }
    next.rss_interval_mins = draft.rss_interval_mins;
    next.bookmark_interval_mins = draft.bookmark_interval_mins;
    next.active_search_schedule_mins = draft.active_search_schedule_mins;
    next.diting_auto_update = draft.diting_auto_update;
    next.debug_recommendation_log = draft.debug_recommendation_log;
    next.llm_base_url = draft.llm_base_url.clone();
    next.llm_model = draft.llm_model.clone();
    next.asr_base_url = draft.asr_base_url.clone();
    next.asr_model = draft.asr_model.clone();
    next.local_llm_base_url = draft.local_llm_base_url.clone();
    next.local_llm_model = draft.local_llm_model.clone();
    next.local_asr_base_url = draft.local_asr_base_url.clone();
    next.local_asr_model = draft.local_asr_model.clone();
    next.free_llm_fallback_enabled = draft.free_llm_fallback_enabled;
    next.free_llm_auto_discover = draft.free_llm_auto_discover;
    next.deeplx_urls = split_deeplx_urls(&draft.deeplx_urls);
    next.recommendation = draft.recommendation.clone();
    next.max_bookmarks_per_platform = draft
        .max_bookmarks_per_platform
        .clamp(1, MAX_BOOKMARKS_HARD_CAP);
    next.active_search_max_per_hour = draft.active_search_max_per_hour.clamp(1, 500);
    next.active_search_interval_mins = draft.active_search_interval_mins.min(60);
    next.enabled_search_platforms = draft
        .active_search_platforms
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.platform.clone())
        .collect();
    next.enabled_bookmark_platforms = draft
        .bookmark_platforms
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.platform.clone())
        .collect();
    next.corpus_dirs = dedup_dir_paths(&draft.corpus_dirs);
    next.extra_skill_dirs = normalize_extra_skill_dirs(&paths.skills_dir(), &draft.skill_dirs);
    next.normalize();

    let secret_plan = build_secret_plan(&prev, &next, &draft);
    let is_set = |slot: SecretSlot| {
        secret_plan
            .iter()
            .any(|entry| entry.slot == slot && matches!(entry.op, SecretOp::Set(_)))
    };

    let prev_deeplx_urls = split_deeplx_urls(&prev.deeplx_urls);
    let added_corpus_dirs: Vec<PathBuf> = next
        .corpus_dirs
        .iter()
        .filter(|dir| {
            dir.is_dir()
                && !prev
                    .corpus_dirs
                    .iter()
                    .any(|old| same_dir_path(old, dir))
        })
        .cloned()
        .collect();

    let changes = SettingsChangeSummary {
        reset_llm_concurrency_limiters: prev.llm_base_url.trim() != next.llm_base_url.trim()
            || prev.llm_model.trim() != next.llm_model.trim()
            || prev.local_llm_base_url.trim() != next.local_llm_base_url.trim()
            || prev.local_llm_model.trim() != next.local_llm_model.trim(),
        reset_local_llm_health: prev.local_llm_base_url.trim() != next.local_llm_base_url.trim()
            || prev.local_llm_model.trim() != next.local_llm_model.trim()
            || is_set(SecretSlot::LocalLlm),
        reset_local_asr_health: prev.local_asr_base_url.trim() != next.local_asr_base_url.trim()
            || prev.local_asr_model.trim() != next.local_asr_model.trim()
            || is_set(SecretSlot::LocalAsr),
        free_translation_config_changed: next.deeplx_urls != prev_deeplx_urls
            || is_set(SecretSlot::DeepLx)
            || next.free_llm_fallback_enabled != prev.free_llm_fallback_enabled
            || next.free_llm_auto_discover != prev.free_llm_auto_discover,
        added_corpus_dirs,
    };

    let rss_rows: Vec<SourceRow> = draft
        .rss_feeds
        .into_iter()
        .map(|feed| {
            let cfg_json = encode_rss_source_config(&RssSourceConfig {
                title: feed.title,
                xml_url: feed.xml_url,
                category: feed.category,
                profile_route: feed.profile_route,
            });
            SourceRow {
                id: feed.id,
                kind: "rss".to_owned(),
                platform: "rss".to_owned(),
                config_json: cfg_json,
                cursor: None,
                etag: None,
                last_modified: None,
                enabled: feed.enabled,
                last_sync_at: None,
                last_error: None,
            }
        })
        .collect();

    // Phase B: Ordered persistence (SQLite tx -> secrets -> atomic settings.toml).
    db.replace_rss_sources(&rss_rows)?;
    secrets.purge_legacy_translate_keys()?;
    apply_secret_plan(secrets, &secret_plan)?;
    save_settings(paths, &next)?;

    Ok(SettingsCommitOutcome {
        saved: next,
        changes,
    })
}

/// Compares two directory paths using canonical paths when both exist.
pub fn same_dir_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Trims, drops empty entries, and deduplicates directory paths.
pub fn dedup_dir_paths(raw_dirs: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for raw in raw_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !out.iter().any(|existing| same_dir_path(existing, &path)) {
            out.push(path);
        }
    }
    out
}

pub fn normalize_extra_skill_dirs(builtin_skills_dir: &Path, raw_dirs: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for raw in raw_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains("<data_dir>") {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if same_dir_path(&path, builtin_skills_dir)
            || out.iter().any(|existing| same_dir_path(existing, &path))
        {
            continue;
        }
        out.push(path);
    }
    out
}
