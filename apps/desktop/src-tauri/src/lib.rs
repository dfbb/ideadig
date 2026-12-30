//! IdeaDig Tauri v2 desktop application library.

pub mod backend_impl;
pub mod commands;
pub(crate) mod connectivity;
pub mod host_event;
pub mod i18n;
pub mod notify_os;
pub(crate) mod pi_context;
pub(crate) mod profile_suggestion;
pub mod state;
pub(crate) mod storage_migration;
pub mod task_coordinator;
pub mod tray;
pub mod watcher;
pub mod widget;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use ideadig_core::{AppPaths, SecretStore, load_settings};
use tauri::{Emitter, Listener, Manager};
use tracing::warn;

use crate::state::AppState;

/// Decodes percent-encoded UTF-8 URI path segments (e.g. `%20`).
fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Extracts and validates a strict MD5-named media filename (`<32 lowercase hex>.<ext>`)
/// from an `ideadig-media` URI path.
pub fn resolve_media_protocol_filename(raw_uri_path: &str) -> Option<String> {
    let decoded = percent_decode_utf8(raw_uri_path)?;
    let trimmed = decoded.trim_start_matches('/');
    let filename = trimmed.strip_prefix("media/").unwrap_or(trimmed);
    if filename.contains('/') || filename.contains('\\') || filename.contains('\0') {
        return None;
    }
    let (stem, ext) = filename.split_once('.')?;
    if stem.len() != 32
        || !stem
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return None;
    }
    if !matches!(
        ext,
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "svg" | "bmp"
    ) {
        return None;
    }
    Some(filename.to_owned())
}

/// Maps a local media filename's extension to its HTTP `Content-Type`.
pub fn media_content_type(filename: &str) -> &'static str {
    match Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("svg") => "image/svg+xml",
        Some("bmp") => "image/bmp",
        _ => "application/octet-stream",
    }
}

/// Resolves and reads a validated MD5 image strictly inside `media_dir`, rejecting symlinks
/// and any path escaping `media_dir`.
pub fn read_media_protocol_file(
    media_dir: &Path,
    raw_uri_path: &str,
) -> Result<(Vec<u8>, &'static str), u16> {
    let Some(filename) = resolve_media_protocol_filename(raw_uri_path) else {
        return Err(400);
    };
    let file_path = media_dir.join(&filename);
    let meta = fs::symlink_metadata(&file_path).map_err(|_| 404u16)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(403);
    }
    let canon_dir = fs::canonicalize(media_dir).map_err(|_| 404u16)?;
    let canon_file = fs::canonicalize(&file_path).map_err(|_| 404u16)?;
    if !canon_file.starts_with(&canon_dir) {
        return Err(403);
    }
    let bytes = fs::read(&canon_file).map_err(|_| 404u16)?;
    Ok((bytes, media_content_type(&filename)))
}

fn build_media_error_response(status: u16, body: &'static [u8]) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(body.to_vec())
        .expect("valid static media error response")
}

/// Launches the IdeaDig Tauri v2 desktop runtime using pre-initialized `paths`.
///
/// Callers (`main.rs`) must invoke `ideadig_agent::configure_pi_process_env(...)`
/// single-threaded BEFORE calling this function.
pub fn run(paths: AppPaths) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(tracing::Level::INFO)
        .with_target("fsqlite", tracing::Level::WARN)
        .with_target("fsqlite_planner", tracing::Level::WARN)
        .with_target("fsqlite_wal", tracing::Level::WARN);
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .try_init();

    #[cfg(debug_assertions)]
    if let Some(log_path) = ideadig_core::llm_log::current_log_path() {
        tracing::info!(path = %log_path.display(), "debug LLM request log ready");
    }

    let specta_builder = commands::build_specta_builder();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .register_uri_scheme_protocol("ideadig-media", |ctx, request| {
            let Some(state) = ctx.app_handle().try_state::<Arc<AppState>>() else {
                return build_media_error_response(503, b"Application state unavailable");
            };
            let media_dir = state.paths().media_dir();
            match read_media_protocol_file(&media_dir, request.uri().path()) {
                Ok((bytes, content_type)) => tauri::http::Response::builder()
                    .status(200)
                    .header("Content-Type", content_type)
                    .header("Cache-Control", "public, max-age=31536000, immutable")
                    .body(bytes)
                    .expect("valid media response"),
                Err(400) => build_media_error_response(400, b"Invalid media filename"),
                Err(403) => build_media_error_response(403, b"Forbidden"),
                Err(_) => build_media_error_response(404, b"Not Found"),
            }
        })
        .invoke_handler(specta_builder.invoke_handler())
        .on_window_event(tray::handle_window_event)
        .setup(move |app| {
            let tokio_handle = tauri::async_runtime::handle().inner().clone();
            let _enter = tokio_handle.enter();

            let secrets = SecretStore::encrypted_file(paths.secrets_path());
            let resource_dir = app.path().resource_dir().ok();
            let state = Arc::new(
                AppState::bootstrap_with_resources(paths, secrets, tokio_handle.clone(), resource_dir)
                    .map_err(|err| std::io::Error::other(err.to_string()))?,
            );
            state.attach_app_handle(app.handle().clone());

            let watched_dirs = load_settings(&state.paths())
                .map(|s| s.corpus_dirs)
                .unwrap_or_default();
            state.restart_watcher(watched_dirs);
            state.task_coordinator().restart_scheduler();
            let state_tq = Arc::clone(&state);
            tokio::spawn(async move {
                let _ = state_tq.task_coordinator()
                    .submit_translation(crate::task_coordinator::TranslationTrigger::Startup)
                    .await;
            });

            app.manage(state);
            widget::sync_desktop_widget_window(app.handle());
            app.manage(tray::ExitGuard::default());
            let handle = app.handle().clone();
            app.listen("draft-state", move |event| {
                handle.state::<tray::ExitGuard>().set_dirty(event.payload() == "true");
            });
            let handle_show = app.handle().clone();
            app.listen("widget-show-main", move |_| {
                tray::show_main_window(&handle_show);
            });

            #[cfg(target_os = "macos")]
            {
                register_macos_menu_handler(app);
                apply_macos_menu(app.handle(), i18n::active_locale())?;
            }

            if let Err(err) = tray::setup_tray(app.handle()) {
                warn!("system tray initialization skipped: {err}");
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building IdeaDig desktop application")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                if app.state::<tray::ExitGuard>().confirm_if_needed(app) {
                    api.prevent_exit();
                }
            }
            tauri::RunEvent::Exit => app.state::<Arc<AppState>>().shutdown_background_tasks(),
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => {
                let main_visible = app
                    .get_webview_window("main")
                    .and_then(|w| w.is_visible().ok())
                    .unwrap_or(false);
                if !main_visible {
                    tray::show_main_window(app);
                }
            }
            _ => {}
        });
}

