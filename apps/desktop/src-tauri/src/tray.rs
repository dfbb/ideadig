//! System tray icon, menu (`打开 IdeaDig` / `立即同步` / `退出`), and hide-to-tray close handler.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogResult};

use ideadig_core::SyncTrigger;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Window, WindowEvent};
use tracing::warn;

use crate::i18n::{SupportedLocale, active_locale, tr};
use crate::state::AppState;

const TRAY_ID: &str = "ideadig-tray";
const MENU_OPEN: &str = "tray_open";
const MENU_SYNC_NOW: &str = "tray_sync_now";
const MENU_QUIT: &str = "tray_quit";

#[cfg(target_os = "macos")]
const TRAY_TEMPLATE_PNG: &[u8] = include_bytes!("../icons/tray-template.png");

/// Builds the localized system tray menu using stable item IDs.
pub fn build_tray_menu(
    app: &AppHandle,
    locale: SupportedLocale,
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let open_item = MenuItemBuilder::with_id(MENU_OPEN, tr(locale, "shell.tray.open")).build(app)?;
    let sync_item =
        MenuItemBuilder::with_id(MENU_SYNC_NOW, tr(locale, "shell.tray.syncNow")).build(app)?;
    let quit_item = MenuItemBuilder::with_id(MENU_QUIT, tr(locale, "shell.tray.quit")).build(app)?;

    MenuBuilder::new(app)
        .item(&open_item)
        .item(&sync_item)
        .separator()
        .item(&quit_item)
        .build()
}

/// Rebuilds and replaces the live tray menu for `locale` when the tray icon is active.
pub fn refresh_tray_menu(app: &AppHandle, locale: SupportedLocale) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    match build_tray_menu(app, locale) {
        Ok(menu) => {
            if let Err(err) = tray.set_menu(Some(menu)) {
                warn!("failed to refresh tray menu: {err}");
            }
        }
        Err(err) => warn!("failed to build refreshed tray menu: {err}"),
    }
}

/// Builds and attaches the IdeaDig system tray icon and menu.
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let menu = build_tray_menu(app, active_locale())?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("IdeaDig")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_OPEN => show_main_window(app),
            MENU_SYNC_NOW => trigger_tray_sync(app),
            MENU_QUIT => app.exit(0),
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
        #[cfg(target_os = "macos")]
        {
            let win_clone = win.clone();
            let _ = app.run_on_main_thread(move || {
                use objc2::{class, msg_send};
                use objc2_app_kit::NSWindow;

                unsafe {
                    let ns_app: *mut objc2::runtime::AnyObject =
                        msg_send![class!(NSApplication), sharedApplication];
                    if !ns_app.is_null() {
                        let _: () = msg_send![ns_app, activateIgnoringOtherApps: true];
                    }
                    if let Ok(ptr) = win_clone.ns_window()
                        && !ptr.is_null()
                    {
                        let ns_win: &NSWindow = &*(ptr.cast::<NSWindow>());
                        ns_win.makeKeyAndOrderFront(None);
                    }
                }
            });
        }
    }
}

#[derive(Default)]
pub struct ExitGuard {
    dirty: AtomicBool,
    confirming: AtomicBool,
}

impl ExitGuard {
    pub fn set_dirty(&self, dirty: bool) {
        self.dirty.store(dirty, Ordering::Relaxed);
    }

    pub fn confirm_if_needed(&self, app: &AppHandle) -> bool {
        if !self.dirty.load(Ordering::Relaxed) {
            return false;
        }
        let Some(window) = app.get_webview_window("main") else {
            return false;
        };
        if !self.confirming.swap(true, Ordering::Relaxed) {
            show_main_window(app);
            let handle = app.clone();
            let locale = active_locale();
            let title = tr(locale, "shell.exitConfirm.title");
            let message = tr(locale, "shell.exitConfirm.message");
            let continue_label = tr(locale, "shell.exitConfirm.continueEditing");
            let discard = tr(locale, "shell.exitConfirm.discardAndQuit");
            let discard_expected = discard.clone();
            app.dialog()
                .message(message)
                .parent(&window)
                .title(title)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    continue_label,
                    discard,
                ))
                .show_with_result(move |answer| {
                    let guard = handle.state::<ExitGuard>();
                    guard.confirming.store(false, Ordering::Relaxed);
                    if matches!(answer, MessageDialogResult::Custom(label) if label == discard_expected) {
                        guard.set_dirty(false);
                        handle.exit(0);
                    }
                });
        }
        true
    }
}

/// Intercepts window close requests to hide to tray when tray mode is enabled,
/// guards the desktop widget from accidental `Cmd+W` closes, and persists widget moves.
pub fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() == crate::widget::WIDGET_WINDOW_LABEL {
        match event {
            WindowEvent::CloseRequested { api, .. } => {
                let widget_enabled = window
                    .app_handle()
                    .try_state::<Arc<AppState>>()
                    .map(|s| {
                        s.ui_prefs
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .desktop_widget_enabled
                    })
                    .unwrap_or(false);
                if widget_enabled {
                    api.prevent_close();
                }
            }
            WindowEvent::Moved(_) => {
                crate::widget::schedule_persist_widget_moved(window);
            }
            _ => {}
        }
        return;
    }

    if window.label() != "main" {
        return;
    }
    match event {
        WindowEvent::CloseRequested { api, .. } => {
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
            } else if window.state::<ExitGuard>().confirm_if_needed(window.app_handle()) {
                api.prevent_close();
            }
        }
        WindowEvent::Destroyed => {
            window.app_handle().exit(0);
        }
        _ => {}
    }
}

fn trigger_tray_sync(app: &AppHandle) {
    let Some(state) = app.try_state::<Arc<AppState>>() else {
        return;
    };
    let state = Arc::clone(state.inner());
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = state.task_coordinator().start_all_collection_tracks_background(SyncTrigger::Manual, false, None) {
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
