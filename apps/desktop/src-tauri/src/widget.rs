//! Desktop wallpaper-layer RSS widget window management and geometry clamping.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window};
use tracing::warn;

use crate::state::{AppState, UiPrefs};

pub const WIDGET_WINDOW_LABEL: &str = "rss-widget";
pub const DEFAULT_WIDGET_WIDTH: f64 = 360.0;
pub const DEFAULT_WIDGET_HEIGHT: f64 = 438.0;
pub const DEFAULT_UI_FONT_SIZE: f64 = 13.0;
pub const DEFAULT_WIDGET_FONT_SIZE: f64 = 14.0;
pub const DEFAULT_WIDGET_PAGE_INTERVAL_SECS: u32 = 8;

const TOP_INSET: f64 = 8.0;
const CARD_BORDER_V: f64 = 2.0;

static MOVE_PERSIST_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_DRAG_ANCHOR: Mutex<Option<(u32, f64, f64)>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalWorkArea {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[inline]
fn footer_h(font_size: f64) -> f64 {
    (2.0 * font_size).round().max(28.0)
}

#[inline]
fn row_slot_h(font_size: f64) -> f64 {
    // 2-line title (2 * 1.35f) + source line (1.2 * 0.425f) + 6px top/bottom padding (12px) + 1px gap + 1px divider
    (3.21 * font_size + 14.0).ceil()
}

/// Computes the minimum logical `(width, height)` for the desktop RSS widget at `font_size`,
/// ensuring at least 20 CJK characters per title line and 2 full rows visible.
pub fn widget_min_size(font_size: f64) -> (f64, f64) {
    let f = if font_size.is_finite() {
        font_size.clamp(11.0, 24.0)
    } else {
        DEFAULT_WIDGET_FONT_SIZE
    };
    let min_w = (20.0 * f + 46.0).ceil();
    let min_h = CARD_BORDER_V + TOP_INSET + 2.0 * row_slot_h(f) + footer_h(f);
    (min_w, min_h)
}

/// Computes baseline 2-line RSS rows per page for logical window `height` and `font_size`.
pub fn widget_items_per_page(height: f64, font_size: f64) -> usize {
    let f = if font_size.is_finite() {
        font_size.clamp(11.0, 24.0)
    } else {
        DEFAULT_WIDGET_FONT_SIZE
    };
    let available = height - CARD_BORDER_V - TOP_INSET - footer_h(f);
    ((available / row_slot_h(f)).floor() as isize).max(2) as usize
}

/// Resolves a visible logical `(x, y)` origin for the widget across potentially mixed-DPI monitors.
/// If the persisted rectangle overlaps no monitor by at least `80x60` logical pixels, it falls back
/// to the primary monitor's top-right corner (`right - width - 24, top + 48`).
pub fn resolve_widget_logical_rect(
    desired_x: Option<f64>,
    desired_y: Option<f64>,
    width: f64,
    height: f64,
    monitors: &[LogicalWorkArea],
    primary: Option<LogicalWorkArea>,
) -> (f64, f64) {
    let fallback = primary
        .or_else(|| monitors.first().copied())
        .map(|area| (area.x + area.width - width - 24.0, area.y + 48.0))
        .unwrap_or((40.0, 48.0));

    let (Some(x), Some(y)) = (desired_x, desired_y) else {
        return fallback;
    };
    if !x.is_finite() || !y.is_finite() {
        return fallback;
    }
    if monitors.is_empty() {
        return (x, y);
    }

    let visible = monitors.iter().any(|m| {
        let ix = (x + width).min(m.x + m.width) - x.max(m.x);
        let iy = (y + height).min(m.y + m.height) - y.max(m.y);
        ix >= 80.0 && iy >= 60.0
    });
    if visible { (x, y) } else { fallback }
}

/// Invalidates any queued `Moved` debounce write and active drag anchor (e.g. before resetting bounds).
pub fn cancel_pending_move_persist() {
    MOVE_PERSIST_SEQ.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut guard) = ACTIVE_DRAG_ANCHOR.lock() {
        *guard = None;
    }
}