#[cfg(target_os = "macos")]
fn register_macos_menu_handler(app: &tauri::App) {
    app.on_menu_event(|app, event| match event.id().as_ref() {
        "open-settings" => {
            tray::show_main_window(app);
            let _ = app.emit("open-settings", ());
        }
        "quit-ideadig" => app.exit(0),
        "nav-feed" => {
            tray::show_main_window(app);
            let _ = app.emit("menu-navigate-view", "feed");
        }
        "nav-wiki" => {
            tray::show_main_window(app);
            let _ = app.emit("menu-navigate-view", "wiki");
        }
        "nav-chat" => {
            tray::show_main_window(app);
            let _ = app.emit("menu-navigate-view", "chat");
        }
        "nav-studio" => {
            tray::show_main_window(app);
            let _ = app.emit("menu-navigate-view", "studio");
        }
        "nav-profile" => {
            tray::show_main_window(app);
            let _ = app.emit("menu-navigate-view", "profile");
        }
        "toggle-sidebar" => {
            tray::show_main_window(app);
            let _ = app.emit("menu-toggle-sidebar", ());
        }
        "open-shortcuts" => {
            tray::show_main_window(app);
            let _ = app.emit("menu-open-shortcuts", ());
        }
        _ => {}
    });
}

#[cfg(target_os = "macos")]
pub fn apply_macos_menu(app: &tauri::AppHandle, locale: i18n::SupportedLocale) -> tauri::Result<()> {
    use tauri::menu::{AboutMetadata, MenuBuilder, SubmenuBuilder};

    let settings =
        tauri::menu::MenuItemBuilder::with_id("open-settings", i18n::tr(locale, "shell.menu.settings"))
            .accelerator("Cmd+,")
            .build(app)?;
    // macOS 预定义 quit 直接调用 terminate:，绕过 Tauri 的 ExitRequested。
    let quit =
        tauri::menu::MenuItemBuilder::with_id("quit-ideadig", i18n::tr(locale, "shell.menu.quit"))
            .accelerator("Cmd+Q")
            .build(app)?;
    let nav_feed =
        tauri::menu::MenuItemBuilder::with_id("nav-feed", i18n::tr(locale, "shell.menu.navFeed"))
            .build(app)?;
    let nav_wiki =
        tauri::menu::MenuItemBuilder::with_id("nav-wiki", i18n::tr(locale, "shell.menu.navWiki"))
            .build(app)?;
    let nav_chat =
        tauri::menu::MenuItemBuilder::with_id("nav-chat", i18n::tr(locale, "shell.menu.navChat"))
            .build(app)?;
    let nav_studio =
        tauri::menu::MenuItemBuilder::with_id("nav-studio", i18n::tr(locale, "shell.menu.navStudio"))
            .build(app)?;
    let nav_profile = tauri::menu::MenuItemBuilder::with_id(
        "nav-profile",
        i18n::tr(locale, "shell.menu.navProfile"),
    )
    .build(app)?;
    let toggle_sidebar = tauri::menu::MenuItemBuilder::with_id(
        "toggle-sidebar",
        i18n::tr(locale, "shell.menu.toggleSidebar"),
    )
    .build(app)?;
    let open_shortcuts = tauri::menu::MenuItemBuilder::with_id(
        "open-shortcuts",
        i18n::tr(locale, "shell.menu.openShortcuts"),
    )
    .build(app)?;

    let app_menu = SubmenuBuilder::new(app, "IdeaDig")
        .about(Some(AboutMetadata::default()))
        .separator()
        .item(&settings)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .item(&quit)
        .build()?;

    let edit_menu = SubmenuBuilder::new(app, i18n::tr(locale, "shell.menu.edit"))
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;

    let view_menu = SubmenuBuilder::new(app, i18n::tr(locale, "shell.menu.view"))
        .item(&nav_feed)
        .item(&nav_wiki)
        .item(&nav_chat)
        .item(&nav_studio)
        .item(&nav_profile)
        .separator()
        .item(&toggle_sidebar)
        .build()?;

    let window_menu = SubmenuBuilder::new(app, i18n::tr(locale, "shell.menu.window"))
        .minimize()
        .maximize()
        .separator()
        .close_window()
        .build()?;

    let help_menu = SubmenuBuilder::new(app, i18n::tr(locale, "shell.menu.help"))
        .item(&open_shortcuts)
        .build()?;

    let menu = MenuBuilder::new(app)
        .items(&[&app_menu, &edit_menu, &view_menu, &window_menu, &help_menu])
        .build()?;
    app.set_menu(menu)?;
    Ok(())
}
