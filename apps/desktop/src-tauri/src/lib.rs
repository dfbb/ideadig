//! IdeaDig Tauri v2 desktop application library.

pub mod backend_impl;
pub mod commands;
pub mod state;
pub mod tray;
pub mod watcher;

use std::sync::Arc;

use ideadig_core::{AppPaths, SecretStore, load_settings};
use tauri::Manager;
use tracing::warn;

use crate::state::AppState;

/// Launches the IdeaDig Tauri v2 desktop runtime using pre-initialized `paths`.
///
/// Callers (`main.rs`) must invoke `ideadig_agent::configure_pi_process_env(...)`
/// single-threaded BEFORE calling this function.
pub fn run(paths: AppPaths) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .try_init();

    let specta_builder = commands::build_specta_builder();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .invoke_handler(specta_builder.invoke_handler())
        .on_window_event(tray::handle_window_event)
        .setup(move |app| {
            let tokio_handle = tauri::async_runtime::handle().inner().clone();
            let _enter = tokio_handle.enter();

            let state = Arc::new(
                AppState::bootstrap(paths, SecretStore::system(), tokio_handle.clone())
                    .map_err(|err| std::io::Error::other(err.to_string()))?,
            );
            state.attach_app_handle(app.handle().clone());

            let watched_dirs = load_settings(&state.paths)
                .map(|s| s.corpus_dirs)
                .unwrap_or_default();
            state.restart_watcher(watched_dirs);
            state.restart_scheduler();

            app.manage(state);

            #[cfg(target_os = "macos")]
            setup_macos_menu(app)?;

            if let Err(err) = tray::setup_tray(app.handle()) {
                warn!("system tray initialization skipped: {err}");
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running IdeaDig desktop application");
}

#[cfg(target_os = "macos")]
fn setup_macos_menu(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{AboutMetadata, MenuBuilder, SubmenuBuilder};

    let app_menu = SubmenuBuilder::new(app, "IdeaDig")
        .about(Some(AboutMetadata::default()))
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;

    let edit_menu = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;

    let window_menu = SubmenuBuilder::new(app, "Window")
        .minimize()
        .maximize()
        .separator()
        .close_window()
        .build()?;

    let menu = MenuBuilder::new(app)
        .items(&[&app_menu, &edit_menu, &window_menu])
        .build()?;
    app.set_menu(menu)?;
    Ok(())
}
