//! Content Profiles catalog CRUD and routing configuration IPC commands.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use ideadig_core::{
    ContentProfileCatalogConfig, ContentProfileCatalogSnapshot, ContentProfilePolicy,
};
use tauri::State;

use super::dto::{
    ContentProfileDto, ContentProfileRulesDto, ContentProfilesStateDto, SaveContentProfileRequest,
};
use crate::state::AppState;

fn snapshot_to_content_profiles_dto(
    snap: ContentProfileCatalogSnapshot,
) -> ContentProfilesStateDto {
    let mut items: Vec<_> = snap
        .profiles
        .into_iter()
        .map(|loaded| {
            let id = loaded.definition.id.clone();
            let name = loaded.definition.name.clone();
            let display_name = loaded
                .definition
                .display_name_for_locale(crate::i18n::active_locale().as_code());
            let display_names = loaded.definition.display_names.clone();
            let origin_enum = loaded.origin;
            let definition_json = fs::read_to_string(loaded.dir.join("profile.json"))
                .unwrap_or_else(|_| {
                    serde_json::to_string_pretty(&loaded.definition).unwrap_or_default()
                });
            let rules = ContentProfileRulesDto::from(snap.config.policy_for(&id));
            (
                origin_enum,
                id.clone(),
                ContentProfileDto {
                    id,
                    name,
                    display_name,
                    display_names,
                    origin: origin_enum.as_str().to_owned(),
                    definition_json,
                    match_md: loaded.match_md,
                    analysis_md: loaded.analysis_md,
                    enrichment_md: loaded.enrichment_md,
                    rules,
                },
            )
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    ContentProfilesStateDto {
        default_profile: snap.config.default_profile,
        daily_max_items: snap.config.daily_max_items.min(u32::MAX as usize) as u32,
        max_topic_ratio: snap.config.max_topic_ratio,
        profiles: items.into_iter().map(|(_, _, dto)| dto).collect(),
        load_errors: snap
            .load_errors
            .into_iter()
            .map(|(dir, err)| format!("{dir}: {err}"))
            .collect(),
    }
}

/// Thin DTO projection over `ContentProfileCatalog::snapshot`.
pub fn content_profiles_state_dto(state: &AppState) -> ContentProfilesStateDto {
    snapshot_to_content_profiles_dto(state.task_coordinator().profile_catalog().snapshot())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_content_profiles(
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || Ok(content_profiles_state_dto(&state)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn save_content_profile(
    req: SaveContentProfileRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .profile_catalog()
            .save_profile(&req.id, &req.match_md, &req.analysis_md, &req.enrichment_md)
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn clone_content_profile(
    source_id: String,
    new_id: String,
    new_name: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .profile_catalog()
            .clone_profile(&source_id, &new_id, &new_name)
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn delete_content_profile(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .profile_catalog()
            .delete_profile(&id, &state.db())
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn import_content_profile(
    dir: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .profile_catalog()
            .import_profile(Path::new(dir.trim()))
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn save_content_profiles_config(
    state: ContentProfilesStateDto,
    app_state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let app_state = Arc::clone(app_state.inner());
    tokio::task::spawn_blocking(move || {
        let catalog = app_state.task_coordinator().profile_catalog();
        let existing = catalog.config();
        let mut profiles_map = BTreeMap::new();
        for p in state.profiles {
            profiles_map.insert(p.id, ContentProfilePolicy::try_from(p.rules)?);
        }
        let next = ContentProfileCatalogConfig {
            default_profile: state.default_profile,
            daily_max_items: state.daily_max_items as usize,
            max_topic_ratio: state.max_topic_ratio,
            deleted_builtins: existing.deleted_builtins,
            profiles: profiles_map,
        };
        catalog
            .save_config(next)
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
