//! System tray icon, menu (`打开 IdeaDig` / `立即同步` / `退出`), and hide-to-tray close handler.

use std::sync::Arc;

use ideadig_core::SyncTrigger;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Window, WindowEvent};
use tracing::warn;

use crate::state::AppState;

const TRAY_ID: &str = "ideadig-tray";
const MENU_OPEN: &str = "tray_open";
const MENU_SYNC_NOW: &str = "tray_sync_now";
const MENU_QUIT: &str = "tray_quit";

#[cfg(target_os = "macos")]
const TRAY_TEMPLATE_PNG: &[u8] = include_bytes!("../icons/tray-template.png");

/// Builds and attaches the IdeaDig system tray icon and menu.
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open_item = MenuItemBuilder::with_id(MENU_OPEN, "打开 IdeaDig").build(app)?;
    let sync_item = MenuItemBuilder::with_id(MENU_SYNC_NOW, "立即同步").build(app)?;
    let quit_item = MenuItemBuilder::with_id(MENU_QUIT, "退出").build(app)?;

    let menu = MenuBuilder::new(app)
        .item(&open_item)
        .item(&sync_item)
        .separator()
        .item(&quit_item)
        .build()?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("IdeaDig")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_OPEN => show_main_window(app),
            MENU_SYNC_NOW => trigger_tray_sync(app),
            MENU_QUIT => {
                if let Some(state) = app.try_state::<Arc<AppState>>() {
                    state.shutdown_background_tasks();
                }
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    #[cfg(target_os = "macos")]
    {
        if let Ok(icon) = tauri::image::Image::from_bytes(TRAY_TEMPLATE_PNG) {
            builder = builder.icon_templated(icon);
        } else if let Some(icon) = app.default_window_icon().cloned() {
            builder = builder.icon_templated(icon);
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(icon) = app.default_window_icon().cloned() {
            builder = builder.icon(icon);
        }
    }

    let _tray = builder.build(app)?;
    Ok(())
}

/// Shows, unminimizes, and focuses the main IdeaDig window.
pub fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

/// Intercepts window close requests to hide to tray when tray mode is enabled.
pub fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() != "main" {
        return;
    }
    if let WindowEvent::CloseRequested { api, .. } = event {
        let tray_enabled = window
            .app_handle()
            .try_state::<Arc<AppState>>()
            .map(|s| {
                s.ui_prefs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .tray_enabled
            })
            .unwrap_or(true);

        if tray_enabled {
            api.prevent_close();
            let _ = window.hide();
        } else if let Some(state) = window.app_handle().try_state::<Arc<AppState>>() {
            state.shutdown_background_tasks();
        }
    }
}

fn trigger_tray_sync(app: &AppHandle) {
    let Some(state) = app.try_state::<Arc<AppState>>() else {
        return;
    };
    let state = Arc::clone(state.inner());
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = state.run_daily_sync_with_events(SyncTrigger::Manual).await {
            warn!("tray manual sync failed: {err}");
            let _ = app_handle.emit(
                "job_error",
                crate::commands::JobErrorEvent {
                    job_id: format!("tray_{}", uuid::Uuid::new_v4().simple()),
                    job_kind: crate::commands::JobKind::DailySync,
                    message: err,
                    recoverable: true,
                },
            );
        }
    });
}