fn monitor_to_logical_area(monitor: &tauri::Monitor) -> LogicalWorkArea {
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    let pos = area.position.to_logical::<f64>(scale);
    let size = area.size.to_logical::<f64>(scale);
    LogicalWorkArea {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
    }
}

fn collect_logical_work_areas(app: &AppHandle) -> (Vec<LogicalWorkArea>, Option<LogicalWorkArea>) {
    let monitors = app
        .available_monitors()
        .map(|list| list.iter().map(monitor_to_logical_area).collect())
        .unwrap_or_default();
    let primary = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| monitor_to_logical_area(&m));
    (monitors, primary)
}

#[cfg(target_os = "macos")]
fn configure_macos_widget_window(window: &WebviewWindow) {
    use objc2_app_kit::{NSWindow, NSWindowCollectionBehavior};

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowLevelForKey(key: i32) -> i32;
    }

    const K_CG_DESKTOP_ICON_WINDOW_LEVEL_KEY: i32 = 18;

    let Ok(ptr) = window.ns_window() else {
        return;
    };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let ns_win: &NSWindow = &*(ptr.cast::<NSWindow>());
        let level = CGWindowLevelForKey(K_CG_DESKTOP_ICON_WINDOW_LEVEL_KEY) + 1;
        ns_win.setLevel(level as isize);
        ns_win.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        ns_win.setCanHide(false);
        ns_win.setHidesOnDeactivate(false);
        ns_win.setMovableByWindowBackground(false);
        ns_win.setOpaque(false);
        ns_win.setHasShadow(true);
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_fixed_top_left_resize(window: &WebviewWindow, width: f64, height: f64) {
    use objc2_app_kit::NSWindow;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let Ok(ptr) = window.ns_window() else {
        return;
    };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let ns_win: &NSWindow = &*(ptr.cast::<NSWindow>());
        let old = ns_win.frame();
        let top_y = old.origin.y + old.size.height;
        let next = NSRect::new(
            NSPoint::new(old.origin.x, top_y - height),
            NSSize::new(width, height),
        );
        ns_win.setFrame_display(next, true);
        ns_win.invalidateShadow();
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_delta_move(
    window: &WebviewWindow,
    drag_seq: u32,
    dx: f64,
    dy: f64,
    clear_anchor: bool,
) {
    use objc2_app_kit::NSWindow;
    use objc2_foundation::NSPoint;

    let Ok(ptr) = window.ns_window() else {
        return;
    };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let ns_win: &NSWindow = &*(ptr.cast::<NSWindow>());
        let mut guard = ACTIVE_DRAG_ANCHOR
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (sx, sy) = match *guard {
            Some((seq, sx, sy)) if seq == drag_seq => (sx, sy),
            _ => {
                let origin = ns_win.frame().origin;
                *guard = Some((drag_seq, origin.x, origin.y));
                (origin.x, origin.y)
            }
        };
        if clear_anchor {
            *guard = None;
        }
        drop(guard);
        ns_win.setFrameOrigin(NSPoint::new(sx + dx, sy - dy));
    }
}

/// Synchronizes the `rss-widget` window existence, bounds, minimum size, and desktop-layer
/// attributes with the persisted `UiPrefs` (restoring persisted logical `(x, y)` on existing windows).
pub fn sync_desktop_widget_window(app: &AppHandle) {
    sync_desktop_widget_window_with_opts(app, true);
}

