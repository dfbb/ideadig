//! Settings, appearance, desktop widget, diagnostics, external paths, job runs, and storage commands.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use ideadig_connectors::parse_opml;
use ideadig_core::{
    ALL_BOOKMARK_PLATFORMS, ALL_SEARCH_PLATFORMS, AppPaths, DEFAULT_LLM_INITIAL_CONCURRENCY,
    ListRssSourcesQuery, LlmConcurrencyLimiter, LocalGpuPriorityLimiter, PlatformToggleDraft,
    PoolFeedbackEvent, RecommendationConfig, RssDeleteOutcome, RssOverrideAction,
    RssSourceFilter, RssSourceReason, RssSourceStatus, RssSourceTarget, RssTagEffect,
    SettingsCommitDraft, SyncTrigger, commit_settings, load_settings, normalize_search_platform,
    reconcile_watched_dirs, same_dir_path,
};
pub(super) use ideadig_core::dedup_dir_paths;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tracing::warn;

use super::dto::{
    ApiConnectivityResult, CancelCollectionTaskRequest, CancelCollectionTaskResult,
    CheckDitingUpdateRequest, ChromeBridgeDiagnostics, ClearGeneratedProfileResult,
    DeleteRssSourceResult, DiscoverFreeLlmResult, DitingUpdateResult, FeedTabFilter,
    FreeServiceHealthSummary, FreeServicesTestResult, ImportOpmlRequest, ImportOpmlResult,
    JobKind, JobRunRecord, JobStatus, ListRssSourcesRequest, MoveDesktopWidgetRequest,
    OpenExternalPathRequest, PickDirectoryRequest, PlatformAuthStatus, PlatformBookmarkStat,
    PlatformToggleConfig, RecommendationConfigDto, ResizeDesktopWidgetRequest,
    RssDeleteOutcomeDto, RssOverrideDto, RssOverviewDto, RssSourceDto, RssSourceFilterDto,
    RssSourcePageDto, RssSourceReasonDto, RssSourceStatusDto, RssSourceTargetDto, RssTagDto,
    RssTagEffectDto, SetRssSourceOverrideRequest, SetRssSourceOverrideResult,
    SetRssTagRuleRequest, SettingsConfig, StorageDirectoriesStatus, SyncBookmarksRequest,
    SyncBookmarksResult, TestApiConnectivityRequest, TestFreeServicesRequest, ThemeMode,
    TriggerPlatformLoginRequest, TriggerPlatformLoginResult, UiAppearanceUpdateRequest,
    UiPrefsDto, UpdateStorageDirectoryRequest, UpdateStorageDirectoryResult, WidgetFeedMode,
};
use crate::connectivity::{run_api_connectivity_test, run_free_services_test};
use crate::host_event::HostEventMessage;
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
        let latest = read_ui_appearance(state.inner());
        state
            .host_event()
            .emit(HostEventMessage::UiPrefsUpdated(latest));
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
        state
            .host_event()
            .emit(HostEventMessage::UiPrefsUpdated(latest.clone()));
        return Ok(latest);
    }
    let dto = ui_prefs_to_dto(&updated);
    state
        .host_event()
        .emit(HostEventMessage::UiPrefsUpdated(dto.clone()));
    Ok(dto)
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
    if changed {
        state
            .host_event()
            .emit(HostEventMessage::WidgetItemRead { item_id });
    }
    Ok(changed)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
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
    let state_for_blocking = Arc::clone(state.inner());
    let ev = tokio::task::spawn_blocking(move || resolve_widget_open_item(&state_for_blocking, item_id))
    .await
    .map_err(|e| e.to_string())??;

    crate::tray::show_main_window(&app);
    state
        .host_event()
        .emit(HostEventMessage::WidgetOpenFeedItem(ev.clone()));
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
    let catalog = state.task_coordinator().profile_catalog();
    let draft = SettingsCommitDraft {
        schedule_cron: settings.schedule_cron.clone(),
        daily_time: extract_hhmm(&settings.schedule_time_label),
        rss_interval_mins: settings.rss_interval_mins,
        bookmark_interval_mins: settings.bookmark_interval_mins,
        active_search_schedule_mins: settings.active_search_schedule_mins,
        diting_auto_update: settings.diting_auto_update,
        debug_recommendation_log: settings.debug_recommendation_log,
        llm_base_url: settings.llm_base_url.clone(),
        llm_model: settings.llm_model.clone(),
        asr_base_url: settings.asr_base_url.clone(),
        asr_model: settings.asr_model.clone(),
        local_llm_base_url: settings.local_llm_base_url.clone(),
        local_llm_model: settings.local_llm_model.clone(),
        local_asr_base_url: settings.local_asr_base_url.clone(),
        local_asr_model: settings.local_asr_model.clone(),
        free_llm_fallback_enabled: settings.free_llm_fallback_enabled,
        free_llm_auto_discover: settings.free_llm_auto_discover,
        deeplx_urls: settings.deeplx_urls.clone(),
        recommendation: RecommendationConfig::from(settings.recommendation.clone()),
        max_bookmarks_per_platform: settings.max_bookmarks_per_platform as usize,
        active_search_max_per_hour: settings.active_search_max_per_hour,
        active_search_interval_mins: settings.active_search_interval_mins,
        active_search_platforms: settings
            .active_search_platforms
            .iter()
            .map(|p| PlatformToggleDraft {
                platform: p.platform.clone(),
                enabled: p.enabled,
                profile_route: p.profile_route.clone(),
            })
            .collect(),
        bookmark_platforms: settings
            .bookmark_platforms
            .iter()
            .map(|p| PlatformToggleDraft {
                platform: p.platform.clone(),
                enabled: p.enabled,
                profile_route: p.profile_route.clone(),
            })
            .collect(),
        corpus_dirs: settings.corpus_dirs.clone(),
        skill_dirs: settings.skill_dirs.clone(),
        llm_api_key_input: settings.llm_api_key_input.clone(),
        deeplx_token_input: settings.deeplx_token_input.clone(),
        asr_api_key_input: settings.asr_api_key_input.clone(),
        local_llm_api_key_input: settings.local_llm_api_key_input.clone(),
        local_asr_api_key_input: settings.local_asr_api_key_input.clone(),
    };

    let outcome = commit_settings(&paths, &secrets, &catalog, draft)
        .map_err(|e| e.to_string())?;
    let changes = outcome.changes;
    state
        .social()
        .set_diting_auto_update(outcome.saved.diting_auto_update);

    if changes.reset_local_llm_health {
        state.local_model_health.llm.mark_available();
    }
    if changes.reset_local_asr_health {
        state.local_model_health.asr.mark_available();
    }
    state
        .update_ui_prefs(|prefs| {
            prefs.catch_up_on_start = settings.catch_up_on_start;
            prefs.schedule_time_label = settings.schedule_time_label.clone();
        })
        .map_err(|e| e.to_string())?;
    if changes.reset_llm_concurrency_limiters {
        LlmConcurrencyLimiter::global().reset(DEFAULT_LLM_INITIAL_CONCURRENCY);
        LocalGpuPriorityLimiter::global().reset(DEFAULT_LLM_INITIAL_CONCURRENCY);
    }
    state.refresh_clients().await.map_err(|e| e.to_string())?;
    state.restart_watcher(outcome.saved.corpus_dirs.clone());
    state.task_coordinator().restart_scheduler();

    if !state.task_coordinator().has_interests_ready() {
        let _ = state.db().set_interest_inputs_dirty(true);
        state
            .task_coordinator()
            .try_trigger_immediate_icebreaker_if_needed("保存设置")
            .await;
    } else if !changes.added_corpus_dirs.is_empty() {
        let st_bg = Arc::clone(state);
        let added_corpus_dirs = changes.added_corpus_dirs;
        tokio::spawn(async move {
            let db = st_bg.db();
            let count = added_corpus_dirs.len();
            let dirs_for_task = added_corpus_dirs.clone();
            let res =
                tokio::task::spawn_blocking(move || reconcile_watched_dirs(&db, &dirs_for_task))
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
    if changes.free_translation_config_changed {
        let state_tq = Arc::clone(state);
        tokio::spawn(async move {
            let _ = state_tq
                .task_coordinator()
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

fn rss_status_to_dto(status: RssSourceStatus) -> RssSourceStatusDto {
    match status {
        RssSourceStatus::Enabled => RssSourceStatusDto::Enabled,
        RssSourceStatus::Blocked => RssSourceStatusDto::Blocked,
        RssSourceStatus::Silent => RssSourceStatusDto::Silent,
    }
}

fn rss_status_from_dto(status: RssSourceStatusDto) -> RssSourceStatus {
    match status {
        RssSourceStatusDto::Enabled => RssSourceStatus::Enabled,
        RssSourceStatusDto::Blocked => RssSourceStatus::Blocked,
        RssSourceStatusDto::Silent => RssSourceStatus::Silent,
    }
}

fn rss_reason_to_dto(reason: RssSourceReason) -> RssSourceReasonDto {
    match reason {
        RssSourceReason::SingleBlock => RssSourceReasonDto::SingleBlock,
        RssSourceReason::SingleAllow => RssSourceReasonDto::SingleAllow,
        RssSourceReason::UploadAllow => RssSourceReasonDto::UploadAllow,
        RssSourceReason::BlockedTag => RssSourceReasonDto::BlockedTag,
        RssSourceReason::EnabledTag => RssSourceReasonDto::EnabledTag,
        RssSourceReason::DefaultSilent => RssSourceReasonDto::DefaultSilent,
    }
}

fn rss_tag_effect_to_dto(effect: RssTagEffect) -> RssTagEffectDto {
    match effect {
        RssTagEffect::Neutral => RssTagEffectDto::Neutral,
        RssTagEffect::Enabled => RssTagEffectDto::Enabled,
        RssTagEffect::Blocked => RssTagEffectDto::Blocked,
    }
}

fn rss_tag_effect_from_dto(effect: RssTagEffectDto) -> RssTagEffect {
    match effect {
        RssTagEffectDto::Neutral => RssTagEffect::Neutral,
        RssTagEffectDto::Enabled => RssTagEffect::Enabled,
        RssTagEffectDto::Blocked => RssTagEffect::Blocked,
    }
}

fn rss_override_from_dto(action: RssOverrideDto) -> RssOverrideAction {
    match action {
        RssOverrideDto::Follow => RssOverrideAction::Follow,
        RssOverrideDto::Allow => RssOverrideAction::Allow,
        RssOverrideDto::Block => RssOverrideAction::Block,
    }
}

fn rss_filter_from_dto(filter: RssSourceFilterDto) -> RssSourceFilter {
    RssSourceFilter {
        query: filter.query,
        tags: filter.tags,
        status: filter.status.map(rss_status_from_dto),
    }
}

pub async fn import_opml_from_request(
    state: &Arc<AppState>,
    req: ImportOpmlRequest,
) -> Result<ImportOpmlResult, String> {
    let db = state.db();
    let summary = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let xml = if let Some(raw) = req.opml_xml.filter(|s| !s.trim().is_empty()) {
            raw
        } else if let Some(path) = req.file_path.filter(|s| !s.trim().is_empty()) {
            fs::read_to_string(path).map_err(|e| e.to_string())?
        } else {
            return Err("Either opml_xml or file_path must be provided".to_owned());
        };
        let feeds = parse_opml(&xml).map_err(|e| e.to_string())?;
        db.import_user_opml(&feeds).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    state.host_event().emit(HostEventMessage::RssSourcesChanged);
    Ok(ImportOpmlResult {
        added: summary.added,
        merged: summary.merged,
        already_uploaded: summary.already_uploaded,
        invalid: summary.invalid,
        auto_allowed: summary.auto_allowed,
        still_blocked: summary.still_blocked,
        silent: summary.silent,
        total_sources: summary.total_sources,
    })
}

// 36. import_opml
#[tauri::command(rename_all = "snake_case")]
pub async fn import_opml(
    req: ImportOpmlRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ImportOpmlResult, String> {
    import_opml_from_request(state.inner(), req).await
}

pub async fn load_rss_overview(state: &Arc<AppState>) -> Result<RssOverviewDto, String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        let ov = db.get_rss_overview().map_err(|e| e.to_string())?;
        Ok(RssOverviewDto {
            total: ov.total,
            enabled: ov.enabled,
            blocked: ov.blocked,
            silent: ov.silent,
            user_uploaded: ov.user_uploaded,
            tags: ov
                .tags
                .into_iter()
                .map(|t| RssTagDto {
                    tag: t.tag,
                    total: t.total,
                    effect: rss_tag_effect_to_dto(t.effect),
                })
                .collect(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_rss_overview(state: State<'_, Arc<AppState>>) -> Result<RssOverviewDto, String> {
    load_rss_overview(state.inner()).await
}

pub async fn query_rss_sources(
    state: &Arc<AppState>,
    req: ListRssSourcesRequest,
) -> Result<RssSourcePageDto, String> {
    let db = state.db();
    let catalog = state.task_coordinator().profile_catalog();
    tokio::task::spawn_blocking(move || {
        let page = db
            .list_rss_sources(&ListRssSourcesQuery {
                filter: rss_filter_from_dto(req.filter),
                offset: req.offset,
                limit: req.limit,
            })
            .map_err(|e| e.to_string())?;
        Ok(RssSourcePageDto {
            total: page.total,
            items: page
                .items
                .into_iter()
                .map(|item| RssSourceDto {
                    id: item.id,
                    title: item.title,
                    xml_url: item.xml_url,
                    tags: item.tags,
                    status: rss_status_to_dto(item.status),
                    reason: rss_reason_to_dto(item.reason),
                    matched_tags: item.matched_tags,
                    is_builtin: item.is_builtin,
                    is_user_uploaded: item.is_user_uploaded,
                    profile_route: item.profile_route.filter(|id| catalog.get(id).is_some()),
                    last_sync_at: item.last_sync_at,
                    last_error: item.last_error,
                })
                .collect(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_rss_sources(
    req: ListRssSourcesRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<RssSourcePageDto, String> {
    query_rss_sources(state.inner(), req).await
}

pub async fn apply_rss_tag_rule(
    state: &Arc<AppState>,
    req: SetRssTagRuleRequest,
) -> Result<(), String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        db.set_rss_tag_rule(&req.tag, rss_tag_effect_from_dto(req.effect))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    state.host_event().emit(HostEventMessage::RssSourcesChanged);
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn set_rss_tag_rule(
    req: SetRssTagRuleRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    apply_rss_tag_rule(state.inner(), req).await
}

pub async fn apply_rss_source_override(
    state: &Arc<AppState>,
    req: SetRssSourceOverrideRequest,
) -> Result<SetRssSourceOverrideResult, String> {
    let db = state.db();
    let target = match req.target {
        RssSourceTargetDto::Ids(ids) => RssSourceTarget::Ids(ids),
        RssSourceTargetDto::Filter {
            filter,
            expected_count,
        } => RssSourceTarget::Filter {
            filter: rss_filter_from_dto(filter),
            expected_count,
        },
    };
    let action = rss_override_from_dto(req.action);
    let affected = tokio::task::spawn_blocking(move || {
        db.set_rss_source_override(&target, action)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    state.host_event().emit(HostEventMessage::RssSourcesChanged);
    Ok(SetRssSourceOverrideResult { affected })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn set_rss_source_override(
    req: SetRssSourceOverrideRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<SetRssSourceOverrideResult, String> {
    apply_rss_source_override(state.inner(), req).await
}

pub async fn apply_rss_source_route(
    state: &Arc<AppState>,
    id: String,
    profile_route: Option<String>,
) -> Result<(), String> {
    let db = state.db();
    let catalog = state.task_coordinator().profile_catalog();
    tokio::task::spawn_blocking(move || {
        db.set_rss_source_route(&id, profile_route.as_deref(), &catalog)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    state.host_event().emit(HostEventMessage::RssSourcesChanged);
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn set_rss_source_route(
    id: String,
    profile_route: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    apply_rss_source_route(state.inner(), id, profile_route).await
}

pub async fn remove_rss_source(
    state: &Arc<AppState>,
    id: String,
) -> Result<DeleteRssSourceResult, String> {
    let db = state.db();
    let outcome = tokio::task::spawn_blocking(move || {
        db.delete_rss_source(&id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    state.host_event().emit(HostEventMessage::RssSourcesChanged);
    let outcome_dto = match outcome {
        RssDeleteOutcome::Deleted => RssDeleteOutcomeDto::Deleted,
        RssDeleteOutcome::Reverted => RssDeleteOutcomeDto::Reverted,
    };
    Ok(DeleteRssSourceResult {
        outcome: outcome_dto,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn delete_rss_source(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<DeleteRssSourceResult, String> {
    remove_rss_source(state.inner(), id).await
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

    let active_search_platforms = ALL_SEARCH_PLATFORMS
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

    let bookmark_platforms = ALL_BOOKMARK_PLATFORMS
        .iter()
        .map(|p| PlatformToggleConfig {
            platform: (*p).to_owned(),
            enabled: settings.enabled_bookmark_platforms.iter().any(|e| e == p),
            profile_route: None,
        })
        .collect();
    let fetched_bm_counts = db.count_bookmarks_by_platform().unwrap_or_default();
    let remote_bm_totals = db.list_bookmark_remote_totals().unwrap_or_default();
    let bookmark_platform_stats = ALL_BOOKMARK_PLATFORMS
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
    use ideadig_core::normalize_extra_skill_dirs;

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
