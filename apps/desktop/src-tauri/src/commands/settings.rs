//! Settings, appearance, desktop widget, diagnostics, external paths, job runs, and storage commands.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use ideadig_connectors::parse_opml;
use ideadig_core::{
    AppPaths, DEFAULT_LLM_INITIAL_CONCURRENCY, LlmClient, LlmConcurrencyLimiter,
    LocalGpuPriorityLimiter, MAX_BOOKMARKS_HARD_CAP, PoolFeedbackEvent, RecommendationConfig,
    SourceRow, SyncTrigger, load_settings, normalize_search_platform, same_url_origin,
    save_settings as core_save_settings,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tracing::warn;
use uuid::Uuid;

use super::dto::{
    ApiConnectivityResult, CancelCollectionTaskRequest, CancelCollectionTaskResult,
    CheckDitingUpdateRequest, ChromeBridgeDiagnostics, ClearGeneratedProfileResult,
    DiscoverFreeLlmResult, DitingUpdateResult, FeedTabFilter, FreeServiceHealthSummary,
    FreeServicesTestResult, ImportOpmlRequest, ImportOpmlResult, JobKind, JobRunRecord, JobStatus,
    MoveDesktopWidgetRequest, OpenExternalPathRequest, PickDirectoryRequest, PlatformAuthStatus,
    PlatformBookmarkStat, PlatformToggleConfig, RecommendationConfigDto,
    ResizeDesktopWidgetRequest, RssFeedSource, SettingsConfig, StorageDirectoriesStatus,
    SyncBookmarksRequest, SyncBookmarksResult, TestApiConnectivityRequest, TestFreeServicesRequest,
    ThemeMode, TriggerPlatformLoginRequest, TriggerPlatformLoginResult, UiAppearanceUpdateRequest,
    UiPrefsDto, UpdateStorageDirectoryRequest, UpdateStorageDirectoryResult, WidgetFeedMode,
};
use crate::connectivity::{
    all_urls_share_origin_with, run_api_connectivity_test, run_free_services_test,
    split_deeplx_urls,
};
use crate::i18n::LocaleMode;
use crate::state::AppState;
use crate::storage_migration::{apply_storage_directory_update, build_storage_directories_status};

impl ThemeMode {
    pub fn preference(self) -> String {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
            Self::CatppuccinMocha => "catppuccin_mocha",
            Self::CatppuccinLatte => "catppuccin_latte",
            Self::TokyoNight => "tokyo_night",
            Self::TokyoNightDay => "tokyo_night_day",
            Self::Dracula => "dracula",
            Self::GruvboxDark => "gruvbox_dark",
            Self::Nord => "nord",
            Self::RosePine => "rose_pine",
            Self::SolarizedDark => "solarized_dark",
            Self::SolarizedLight => "solarized_light",
        }
        .to_owned()
    }

    pub fn from_preference(theme: &str) -> Self {
        let normalized: String = theme
            .trim()
            .chars()
            .map(|c| {
                if c == ' ' || c == '-' {
                    '_'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        match normalized.as_str() {
            "dark" => Self::Dark,
            "system" => Self::System,
            "catppuccin_mocha" => Self::CatppuccinMocha,
            "catppuccin_latte" => Self::CatppuccinLatte,
            "tokyo_night" | "tokyonight" => Self::TokyoNight,
            "tokyo_night_day" | "tokyonight_day" => Self::TokyoNightDay,
            "dracula" => Self::Dracula,
            "gruvbox_dark" => Self::GruvboxDark,
            "nord" => Self::Nord,
            "rose_pine" => Self::RosePine,
            "solarized_dark" => Self::SolarizedDark,
            "solarized_light" => Self::SolarizedLight,
            _ => Self::Light,
        }
    }
}

impl WidgetFeedMode {
    fn preference(self) -> String {
        match self {
            Self::All => "all",
            Self::Recommended => "recommended",
        }
        .to_owned()
    }

    fn from_preference(mode: &str) -> Self {
        if mode.trim().eq_ignore_ascii_case("recommended") {
            Self::Recommended
        } else {
            Self::All
        }
    }
}

fn ui_prefs_to_dto(prefs: &crate::state::UiPrefs) -> UiPrefsDto {
    UiPrefsDto {
        theme: ThemeMode::from_preference(&prefs.theme),
        locale: LocaleMode::from_preference(&prefs.locale),
        tray_enabled: prefs.tray_enabled,
        desktop_widget_enabled: prefs.desktop_widget_enabled,
        widget_x: prefs.widget_x,
        widget_y: prefs.widget_y,
        widget_width: prefs.widget_width,
        widget_height: prefs.widget_height,
        ui_font_family: prefs.ui_font_family.clone(),
        ui_font_size: prefs.ui_font_size,
        widget_font_family: prefs.widget_font_family.clone(),
        widget_font_size: prefs.widget_font_size,
        widget_feed_mode: WidgetFeedMode::from_preference(&prefs.widget_feed_mode),
        widget_page_interval_secs: prefs.widget_page_interval_secs,
    }
}

// 切换外观不应重新配置模型、订阅、调度器和文件监听。
#[tauri::command(rename_all = "snake_case")]
pub async fn theme_preference(
    theme: Option<ThemeMode>,
    state: State<'_, Arc<AppState>>,
) -> Result<ThemeMode, String> {
    let prefs = if let Some(theme) = theme {
        let updated = state
            .update_ui_prefs(|p| p.theme = theme.preference())
            .map_err(|e| e.to_string())?;
        if let Some(app) = state.app_handle() {
            let latest = read_ui_appearance(state.inner());
            let _ = app.emit("ui_prefs_updated", latest);
        }
        updated
    } else {
        state
            .ui_prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    };
    Ok(ThemeMode::from_preference(&prefs.theme))
}

pub fn read_ui_appearance(state: &AppState) -> UiPrefsDto {
    let prefs = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    ui_prefs_to_dto(&prefs)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_ui_appearance(
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    Ok(read_ui_appearance(state.inner()))
}

pub fn apply_ui_appearance(
    state: &AppState,
    req: UiAppearanceUpdateRequest,
) -> Result<UiPrefsDto, String> {
    if req.reset_widget_bounds {
        crate::widget::cancel_pending_move_persist();
    }
    let restore_position = req.reset_widget_bounds;
    let locale_requested = req.locale.is_some();
    let prev_locale = crate::i18n::active_locale();
    let updated = state
        .update_ui_prefs(|prefs| {
            if let Some(theme) = req.theme {
                prefs.theme = theme.preference();
            }
            if let Some(locale) = req.locale {
                prefs.locale = locale.preference();
            }
            if let Some(tray_enabled) = req.tray_enabled {
                prefs.tray_enabled = tray_enabled;
            }
            if let Some(enabled) = req.desktop_widget_enabled {
                prefs.desktop_widget_enabled = enabled;
            }
            if let Some(font_family) = req.ui_font_family {
                prefs.ui_font_family = font_family;
            }
            if let Some(font_size) = req.ui_font_size {
                prefs.ui_font_size = font_size;
            }
            if let Some(font_family) = req.widget_font_family {
                prefs.widget_font_family = font_family;
            }
            if let Some(font_size) = req.widget_font_size {
                prefs.widget_font_size = font_size;
            }
            if let Some(feed_mode) = req.widget_feed_mode {
                prefs.widget_feed_mode = feed_mode.preference();
            }
            if let Some(interval) = req.widget_page_interval_secs {
                prefs.widget_page_interval_secs = interval;
            }
            if req.reset_widget_bounds {
                prefs.widget_x = None;
                prefs.widget_y = None;
                prefs.widget_width = crate::widget::DEFAULT_WIDGET_WIDTH;
                prefs.widget_height = crate::widget::DEFAULT_WIDGET_HEIGHT;
            }
        })
        .map_err(|e| e.to_string())?;
    let next_locale =
        crate::i18n::apply_locale_mode(LocaleMode::from_preference(&updated.locale));
    if let Some(app) = state.app_handle() {
        if locale_requested || next_locale != prev_locale {
            #[cfg(target_os = "macos")]
            if let Err(err) = crate::apply_macos_menu(&app, next_locale) {
                warn!("failed to refresh macOS menu after locale switch: {err}");
            }
            crate::tray::refresh_tray_menu(&app, next_locale);
        }
        crate::widget::sync_desktop_widget_window_with_opts(&app, restore_position);
        let latest = read_ui_appearance(state);
        let _ = app.emit("ui_prefs_updated", latest.clone());
        return Ok(latest);
    }
    Ok(ui_prefs_to_dto(&updated))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn update_ui_appearance(
    req: UiAppearanceUpdateRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    apply_ui_appearance(state.inner(), req)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn resize_desktop_widget(
    req: ResizeDesktopWidgetRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    let prefs = crate::widget::resize_desktop_widget_window(
        &app,
        state.inner(),
        req.width,
        req.height,
        req.persist,
    )
    .await?;
    Ok(ui_prefs_to_dto(&prefs))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn move_desktop_widget(
    req: MoveDesktopWidgetRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    let prefs = crate::widget::move_desktop_widget_window(
        &app,
        state.inner(),
        req.drag_seq,
        req.dx,
        req.dy,
        req.persist,
    )
    .await?;
    Ok(ui_prefs_to_dto(&prefs))
}

pub fn mark_item_read_quiet(
    state: &AppState,
    item_id: String,
) -> Result<bool, String> {
    let changed = state
        .db()
        .mark_feed_item_read_if_unread(&item_id)
        .map_err(|e| e.to_string())?;
    if changed
        && let Some(app) = state.app_handle()
    {
        let _ = app.emit("widget_item_read", item_id);
    }
    Ok(changed)
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WidgetOpenItemEvent {
    pub item_id: String,
    pub feed_date: String,
    pub target_tab: FeedTabFilter,
    pub platform: String,
}

pub fn resolve_widget_open_item(
    state: &AppState,
    item_id: String,
) -> Result<WidgetOpenItemEvent, String> {
    let row = state
        .db()
        .get_article(&item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "未找到对应条目".to_owned())?;
    let _ = state.task_coordinator().feed_pool().record_feedback(
        &item_id,
        PoolFeedbackEvent::WidgetClick,
        Utc::now(),
        row.feed_date.as_deref(),
    );

    let target_tab = if row.is_bookmark {
        FeedTabFilter::Bookmarks
    } else if row.in_pool {
        FeedTabFilter::Recommended
    } else if row.platform.eq_ignore_ascii_case("rss") {
        FeedTabFilter::All
    } else {
        FeedTabFilter::ActiveSearch
    };

    let feed_date = row
        .feed_date
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());

    Ok(WidgetOpenItemEvent {
        item_id: row.id,
        feed_date,
        target_tab,
        platform: row.platform,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn open_widget_item_in_main(
    item_id: String,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<WidgetOpenItemEvent, String> {
    let state = Arc::clone(state.inner());
    let ev = tokio::task::spawn_blocking(move || resolve_widget_open_item(&state, item_id))
    .await
    .map_err(|e| e.to_string())??;

    crate::tray::show_main_window(&app);
    let _ = app.emit_to("main", "widget_open_feed_item", ev.clone());
    Ok(ev)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mark_feed_item_read_quiet(
    item_id: String,
    widget_only: Option<bool>,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let state = Arc::clone(state.inner());
    let widget_only = widget_only.unwrap_or(false);
    tokio::task::spawn_blocking(move || {
        if widget_only {
            state.task_coordinator()
                .feed_pool()
                .record_feedback(&item_id, PoolFeedbackEvent::WidgetClick, Utc::now(), None)
                .map(|o| o.recorded)
                .map_err(|e| e.to_string())
        } else {
            mark_item_read_quiet(&state, item_id)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

// 34. get_settings
#[tauri::command(rename_all = "snake_case")]
pub async fn get_settings(state: State<'_, Arc<AppState>>) -> Result<SettingsConfig, String> {
    let state = Arc::clone(state.inner());
    let _ = state.refresh_free_service_health().await;
    tokio::task::spawn_blocking(move || build_settings_dto(&state))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn apply_settings(
    state: &Arc<AppState>,
    settings: SettingsConfig,
) -> Result<SettingsConfig, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let db = state.db();
    let mut core_settings = load_settings(&paths).map_err(|e| e.to_string())?;
    let catalog = state.task_coordinator().profile_catalog();
    for feed in &settings.rss_feeds {
        if let Some(ref route_id) = feed.profile_route {
            catalog
                .validate_route(Some(route_id.as_str()))
                .map_err(|e| format!("RSS 源「{}」的内容 Profile 路由无效：{e}", feed.title))?;
        }
    }
    let mut next_search_platform_profiles = BTreeMap::new();
    for plat in &settings.active_search_platforms {
        if let Some(ref route_id) = plat.profile_route {
            catalog
                .validate_route(Some(route_id.as_str()))
                .map_err(|e| format!("搜索平台「{}」的内容 Profile 路由无效：{e}", plat.platform))?;
            next_search_platform_profiles
                .insert(normalize_search_platform(&plat.platform), route_id.trim().to_owned());
        }
    }
    core_settings.search_platform_profiles = next_search_platform_profiles;
    core_settings.schedule_cron = settings.schedule_cron.clone();
    if let Some(hhmm) = extract_hhmm(&settings.schedule_time_label) {
        core_settings.daily_time = hhmm;
    }
    core_settings.rss_interval_mins = settings.rss_interval_mins;
    core_settings.bookmark_interval_mins = settings.bookmark_interval_mins;
    core_settings.active_search_schedule_mins = settings.active_search_schedule_mins;
    core_settings.diting_auto_update = settings.diting_auto_update;
    core_settings.debug_recommendation_log = settings.debug_recommendation_log;
    let prev_llm_base_url = core_settings.llm_base_url.clone();
    let prev_llm_model = core_settings.llm_model.clone();
    let prev_asr_base_url = core_settings.asr_base_url.clone();
    let prev_local_llm_base_url = core_settings.local_llm_base_url.clone();
    let prev_local_llm_model = core_settings.local_llm_model.clone();
    let prev_local_asr_base_url = core_settings.local_asr_base_url.clone();
    let prev_local_asr_model = core_settings.local_asr_model.clone();
    let prev_deeplx_urls = split_deeplx_urls(&core_settings.deeplx_urls);
    let prev_free_llm_fallback_enabled = core_settings.free_llm_fallback_enabled;
    let prev_free_llm_auto_discover = core_settings.free_llm_auto_discover;
    let deeplx_token_provided = settings
        .deeplx_token_input
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    core_settings.llm_base_url = settings.llm_base_url.clone();
    core_settings.llm_model = settings.llm_model.clone();
    core_settings.asr_base_url = settings.asr_base_url.clone();
    core_settings.asr_model = settings.asr_model.clone();
    core_settings.local_llm_base_url = settings.local_llm_base_url.clone();
    core_settings.local_llm_model = settings.local_llm_model.clone();
    core_settings.local_asr_base_url = settings.local_asr_base_url.clone();
    core_settings.local_asr_model = settings.local_asr_model.clone();
    core_settings.free_llm_fallback_enabled = settings.free_llm_fallback_enabled;
    core_settings.free_llm_auto_discover = settings.free_llm_auto_discover;
    core_settings.deeplx_urls = split_deeplx_urls(&settings.deeplx_urls);
    core_settings.recommendation = RecommendationConfig::from(settings.recommendation.clone());
    core_settings.max_bookmarks_per_platform =
        (settings.max_bookmarks_per_platform as usize).clamp(1, MAX_BOOKMARKS_HARD_CAP);
    core_settings.active_search_max_per_hour = settings.active_search_max_per_hour.clamp(1, 500);
    core_settings.active_search_interval_mins = settings.active_search_interval_mins.min(60);
    core_settings.enabled_search_platforms = settings
        .active_search_platforms
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.platform.clone())
        .collect();
    core_settings.enabled_bookmark_platforms = settings
        .bookmark_platforms
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.platform.clone())
        .collect();
    let prev_corpus_dirs = core_settings.corpus_dirs.clone();
    core_settings.corpus_dirs = dedup_dir_paths(&settings.corpus_dirs);
    core_settings.extra_skill_dirs =
        normalize_extra_skill_dirs(&paths.skills_dir(), &settings.skill_dirs);

    core_settings.normalize();
    core_save_settings(&paths, &core_settings).map_err(|e| e.to_string())?;
    state
        .social()
        .set_diting_auto_update(core_settings.diting_auto_update);

    // Persist secrets in local AES-256-GCM encrypted file (never in settings.toml or models.json).
    secrets
        .purge_legacy_translate_keys()
        .map_err(|e| e.to_string())?;
    if let Some(token) = settings
        .llm_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_openrouter_token(token)
            .map_err(|e| e.to_string())?;
    } else if !same_url_origin(&prev_llm_base_url, &core_settings.llm_base_url) {
        secrets
            .delete_openrouter_token()
            .map_err(|e| e.to_string())?;
    }
    if let Some(deeplx_token) = settings
        .deeplx_token_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_deeplx_token(deeplx_token)
            .map_err(|e| e.to_string())?;
    } else if core_settings.deeplx_urls.is_empty()
        || !all_urls_share_origin_with(&core_settings.deeplx_urls, &prev_deeplx_urls)
    {
        secrets
            .delete_deeplx_token()
            .map_err(|e| e.to_string())?;
    }
    if let Some(asr_key) = settings
        .asr_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_asr_api_key(asr_key)
            .map_err(|e| e.to_string())?;
    } else if !same_url_origin(&prev_asr_base_url, &core_settings.asr_base_url) {
        secrets
            .delete_asr_api_key()
            .map_err(|e| e.to_string())?;
    }

    let mut local_llm_key_changed = false;
    if let Some(token) = settings
        .local_llm_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_local_llm_api_key(token)
            .map_err(|e| e.to_string())?;
        local_llm_key_changed = true;
    } else if core_settings.local_llm_base_url.trim().is_empty()
        || !same_url_origin(&prev_local_llm_base_url, &core_settings.local_llm_base_url)
    {
        secrets
            .delete_local_llm_api_key()
            .map_err(|e| e.to_string())?;
    }
    let mut local_asr_key_changed = false;
    if let Some(asr_key) = settings
        .local_asr_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_local_asr_api_key(asr_key)
            .map_err(|e| e.to_string())?;
        local_asr_key_changed = true;
    } else if core_settings.local_asr_base_url.trim().is_empty()
        || !same_url_origin(&prev_local_asr_base_url, &core_settings.local_asr_base_url)
    {
        secrets
            .delete_local_asr_api_key()
            .map_err(|e| e.to_string())?;
    }

    // Reset health state for any local slot whose endpoint, model, or key changed.
    if prev_local_llm_base_url.trim() != core_settings.local_llm_base_url.trim()
        || prev_local_llm_model.trim() != core_settings.local_llm_model.trim()
        || local_llm_key_changed
    {
        state.local_model_health.llm.mark_available();
    }
    if prev_local_asr_base_url.trim() != core_settings.local_asr_base_url.trim()
        || prev_local_asr_model.trim() != core_settings.local_asr_model.trim()
        || local_asr_key_changed
    {
        state.local_model_health.asr.mark_available();
    }

    // Persist RSS feed enabled flags, entries, and deletions into SQLite sources table.
    // Pass None for last_sync_at/last_error so ON CONFLICT atomically preserves DB runtime state.
    let mut keep_ids: HashSet<String> = HashSet::with_capacity(settings.rss_feeds.len());
    for feed in &settings.rss_feeds {
        keep_ids.insert(feed.id.clone());
        let mut cfg_obj = serde_json::Map::new();
        cfg_obj.insert("title".to_owned(), json!(feed.title));
        cfg_obj.insert("xml_url".to_owned(), json!(feed.xml_url));
        cfg_obj.insert("category".to_owned(), json!(feed.category));
        if let Some(ref route_id) = feed.profile_route {
            cfg_obj.insert("profile_route".to_owned(), json!(route_id.trim()));
        }
        let cfg_json = Value::Object(cfg_obj).to_string();
        let _ = db.upsert_source(&SourceRow {
            id: feed.id.clone(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: cfg_json,
            cursor: None,
            etag: None,
            last_modified: None,
            enabled: feed.enabled,
            last_sync_at: None,
            last_error: None,
        });
    }
    db.delete_rss_sources_except(&keep_ids)
        .map_err(|e| e.to_string())?;

    state
        .update_ui_prefs(|prefs| {
            prefs.catch_up_on_start = settings.catch_up_on_start;
            prefs.schedule_time_label = settings.schedule_time_label.clone();
        })
        .map_err(|e| e.to_string())?;
    if prev_llm_base_url.trim() != core_settings.llm_base_url.trim()
        || prev_llm_model.trim() != core_settings.llm_model.trim()
        || prev_local_llm_base_url.trim() != core_settings.local_llm_base_url.trim()
        || prev_local_llm_model.trim() != core_settings.local_llm_model.trim()
    {
        LlmConcurrencyLimiter::global().reset(DEFAULT_LLM_INITIAL_CONCURRENCY);
        LocalGpuPriorityLimiter::global().reset(DEFAULT_LLM_INITIAL_CONCURRENCY);
    }
    state.refresh_clients().await.map_err(|e| e.to_string())?;
    state.restart_watcher(core_settings.corpus_dirs.clone());
    state.task_coordinator().restart_scheduler();

    let added_corpus_dirs: Vec<PathBuf> = core_settings
        .corpus_dirs
        .iter()
        .filter(|dir| {
            dir.is_dir()
                && !prev_corpus_dirs
                    .iter()
                    .any(|old| same_dir_path(old, dir))
        })
        .cloned()
        .collect();
    if !state.task_coordinator().has_interests_ready() {
        let _ = state.db().set_interest_inputs_dirty(true);
        state.task_coordinator()
            .try_trigger_immediate_icebreaker_if_needed("保存设置")
            .await;
    } else if !added_corpus_dirs.is_empty() {
        let st_bg = Arc::clone(state);
        tokio::spawn(async move {
            let paths = st_bg.paths();
            let db = st_bg.db();
            let count = added_corpus_dirs.len();
            let dirs_for_task = added_corpus_dirs.clone();
            let res = tokio::task::spawn_blocking(move || {
                let dummy_llm = LlmClient::new("", "", "")?;
                let svc =
                    ideadig_core::ColdStartService::new(paths, db, dummy_llm, None, None);
                svc.reconcile_watched_dirs(&dirs_for_task)
            })
            .await;
            match res {
                Ok(Ok(report)) if !report.newly_ingested_docs.is_empty() => {
                    st_bg.handle_newly_ingested_personal_docs(
                        report.newly_ingested_docs,
                        &format!("新增 {count} 个本地个人文档目录"),
                    );
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    warn!("reconcile added corpus dirs failed: {err}");
                }
                Err(err) => {
                    warn!("reconcile added corpus dirs task panicked: {err}");
                }
            }
        });
    }

    let _ = state.refresh_free_service_health().await;
    let free_translation_config_changed = core_settings.deeplx_urls != prev_deeplx_urls
        || deeplx_token_provided
        || core_settings.free_llm_fallback_enabled != prev_free_llm_fallback_enabled
        || core_settings.free_llm_auto_discover != prev_free_llm_auto_discover;
    if free_translation_config_changed {
        let state_tq = Arc::clone(state);
        tokio::spawn(async move {
            let _ = state_tq.task_coordinator()
                .submit_translation(
                    crate::task_coordinator::TranslationTrigger::FreeServiceRecovered,
                )
                .await;
        });
    }
    build_settings_dto(state)
}

// 35. save_settings
#[tauri::command(rename_all = "snake_case")]
pub async fn save_settings(
    settings: SettingsConfig,
    state: State<'_, Arc<AppState>>,
) -> Result<SettingsConfig, String> {
    apply_settings(state.inner(), settings).await
}

// 36. import_opml
#[tauri::command(rename_all = "snake_case")]
pub async fn import_opml(
    req: ImportOpmlRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ImportOpmlResult, String> {
    let xml = if let Some(raw) = req.opml_xml.filter(|s| !s.trim().is_empty()) {
        raw
    } else if let Some(path) = req.file_path.filter(|s| !s.trim().is_empty()) {
        fs::read_to_string(path).map_err(|e| e.to_string())?
    } else {
        return Err("Either opml_xml or file_path must be provided".to_owned());
    };

    let db = state.db();
    let feeds = parse_opml(&xml).map_err(|e| e.to_string())?;
    let existing = db
        .list_sources(Some("rss"))
        .map_err(|e| e.to_string())?;
    let mut existing_urls: HashSet<String> = existing
        .iter()
        .filter_map(|s| {
            serde_json::from_str::<Value>(&s.config_json)
                .ok()
                .and_then(|v| v.get("xml_url").and_then(Value::as_str).map(str::to_owned))
        })
        .collect();

    let mut imported_count = 0u32;
    for feed in feeds {
        if existing_urls.insert(feed.xml_url.clone()) {
            let cfg_json = json!({
                "title": feed.title,
                "xml_url": feed.xml_url,
                "html_url": feed.html_url,
                "category": feed.category,
            })
            .to_string();
            db.upsert_source(&SourceRow {
                    id: format!("rss_{}", Uuid::new_v4().simple()),
                    kind: "rss".to_owned(),
                    platform: "rss".to_owned(),
                    config_json: cfg_json,
                    cursor: None,
                    etag: None,
                    last_modified: None,
                    enabled: true,
                    last_sync_at: None,
                    last_error: None,
                })
                .map_err(|e| e.to_string())?;
            imported_count += 1;
        }
    }

    let total_feeds = db
        .list_sources(Some("rss"))
        .map(|v| v.len() as u32)
        .unwrap_or(imported_count);

    Ok(ImportOpmlResult {
        imported_count,
        total_feeds,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn test_api_connectivity(
    req: Option<TestApiConnectivityRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<ApiConnectivityResult, String> {
    run_api_connectivity_test(state.inner(), req).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn test_free_services(
    req: Option<TestFreeServicesRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<FreeServicesTestResult, String> {
    run_free_services_test(state.inner(), req).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn discover_free_llm_endpoints(
    state: State<'_, Arc<AppState>>,
) -> Result<DiscoverFreeLlmResult, String> {
    let report = state
        .free_llm()
        .discover_now()
        .await
        .map_err(|e| e.to_string())?;
    let health = state.refresh_free_service_health().await;
    Ok(DiscoverFreeLlmResult {
        not_modified: report.not_modified,
        candidates_found: report.candidates_found as u32,
        probed_count: report.probed_count as u32,
        active_count: report.active_count as u32,
        health,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn reset_free_service_cooldowns(
    state: State<'_, Arc<AppState>>,
) -> Result<FreeServiceHealthSummary, String> {
    state.free_translator().reset_cooldowns().await;
    state.free_llm().reset_cooldowns().await;
    let health = state.refresh_free_service_health().await;
    let state_tq = Arc::clone(state.inner());
    tokio::spawn(async move {
        let _ = state_tq.task_coordinator()
            .submit_translation(crate::task_coordinator::TranslationTrigger::FreeServiceRecovered)
            .await;
    });
    Ok(health)
}

// 38. check_chrome_bridge
#[tauri::command(rename_all = "snake_case")]
pub async fn check_chrome_bridge(
    state: State<'_, Arc<AppState>>,
) -> Result<ChromeBridgeDiagnostics, String> {
    let social = state.social();
    // Bind L2 embedded bridge (19825) and warm up L1 diting sidecar concurrently so a cold start
    // does not fast-fail before diting launches or Chrome extension reconnects.
    let (_, _) = tokio::join!(
        social.bridge_status(),
        social.webcli().ensure_diting_running(),
    );
    let mut bridge = social.bridge_status().await;
    let bridge_connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
    let endpoint = format!("http://127.0.0.1:{}", bridge.port);
    let targets = ["twitter", "zhihu", "weibo", "reddit"];

    // Fast-fail when neither L1 diting nor L2 Chrome Extension is connected.
    let platforms = if !bridge_connected {
        targets
            .iter()
            .map(|p| PlatformAuthStatus {
                platform: (*p).to_owned(),
                logged_in: false,
                account_hint: None,
                message: "Chrome 扩展未连接，请在 Chrome 中启用 OpenCLI Browser Bridge 扩展"
                    .to_owned(),
            })
            .collect()
    } else {
        state.task_coordinator().mark_chrome_bridge_connected();
        let rows = match social.auth_status(&targets).await {
            Ok(rows) => {
                let enabled_social: HashSet<String> = load_settings(&state.paths())
                    .map(|s| {
                        s.enabled_bookmark_platforms
                            .into_iter()
                            .chain(s.enabled_search_platforms)
                            .map(|p| {
                                let lower = p.trim().to_ascii_lowercase();
                                if lower == "x" {
                                    "twitter".to_owned()
                                } else {
                                    lower
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let scope_vec: Vec<String> =
                    targets.iter().map(|s| (*s).to_owned()).collect();
                let unauth: Vec<String> = rows
                    .iter()
                    .filter(|r| {
                        let site = r.site.trim().to_ascii_lowercase();
                        let norm = if site == "x" { "twitter" } else { site.as_str() };
                        r.logged_in == Some(false) && enabled_social.contains(norm)
                    })
                    .map(|r| r.site.clone())
                    .collect();
                state.task_coordinator().set_chrome_unauthenticated_platforms_for_scope(&scope_vec, &unauth, false);

                rows.into_iter()
                    .map(|r| PlatformAuthStatus {
                        platform: r.site,
                        logged_in: r.logged_in.unwrap_or(false),
                        account_hint: (!r.identity.trim().is_empty()).then_some(r.identity),
                        message: r.error.unwrap_or(r.status),
                    })
                    .collect()
            }
            Err(err) => targets
                .iter()
                .map(|p| PlatformAuthStatus {
                    platform: (*p).to_owned(),
                    logged_in: false,
                    account_hint: None,
                    message: err.to_string(),
                })
                .collect(),
        };
        bridge = social.bridge_status().await;
        rows
    };

    let connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
    Ok(ChromeBridgeDiagnostics {
        connected,
        endpoint,
        extension_version: bridge.extension_version.or(bridge.daemon_version),
        diting_running: bridge.diting_running,
        diting_version: bridge.diting_version,
        diting_source: bridge.diting_source.map(diting_source_string),
        extension_connected: bridge.extension_connected,
        diting_auto_update: social.webcli().diting_auto_update(),
        platforms,
        checked_at: Utc::now().to_rfc3339(),
    })
}

// 53. check_diting_update
#[tauri::command(rename_all = "snake_case")]
pub async fn check_diting_update(
    req: CheckDitingUpdateRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<DitingUpdateResult, String> {
    let report = state
        .social()
        .check_diting_update(req.apply)
        .await
        .map_err(|e| e.to_string())?;
    Ok(DitingUpdateResult {
        current_version: report.current_version,
        latest_version: report.latest_version,
        update_available: report.update_available,
        applied: report.applied,
        hot_swapped: report.hot_swapped,
        message: report.message,
    })
}

pub(super) fn diting_source_string(source: ideadig_connectors::social::DitingBinarySource) -> String {
    match source {
        ideadig_connectors::social::DitingBinarySource::EnvOverride => "env_override".to_owned(),
        ideadig_connectors::social::DitingBinarySource::AutoUpdated => "auto_updated".to_owned(),
        ideadig_connectors::social::DitingBinarySource::Bundled => "bundled".to_owned(),
        ideadig_connectors::social::DitingBinarySource::Path => "path".to_owned(),
    }
}

// 39. trigger_platform_login
#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_platform_login(
    req: TriggerPlatformLoginRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<TriggerPlatformLoginResult, String> {
    match state.social().auth_login(&req.platform).await {
        Ok(res) => {
            if res.logged_in {
                state.task_coordinator().mark_chrome_bridge_connected();
                state.task_coordinator().set_chrome_unauthenticated_platforms_for_scope(std::slice::from_ref(&req.platform), &[], false);
            }
            Ok(TriggerPlatformLoginResult {
                platform: res.site,
                started: true,
                logged_in: res.logged_in,
                message: if res.logged_in {
                    crate::i18n::tr_args(
                        crate::i18n::active_locale(),
                        "shell.platformLogin.loggedIn",
                        &[("platform", &req.platform), ("identity", &res.identity)],
                    )
                } else {
                    res.status
                },
            })
        }
        Err(err) => Ok(TriggerPlatformLoginResult {
            platform: req.platform,
            started: false,
            logged_in: false,
            message: err.to_string(),
        }),
    }
}

// 40. list_job_runs
#[tauri::command(rename_all = "snake_case")]
pub async fn list_job_runs(
    limit: Option<u32>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<JobRunRecord>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let lim = limit.unwrap_or(20).clamp(1, 200) as usize;
        let rows = state
            .db()
            .list_job_runs(None, lim)
            .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(|r| JobRunRecord {
                id: r.id,
                job_kind: parse_job_kind(&r.job_kind),
                started_at: r.started_at,
                finished_at: r.finished_at,
                status: parse_job_status(&r.status),
                stats_summary: r.stats_json.unwrap_or_default(),
                error_summary: r.error_summary,
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 41. open_external_path
#[tauri::command(rename_all = "snake_case")]
pub async fn open_external_path(
    req: OpenExternalPathRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let target = req.target.trim();
    if target.is_empty() {
        return Err("target path or URL must not be empty".to_owned());
    }
    if target.chars().any(char::is_control) {
        return Err("target must not contain control characters or newlines".to_owned());
    }

    if target.starts_with("http://") || target.starts_with("https://") {
        let parsed = url::Url::parse(target).map_err(|e| format!("invalid URL: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("unsupported URL scheme: {}", parsed.scheme()));
        }
        let safe_url = parsed.as_str();

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .args(["-u", safe_url])
                .spawn()
                .map_err(|e| format!("failed to launch open: {e}"))?;
        }

        #[cfg(target_os = "windows")]
        {
            Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", safe_url])
                .spawn()
                .map_err(|e| format!("failed to open URL: {e}"))?;
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Command::new("xdg-open")
                .arg(safe_url)
                .spawn()
                .map_err(|e| format!("failed to launch xdg-open: {e}"))?;
        }

        return Ok(());
    }

    let canonical = fs::canonicalize(target)
        .map_err(|e| format!("target path does not exist or cannot be canonicalized: {e}"))?;

    let paths = state.paths();
    let mut allowed_roots = Vec::new();
    if let Ok(canon) = fs::canonicalize(&paths.root) {
        allowed_roots.push(canon);
    }
    if let Ok(settings) = load_settings(&paths) {
        for dir in settings.corpus_dirs {
            if let Ok(canon_dir) = fs::canonicalize(&dir) {
                allowed_roots.push(canon_dir);
            }
        }
    }

    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(
            "access denied: target path is outside allowed IdeaDig data or corpus directories"
                .to_owned(),
        );
    }

    let reveal = req.reveal_in_folder.unwrap_or(false);
    let path_str = canonical.to_string_lossy().into_owned();

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if reveal {
            cmd.args(["-R", "--", &path_str]);
        } else {
            cmd.args(["--", &path_str]);
        }
        cmd.spawn()
            .map_err(|e| format!("failed to launch open: {e}"))?;
    }

    #[cfg(target_os = "windows")]
    {
        if reveal {
            Command::new("explorer")
                .arg(format!("/select,{}", canonical.display()))
                .spawn()
                .map_err(|e| format!("failed to launch explorer: {e}"))?;
        } else {
            Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", &path_str])
                .spawn()
                .map_err(|e| format!("failed to open target: {e}"))?;
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target_arg = if reveal {
            canonical
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or(path_str)
        } else {
            path_str
        };
        Command::new("xdg-open")
            .arg(&target_arg)
            .spawn()
            .map_err(|e| format!("failed to launch xdg-open: {e}"))?;
    }

    Ok(())
}

// 42. pick_directory
#[tauri::command(rename_all = "snake_case")]
pub async fn pick_directory(
    req: Option<PickDirectoryRequest>,
    app: AppHandle,
) -> Result<Option<String>, String> {
    let mut builder = app.dialog().file();
    if let Some(title) = req
        .as_ref()
        .and_then(|r| r.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        builder = builder.set_title(title);
    }
    if let Some(default_path) = req
        .as_ref()
        .and_then(|r| r.default_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let candidate = PathBuf::from(default_path);
        if candidate.is_dir() {
            builder = builder.set_directory(candidate);
        }
    }
    if let Some(window) = app.get_webview_window("main") {
        builder = builder.set_parent(&window);
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    builder.pick_folder(move |folder| {
        let selected = folder
            .and_then(|fp| fp.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned());
        let _ = tx.send(selected);
    });

    rx.await
        .map_err(|_| "folder picker dialog closed unexpectedly".to_owned())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sync_social_bookmarks(
    req: Option<SyncBookmarksRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<SyncBookmarksResult, String> {
    let reset_existing = req.is_some_and(|r| r.reset_existing);
    let (_job_id, start_detail) =
        state.task_coordinator().start_bookmark_sync_background(SyncTrigger::Manual, reset_existing)?;
    let total_bookmarks: usize = state
        .db()
        .count_bookmarks_by_platform()
        .map(|m| m.values().sum())
        .unwrap_or(0);
    Ok(SyncBookmarksResult {
        fetched_count: 0,
        total_bookmarks: total_bookmarks as u32,
        bridge_connected: true,
        interest_gen_enqueued: false,
        interest_gen_queued_behind_active: false,
        message: start_detail,
    })
}

// 44. get_storage_directories
#[tauri::command(rename_all = "snake_case")]
pub async fn get_storage_directories(
    state: State<'_, Arc<AppState>>,
) -> Result<StorageDirectoriesStatus, String> {
    let paths = state.paths();
    let bootstrap_dir = AppPaths::default_user_dir();
    Ok(build_storage_directories_status(&paths, &bootstrap_dir))
}

// 45. update_storage_directory
#[tauri::command(rename_all = "snake_case")]
pub async fn update_storage_directory(
    req: UpdateStorageDirectoryRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UpdateStorageDirectoryResult, String> {
    let restart_if_needed = req.restart_if_needed;
    let mut result = apply_storage_directory_update(state.inner(), None, req).await?;
    if result.requires_restart && restart_if_needed {
        result.restarting = true;
        let app_clone = app.clone();
        let state_clone = Arc::clone(state.inner());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(450)).await;
            state_clone.shutdown_background_tasks();
            app_clone.restart();
        });
    }
    Ok(result)
}

// 46. restart_app
#[tauri::command(rename_all = "snake_case")]
pub async fn restart_app(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let app_clone = app.clone();
    let state_clone = Arc::clone(state.inner());
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        state_clone.shutdown_background_tasks();
        app_clone.restart();
    });
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn cancel_collection_task(
    req: CancelCollectionTaskRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<CancelCollectionTaskResult, String> {
    let (cancelled, message) = state.cancel_collection_task(req.task);
    Ok(CancelCollectionTaskResult {
        task: req.task,
        cancelled,
        message,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn clear_generated_profile_and_wiki(
    state: State<'_, Arc<AppState>>,
) -> Result<ClearGeneratedProfileResult, String> {
    let (cleared_watched_docs, preserved_custom_keywords) = state
        .clear_generated_profile_and_wiki()
        .await
        .map_err(|e| e.to_string())?;
    Ok(ClearGeneratedProfileResult {
        cleared_watched_docs: cleared_watched_docs as u32,
        preserved_custom_keywords: preserved_custom_keywords as u32,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn dismiss_chrome_disconnect_dialog(
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state
        .dismiss_chrome_disconnect_dialog()
        .map_err(|e| e.to_string())
}

pub fn build_settings_dto(state: &AppState) -> Result<SettingsConfig, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let db = state.db();
    let settings = load_settings(&paths).map_err(|e| e.to_string())?;
    let prefs = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    let catalog = state.task_coordinator().profile_catalog();

    let rss_sources = db
        .list_sources(Some("rss"))
        .map_err(|e| e.to_string())?;
    let rss_feeds: Vec<RssFeedSource> = rss_sources
        .into_iter()
        .map(|s| {
            let parsed: Value = serde_json::from_str(&s.config_json).unwrap_or(Value::Null);
            let xml_url = parsed
                .get("xml_url")
                .or_else(|| parsed.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = parsed
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| xml_url.clone());
            let category = parsed
                .get("category")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let profile_route = catalog.resolve_route(parsed.get("profile_route"));
            RssFeedSource {
                id: s.id,
                title,
                xml_url,
                category,
                enabled: s.enabled,
                last_sync_at: s.last_sync_at,
                last_error: s.last_error,
                profile_route,
            }
        })
        .collect();

    let all_search = ["twitter", "zhihu", "reddit", "hn", "arxiv", "youtube"];
    let active_search_platforms = all_search
        .iter()
        .map(|p| {
            let norm = normalize_search_platform(p);
            let profile_route = settings
                .search_platform_profiles
                .get(&norm)
                .filter(|id| catalog.get(id).is_some())
                .cloned();
            PlatformToggleConfig {
                platform: (*p).to_owned(),
                enabled: settings.enabled_search_platforms.iter().any(|e| e == p),
                profile_route,
            }
        })
        .collect();

    let all_bm = ["twitter", "zhihu", "weibo", "reddit"];
    let bookmark_platforms = all_bm
        .iter()
        .map(|p| PlatformToggleConfig {
            platform: (*p).to_owned(),
            enabled: settings.enabled_bookmark_platforms.iter().any(|e| e == p),
            profile_route: None,
        })
        .collect();
    let fetched_bm_counts = db.count_bookmarks_by_platform().unwrap_or_default();
    let remote_bm_totals = db.list_bookmark_remote_totals().unwrap_or_default();
    let bookmark_platform_stats = all_bm
        .iter()
        .map(|p| {
            let fetched = fetched_bm_counts.get(*p).copied().unwrap_or(0) as u32;
            let remote_total = remote_bm_totals
                .get(*p)
                .copied()
                .map(|n| (n as u32).max(fetched));
            PlatformBookmarkStat {
                platform: (*p).to_owned(),
                fetched_count: fetched,
                remote_total,
            }
        })
        .collect();

    let llm_api_key_configured = secrets.get_openrouter_token().is_some();
    let asr_api_key_configured = secrets.get_asr_api_key().is_some();
    let local_llm_api_key_configured = secrets.get_local_llm_api_key().is_some();
    let local_asr_api_key_configured = secrets.get_local_asr_api_key().is_some();
    let deeplx_token_configured = secrets.get_deeplx_token().is_some();
    let local_llm_available = state.local_model_health.llm.is_available();
    let local_llm_last_error = state.local_model_health.llm.last_error();
    let local_asr_available = state.local_model_health.asr.is_available();
    let local_asr_last_error = state.local_model_health.asr.last_error();
    let free_service_health = state.cached_free_service_health();

    let skill_dirs = collect_skill_dirs(&paths.skills_dir(), &settings.extra_skill_dirs);

    Ok(SettingsConfig {
        rss_feeds,
        active_search_platforms,
        active_search_max_per_hour: settings.active_search_max_per_hour,
        active_search_interval_mins: settings.active_search_interval_mins,
        bookmark_platforms,
        bookmark_platform_stats,
        max_bookmarks_per_platform: settings.max_bookmarks_per_platform as u32,
        corpus_dirs: settings
            .corpus_dirs
            .iter()
            .map(|p| p.display().to_string())
            .collect(),
        skill_dirs,
        llm_base_url: settings.llm_base_url,
        llm_model: settings.llm_model,
        llm_api_key_configured,
        llm_api_key_input: None,
        asr_base_url: settings.asr_base_url,
        asr_model: settings.asr_model,
        asr_api_key_configured,
        asr_api_key_input: None,
        local_llm_base_url: settings.local_llm_base_url,
        local_llm_model: settings.local_llm_model,
        local_llm_api_key_configured,
        local_llm_api_key_input: None,
        local_llm_available,
        local_llm_last_error,
        local_asr_base_url: settings.local_asr_base_url,
        local_asr_model: settings.local_asr_model,
        local_asr_api_key_configured,
        local_asr_api_key_input: None,
        local_asr_available,
        local_asr_last_error,
        free_llm_fallback_enabled: settings.free_llm_fallback_enabled,
        free_llm_auto_discover: settings.free_llm_auto_discover,
        deeplx_urls: settings.deeplx_urls,
        deeplx_token_configured,
        deeplx_token_input: None,
        free_service_health,
        recommendation: RecommendationConfigDto::from(settings.recommendation),
        schedule_cron: settings.schedule_cron,
        schedule_time_label: prefs.schedule_time_label,
        rss_interval_mins: settings.rss_interval_mins,
        bookmark_interval_mins: settings.bookmark_interval_mins,
        active_search_schedule_mins: settings.active_search_schedule_mins,
        diting_auto_update: settings.diting_auto_update,
        debug_recommendation_log: settings.debug_recommendation_log,
        tray_enabled: prefs.tray_enabled,
        catch_up_on_start: prefs.catch_up_on_start,
        theme: ThemeMode::from_preference(&prefs.theme),
        desktop_widget_enabled: prefs.desktop_widget_enabled,
        ui_font_family: prefs.ui_font_family,
        ui_font_size: prefs.ui_font_size,
        widget_font_family: prefs.widget_font_family,
        widget_font_size: prefs.widget_font_size,
        widget_feed_mode: WidgetFeedMode::from_preference(&prefs.widget_feed_mode),
        widget_page_interval_secs: prefs.widget_page_interval_secs,
    })
}

fn parse_job_kind(raw: &str) -> JobKind {
    match raw {
        "cold_start" => JobKind::ColdStart,
        "active_search" => JobKind::ActiveSearch,
        "bookmark_sync" => JobKind::BookmarkSync,
        "wiki_evolve" => JobKind::WikiEvolve,
        "doc_ingest" => JobKind::DocIngest,
        "profile_reconcile" => JobKind::ProfileReconcile,
        _ => JobKind::DailySync,
    }
}

fn parse_job_status(raw: &str) -> JobStatus {
    match raw {
        "running" => JobStatus::Running,
        "failed" => JobStatus::Failed,
        "cancelled" => JobStatus::Cancelled,
        _ => JobStatus::Succeeded,
    }
}

fn extract_hhmm(label: &str) -> Option<String> {
    for token in label.split_whitespace() {
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() == 2
            && parts[0].len() <= 2
            && parts[1].len() == 2
            && parts[0].parse::<u32>().is_ok_and(|h| h <= 23)
            && parts[1].parse::<u32>().is_ok_and(|m| m <= 59)
        {
            return Some(format!("{:02}:{}", parts[0].parse::<u32>().ok()?, parts[1]));
        }
    }
    None
}

fn same_dir_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

pub(super) fn dedup_dir_paths(raw_dirs: &[String]) -> Vec<PathBuf> {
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

fn normalize_extra_skill_dirs(builtin_skills_dir: &Path, raw_dirs: &[String]) -> Vec<PathBuf> {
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

fn collect_skill_dirs(builtin_skills_dir: &Path, extra_skill_dirs: &[PathBuf]) -> Vec<String> {
    let mut paths = vec![builtin_skills_dir.to_path_buf()];
    for extra in extra_skill_dirs {
        if !paths.iter().any(|existing| same_dir_path(existing, extra)) {
            paths.push(extra.clone());
        }
    }
    paths
        .into_iter()
        .map(|p| p.display().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_dirs_roundtrip_excludes_builtin_and_deduplicates() {
        let builtin = PathBuf::from("/tmp/ideadig-test/skills");
        let custom = PathBuf::from("/tmp/ideadig-test/custom-skills");

        // Polluted extra_skill_dirs with duplicate built-in entries is deduplicated on read.
        let dto_dirs = collect_skill_dirs(
            &builtin,
            &[
                builtin.clone(),
                PathBuf::from("/tmp/ideadig-test/skills/"),
                custom.clone(),
                custom.clone(),
            ],
        );
        assert_eq!(
            dto_dirs,
            vec![
                "/tmp/ideadig-test/skills".to_owned(),
                "/tmp/ideadig-test/custom-skills".to_owned(),
            ]
        );

        // Saving the DTO list back never persists the built-in skills_dir into extra_skill_dirs.
        let saved_extra = normalize_extra_skill_dirs(&builtin, &dto_dirs);
        assert_eq!(saved_extra, vec![custom.clone()]);

        // Repeated save -> read cycles remain idempotent.
        let round2 = collect_skill_dirs(&builtin, &saved_extra);
        assert_eq!(round2, dto_dirs);
        assert_eq!(normalize_extra_skill_dirs(&builtin, &round2), vec![custom]);
    }
}
