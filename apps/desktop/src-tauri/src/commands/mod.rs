//! Thin Tauri IPC layer organized by domain, re-exporting DTOs and core desktop helpers.

pub mod content_profiles;
pub mod dto;
pub mod feed;
pub mod pi;
pub mod profile;
pub mod settings;
pub mod studio;
pub mod translation;
pub mod wiki;

use std::path::Path;

use specta_typescript::Typescript;
use tauri_specta::{Builder as SpectaBuilder, collect_commands};

pub use content_profiles::content_profiles_state_dto;
pub use dto::*;
pub use feed::{
    apply_add_block_rule, apply_pool_feedback, apply_remove_block_rule, build_app_status,
    clear_active_search_feed, clear_rss_feed, hydrate_feed_item, load_feed_item_detail,
    query_bookmark_tree, query_feed_items, query_rss_directory_tree, resolve_item_filter_log,
};
pub use pi::list_pi_sessions;
pub use profile::dto_to_skeleton_interests;
pub use settings::{
    WidgetOpenItemEvent, apply_rss_source_override, apply_rss_source_route, apply_rss_tag_rule,
    apply_settings, apply_ui_appearance, build_settings_dto, import_opml_from_request,
    load_rss_overview, mark_item_read_quiet, query_rss_sources, read_ui_appearance,
    remove_rss_source, resolve_widget_open_item,
};
pub use studio::list_studio_projects;
pub use translation::{
    run_pause_content_translation, run_trigger_content_translation, translate_feed_item,
};
pub use wiki::{
    apply_wiki_consolidation, ingest_uploaded_personal_doc, list_wiki_pages,
    scan_wiki_consolidation,
};

pub use crate::connectivity::{run_api_connectivity_test, run_free_services_test};
pub use crate::pi_context::{
    PI_CONFIRM_EVOLUTION_TIMEOUT_SECS, build_attached_feed_context,
    build_pi_confirm_evolution_job, confirm_pi_evolution, confirm_pi_evolution_with_timeout,
    derive_pi_session_title, emit_pi_stream_event,
};
pub use crate::profile_suggestion::{
    apply_profile_suggestion_to_config, format_profile_suggestion_display, parse_suggestion_kind,
};
pub use crate::storage_migration::{
    apply_storage_directory_update, build_storage_directories_status,
};

pub(super) fn clamp_u64_to_u32(v: u64) -> u32 {
    v.min(u32::MAX as u64) as u32
}

pub(super) fn clamp_i64_to_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Builds the `tauri-specta` builder with all IdeaDig IPC commands registered.
pub fn build_specta_builder() -> SpectaBuilder<tauri::Wry> {
    SpectaBuilder::<tauri::Wry>::new().commands(collect_commands![
        feed::get_app_status,
        feed::run_cold_start,
        feed::trigger_daily_sync,
        feed::list_feed,
        feed::record_feed_exposure,
        feed::record_widget_click,
        feed::record_reading_progress,
        feed::submit_feedback,
        feed::list_block_rules,
        feed::add_block_rule,
        feed::remove_block_rule,
        feed::hydrate_item,
        feed::load_comments,
        wiki::wiki_list,
        wiki::wiki_read,
        wiki::wiki_search,
        wiki::wiki_graph,
        wiki::wiki_history,
        wiki::corpus_search,
        wiki::upload_personal_doc,
        wiki::wiki_scan_consolidation,
        wiki::wiki_apply_consolidation,
        pi::pi_send_message,
        pi::pi_abort_session,
        pi::pi_list_skills,
        pi::pi_list_sessions,
        pi::pi_confirm_evolution,
        pi::pi_respond_approval,
        studio::studio_list_projects,
        studio::studio_create_doc_blueprint,
        studio::studio_generate_doc_draft,
        studio::studio_export_doc,
        studio::studio_start_pptx,
        profile::get_profile,
        profile::save_profile,
        profile::resolve_profile_suggestion,
        profile::get_interests,
        profile::save_interests,
        profile::accept_interest_candidate,
        profile::list_persona_versions,
        profile::diff_persona_versions,
        profile::rollback_persona_version,
        profile::list_profile_rule_versions,
        profile::diff_profile_rule_versions,
        profile::rollback_profile_rule_version,
        profile::trigger_persona_evolution,
        profile::get_recommender_effectiveness,
        profile::get_methodology,
        profile::save_methodology,
        settings::get_settings,
        settings::theme_preference,
        settings::get_ui_appearance,
        settings::update_ui_appearance,
        settings::resize_desktop_widget,
        settings::move_desktop_widget,
        settings::open_widget_item_in_main,
        settings::mark_feed_item_read_quiet,
        settings::save_settings,
        settings::import_opml,
        settings::get_rss_overview,
        settings::list_rss_sources,
        settings::set_rss_tag_rule,
        settings::set_rss_source_override,
        settings::set_rss_source_route,
        settings::delete_rss_source,
        settings::test_api_connectivity,
        settings::test_free_services,
        settings::discover_free_llm_endpoints,
        settings::reset_free_service_cooldowns,
        settings::check_chrome_bridge,
        settings::check_diting_update,
        settings::trigger_platform_login,
        settings::list_job_runs,
        settings::open_external_path,
        settings::pick_directory,
        settings::sync_social_bookmarks,
        settings::get_storage_directories,
        settings::update_storage_directory,
        settings::restart_app,
        feed::list_bookmark_tree,
        feed::get_feed_item_detail,
        feed::get_item_filter_log,
        feed::clear_fetched_feed,
        feed::clear_fetched_active_search,
        feed::trigger_active_search,
        feed::list_rss_directory_tree,
        translation::translate_item,
        settings::cancel_collection_task,
        settings::clear_generated_profile_and_wiki,
        settings::dismiss_chrome_disconnect_dialog,
        content_profiles::list_content_profiles,
        content_profiles::save_content_profile,
        content_profiles::clone_content_profile,
        content_profiles::delete_content_profile,
        content_profiles::import_content_profile,
        content_profiles::save_content_profiles_config,
        translation::trigger_content_translation,
        translation::pause_content_translation,
    ])
}

/// Exports generated `tauri-specta` TypeScript bindings to `output_path`.
pub fn export_typescript_bindings(output_path: &Path) -> Result<(), String> {
    build_specta_builder()
        .export(Typescript::default(), output_path)
        .map_err(|e| e.to_string())
}