/// Synchronizes the `rss-widget` window; when `restore_position` is `true` (startup, storage switch,
/// or explicit bounds reset), compares against the live window position so reused windows move to
/// the target coordinates. When `false`, preserves in-flight drags unless off-screen clamping applies.
pub fn sync_desktop_widget_window_with_opts(app: &AppHandle, restore_position: bool) {
    let Some(state) = app.try_state::<Arc<AppState>>() else {
        return;
    };
    let prefs = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    if !prefs.desktop_widget_enabled {
        cancel_pending_move_persist();
        if let Some(win) = app.get_webview_window(WIDGET_WINDOW_LABEL) {
            let _ = win.destroy();
        }
        return;
    }

    let (min_w, min_h) = widget_min_size(prefs.widget_font_size);
    let target_w = prefs.widget_width.max(min_w);
    let target_h = prefs.widget_height.max(min_h);
    let (monitors, primary) = collect_logical_work_areas(app);
    let (target_x, target_y) = resolve_widget_logical_rect(
        prefs.widget_x,
        prefs.widget_y,
        target_w,
        target_h,
        &monitors,
        primary,
    );

    if let Some(win) = app.get_webview_window(WIDGET_WINDOW_LABEL) {
        let _ = win.set_min_size(Some(LogicalSize::new(min_w, min_h)));
        let needs_move = if restore_position {
            let current_pos = win
                .outer_position()
                .ok()
                .zip(win.scale_factor().ok())
                .map(|(p, sf)| p.to_logical::<f64>(sf));
            current_pos
                .is_none_or(|p| (p.x - target_x).abs() >= 1.0 || (p.y - target_y).abs() >= 1.0)
        } else {
            match (prefs.widget_x, prefs.widget_y) {
                (Some(px), Some(py)) => {
                    (px - target_x).abs() >= 1.0 || (py - target_y).abs() >= 1.0
                }
                _ => true,
            }
        };
        if needs_move {
            let _ = win.set_position(LogicalPosition::new(target_x, target_y));
        }
        let current_size = win
            .inner_size()
            .ok()
            .zip(win.scale_factor().ok())
            .map(|(s, sf)| s.to_logical::<f64>(sf));
        let needs_resize = current_size
            .map(|s| (s.width - target_w).abs() >= 1.0 || (s.height - target_h).abs() >= 1.0)
            .unwrap_or(false);
        if needs_resize {
            #[cfg(target_os = "macos")]
            {
                let win_clone = win.clone();
                let _ = app.run_on_main_thread(move || {
                    apply_macos_fixed_top_left_resize(&win_clone, target_w, target_h);
                    configure_macos_widget_window(&win_clone);
                });
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = win.set_size(LogicalSize::new(target_w, target_h));
            }
        } else {
            #[cfg(target_os = "macos")]
            {
                let win_clone = win.clone();
                let _ = app.run_on_main_thread(move || configure_macos_widget_window(&win_clone));
            }
        }
        return;
    }

    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut builder = WebviewWindowBuilder::new(
        app,
        WIDGET_WINDOW_LABEL,
        WebviewUrl::App("index.html?window=widget".into()),
    )
    .title("IdeaDig RSS Widget")
    .inner_size(target_w, target_h)
    .position(target_x, target_y)
    .min_inner_size(min_w, min_h)
    .decorations(false)
    .resizable(false)
    .transparent(true)
    .shadow(true)
    .skip_taskbar(true)
    .accept_first_mouse(true)
    .focused(false);

    #[cfg(not(target_os = "macos"))]
    {
        builder = builder.always_on_bottom(true);
    }

    match builder.build() {
        Ok(win) => {
            #[cfg(target_os = "macos")]
            {
                let win_clone = win.clone();
                let _ = app.run_on_main_thread(move || configure_macos_widget_window(&win_clone));
            }
            #[cfg(not(target_os = "macos"))]
            let _ = win;
        }
        Err(err) => {
            warn!("failed to create desktop rss-widget window: {err}");
        }
    }
}

/// Resizes the desktop RSS widget while keeping its top-left corner anchored on macOS.
/// When `persist` is `true`, saves the clamped logical bounds atomically into `ui_prefs.json`.
pub async fn resize_desktop_widget_window(
    app: &AppHandle,
    state: &Arc<AppState>,
    width: f64,
    height: f64,
    persist: bool,
) -> Result<UiPrefs, String> {
    let snapshot = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let (min_w, min_h) = widget_min_size(snapshot.widget_font_size);
    let clamped_w = if width.is_finite() {
        width.max(min_w)
    } else {
        min_w
    };
    let clamped_h = if height.is_finite() {
        height.max(min_h)
    } else {
        min_h
    };

    let mut observed_pos: Option<(f64, f64)> = None;
    if let Some(win) = app.get_webview_window(WIDGET_WINDOW_LABEL) {
        let _ = win.set_min_size(Some(LogicalSize::new(min_w, min_h)));
        #[cfg(target_os = "macos")]
        {
            if persist {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let win_clone = win.clone();
                if app
                    .run_on_main_thread(move || {
                        apply_macos_fixed_top_left_resize(&win_clone, clamped_w, clamped_h);
                        let pos = win_clone
                            .outer_position()
                            .ok()
                            .zip(win_clone.scale_factor().ok())
                            .map(|(p, sf)| {
                                let lp = p.to_logical::<f64>(sf);
                                (lp.x, lp.y)
                            });
                        let _ = tx.send(pos);
                    })
                    .is_ok()
                {
                    observed_pos = rx.await.ok().flatten();
                }
            } else {
                let win_clone = win.clone();
                let _ = app.run_on_main_thread(move || {
                    apply_macos_fixed_top_left_resize(&win_clone, clamped_w, clamped_h);
                });
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = win.set_size(LogicalSize::new(clamped_w, clamped_h));
            if persist {
                observed_pos = win
                    .outer_position()
                    .ok()
                    .zip(win.scale_factor().ok())
                    .map(|(p, sf)| {
                        let lp = p.to_logical::<f64>(sf);
                        (lp.x, lp.y)
                    });
            }
        }
    }

    if persist {
        cancel_pending_move_persist();
        state
            .update_ui_prefs(|prefs| {
                prefs.widget_width = clamped_w;
                prefs.widget_height = clamped_h;
                if let Some((x, y)) = observed_pos {
                    prefs.widget_x = Some(x);
                    prefs.widget_y = Some(y);
                }
            })
            .map_err(|e| e.to_string())
    } else {
        let mut preview = snapshot;
        preview.widget_width = clamped_w;
        preview.widget_height = clamped_h;
        Ok(preview)
    }
}

/// Moves the desktop RSS widget by `(dx, dy)` logical pixels relative to the initial frame origin
/// captured for `drag_seq`. When `persist` is `true`, saves the final logical position atomically.
pub async fn move_desktop_widget_window(
    app: &AppHandle,
    state: &Arc<AppState>,
    drag_seq: u32,
    dx: f64,
    dy: f64,
    persist: bool,
) -> Result<UiPrefs, String> {
    let snapshot = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if drag_seq == 0 || !dx.is_finite() || !dy.is_finite() {
        return Ok(snapshot);
    }

    let mut observed_pos: Option<(f64, f64)> = None;
    if let Some(win) = app.get_webview_window(WIDGET_WINDOW_LABEL) {
        #[cfg(target_os = "macos")]
        {
            if persist {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let win_clone = win.clone();
                if app
                    .run_on_main_thread(move || {
                        apply_macos_delta_move(&win_clone, drag_seq, dx, dy, true);
                        let pos = win_clone
                            .outer_position()
                            .ok()
                            .zip(win_clone.scale_factor().ok())
                            .map(|(p, sf)| {
                                let lp = p.to_logical::<f64>(sf);
                                (lp.x, lp.y)
                            });
                        let _ = tx.send(pos);
                    })
                    .is_ok()
                {
                    observed_pos = rx.await.ok().flatten();
                }
            } else {
                let win_clone = win.clone();
                let _ = app.run_on_main_thread(move || {
                    apply_macos_delta_move(&win_clone, drag_seq, dx, dy, false);
                });
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let anchor = {
                let mut guard = ACTIVE_DRAG_ANCHOR
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let resolved = match *guard {
                    Some((seq, sx, sy)) if seq == drag_seq => Some((sx, sy)),
                    _ => win
                        .outer_position()
                        .ok()
                        .zip(win.scale_factor().ok())
                        .map(|(p, sf)| {
                            let lp = p.to_logical::<f64>(sf);
                            *guard = Some((drag_seq, lp.x, lp.y));
                            (lp.x, lp.y)
                        }),
                };
                if persist {
                    *guard = None;
                }
                resolved
            };
            if let Some((sx, sy)) = anchor {
                let nx = sx + dx;
                let ny = sy + dy;
                let _ = win.set_position(LogicalPosition::new(nx, ny));
                if persist {
                    observed_pos = Some((nx, ny));
                }
            }
        }
    }

    if persist {
        cancel_pending_move_persist();
        state
            .update_ui_prefs(|prefs| {
                if let Some((x, y)) = observed_pos {
                    prefs.widget_x = Some(x);
                    prefs.widget_y = Some(y);
                }
            })
            .map_err(|e| e.to_string())
    } else {
        Ok(snapshot)
    }
}

/// Debounces `WindowEvent::Moved` updates for the desktop widget (`250ms`) into `ui_prefs.json`.
pub fn schedule_persist_widget_moved(window: &Window) {
    if window.label() != WIDGET_WINDOW_LABEL {
        return;
    }
    let Some(state) = window.app_handle().try_state::<Arc<AppState>>() else {
        return;
    };
    let (Ok(pos), Ok(scale)) = (window.outer_position(), window.scale_factor()) else {
        return;
    };
    let logical = pos.to_logical::<f64>(scale);
    if !logical.x.is_finite() || !logical.y.is_finite() {
        return;
    }

    let prefs = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if !prefs.desktop_widget_enabled {
        return;
    }

    // Always advance sequence so dragging away and back to the original coordinates
    // within 250ms cancels the earlier intermediate debounce task.
    let seq = MOVE_PERSIST_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    if let (Some(px), Some(py)) = (prefs.widget_x, prefs.widget_y)
        && (px - logical.x).abs() < 1.0
        && (py - logical.y).abs() < 1.0
    {
        return;
    }

    let state = Arc::clone(state.inner());
    let x = logical.x;
    let y = logical.y;
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if MOVE_PERSIST_SEQ.load(Ordering::Acquire) != seq {
            return;
        }
        let _ = state.update_ui_prefs_if(|p| {
            if MOVE_PERSIST_SEQ.load(Ordering::Acquire) != seq || !p.desktop_widget_enabled {
                return false;
            }
            p.widget_x = Some(x);
            p.widget_y = Some(y);
            true
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_widget_min_size_and_items_per_page() {
        // F = 14.0: min_w = ceil(20*14 + 46) = 326.0;
        // card_border = 2.0; top_inset = 8.0; footer = 28.0;
        // row = ceil(3.21*14 + 14) = 59.0; min_h = 2 + 8 + 2*59 + 28 = 156.0.
        assert_eq!(widget_min_size(14.0), (326.0, 156.0));
        // F = 18.0: min_w = ceil(20*18 + 46) = 406.0;
        // card_border = 2.0; top_inset = 8.0; footer = round(2.0*18) = 36.0;
        // row = ceil(3.21*18 + 14) = 72.0; min_h = 2 + 8 + 2*72 + 36 = 190.0.
        assert_eq!(widget_min_size(18.0), (406.0, 190.0));
        assert_eq!(widget_items_per_page(438.0, 14.0), 6);
        assert_eq!(widget_items_per_page(156.0, 14.0), 2);
    }

    #[test]
    fn test_clamp_widget_rect_to_logical_monitors() {
        let primary = LogicalWorkArea {
            x: 0.0,
            y: 25.0,
            width: 1512.0,
            height: 917.0,
        };
        let secondary = LogicalWorkArea {
            x: -1920.0,
            y: 0.0,
            width: 1920.0,
            height: 1055.0,
        };

        assert_eq!(
            resolve_widget_logical_rect(
                Some(-500.0),
                Some(120.0),
                360.0,
                438.0,
                &[primary, secondary],
                Some(primary),
            ),
            (-500.0, 120.0)
        );

        assert_eq!(
            resolve_widget_logical_rect(
                Some(2800.0),
                Some(100.0),
                360.0,
                438.0,
                &[primary],
                Some(primary),
            ),
            (1128.0, 73.0)
        );
    }
}
