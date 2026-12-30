//! Atomic persistence for UI preferences, Pi session records, and Studio PPTX metadata.

use std::collections::HashMap;
use std::fs;

use ideadig_core::{AppPaths, write_file_atomic};
use serde::{Deserialize, Serialize};

use super::{AppState, StateError};

/// Persisted UI preferences stored at `<data_dir>/config/ui_prefs.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default = "default_true")]
    pub tray_enabled: bool,
    #[serde(default = "default_true")]
    pub catch_up_on_start: bool,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_locale_pref")]
    pub locale: String,
    #[serde(default = "default_schedule_label")]
    pub schedule_time_label: String,
    #[serde(default)]
    pub desktop_widget_enabled: bool,
    #[serde(default)]
    pub widget_x: Option<f64>,
    #[serde(default)]
    pub widget_y: Option<f64>,
    #[serde(default = "default_widget_width")]
    pub widget_width: f64,
    #[serde(default = "default_widget_height")]
    pub widget_height: f64,
    #[serde(default)]
    pub ui_font_family: String,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: f64,
    #[serde(default)]
    pub widget_font_family: String,
    #[serde(default = "default_widget_font_size")]
    pub widget_font_size: f64,
    #[serde(default = "default_widget_feed_mode")]
    pub widget_feed_mode: String,
    #[serde(default = "default_widget_page_interval_secs")]
    pub widget_page_interval_secs: u32,
    #[serde(default)]
    pub last_chrome_disconnect_prompt_date: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_theme() -> String {
    "light".to_owned()
}

fn default_locale_pref() -> String {
    "auto".to_owned()
}

fn default_schedule_label() -> String {
    "每日 07:00".to_owned()
}

fn default_widget_width() -> f64 {
    crate::widget::DEFAULT_WIDGET_WIDTH
}

fn default_widget_height() -> f64 {
    crate::widget::DEFAULT_WIDGET_HEIGHT
}

fn default_ui_font_size() -> f64 {
    crate::widget::DEFAULT_UI_FONT_SIZE
}

fn default_widget_font_size() -> f64 {
    crate::widget::DEFAULT_WIDGET_FONT_SIZE
}

fn default_widget_feed_mode() -> String {
    "all".to_owned()
}

fn default_widget_page_interval_secs() -> u32 {
    crate::widget::DEFAULT_WIDGET_PAGE_INTERVAL_SECS
}

impl UiPrefs {
    /// Clamps typography and widget geometry values to valid ranges.
    pub fn normalize(&mut self) {
        self.theme = crate::commands::ThemeMode::from_preference(&self.theme).preference();
        self.locale = crate::i18n::LocaleMode::from_preference(&self.locale).preference();
        self.ui_font_family = self.ui_font_family.trim().to_owned();
        self.widget_font_family = self.widget_font_family.trim().to_owned();
        self.ui_font_size = if self.ui_font_size.is_finite() {
            self.ui_font_size.clamp(11.0, 18.0)
        } else {
            default_ui_font_size()
        };
        self.widget_font_size = if self.widget_font_size.is_finite() {
            self.widget_font_size.clamp(11.0, 24.0)
        } else {
            default_widget_font_size()
        };
        let (min_w, min_h) = crate::widget::widget_min_size(self.widget_font_size);
        self.widget_width = if self.widget_width.is_finite() {
            self.widget_width.max(min_w)
        } else {
            default_widget_width().max(min_w)
        };
        self.widget_height = if self.widget_height.is_finite() {
            self.widget_height.max(min_h)
        } else {
            default_widget_height().max(min_h)
        };
        if self.widget_x.is_some_and(|v| !v.is_finite()) {
            self.widget_x = None;
        }
        if self.widget_y.is_some_and(|v| !v.is_finite()) {
            self.widget_y = None;
        }
        self.widget_feed_mode = if self
            .widget_feed_mode
            .trim()
            .eq_ignore_ascii_case("recommended")
        {
            "recommended".to_owned()
        } else {
            "all".to_owned()
        };
        self.widget_page_interval_secs = self.widget_page_interval_secs.clamp(2, 300);
    }
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            tray_enabled: true,
            catch_up_on_start: true,
            theme: default_theme(),
            locale: default_locale_pref(),
            schedule_time_label: default_schedule_label(),
            desktop_widget_enabled: false,
            widget_x: None,
            widget_y: None,
            widget_width: default_widget_width(),
            widget_height: default_widget_height(),
            ui_font_family: String::new(),
            ui_font_size: default_ui_font_size(),
            widget_font_family: String::new(),
            widget_font_size: default_widget_font_size(),
            widget_feed_mode: default_widget_feed_mode(),
            widget_page_interval_secs: default_widget_page_interval_secs(),
            last_chrome_disconnect_prompt_date: None,
        }
    }
}

/// In-memory & persisted summary of a Pi Agent chat/studio session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PiSessionRecord {
    pub session_id: String,
    pub title: String,
    pub mode: String,
    pub updated_at: String,
    pub message_count: u32,
    pub active_skill: Option<String>,
}

/// Sidecar metadata for Studio PPTX projects stored under `<data_dir>/exports/studio-<id>/meta.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StudioPptxMeta {
    pub pptx_phase: Option<String>,
    pub pptx_outline: Vec<crate::commands::SlideOutlineItemDto>,
    pub pptx_path: Option<String>,
    pub pptx_slide_summaries: Vec<String>,
}


impl AppState {
    /// Atomically mutates, normalizes, and persists `ui_prefs.json` while holding the mutex,
    /// writing to disk only when `f` returns `true`.
    pub fn update_ui_prefs_if(
        &self,
        f: impl FnOnce(&mut UiPrefs) -> bool,
    ) -> Result<Option<UiPrefs>, StateError> {
        let mut guard = self
            .ui_prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        if !f(&mut next) {
            return Ok(None);
        }
        next.normalize();
        let encoded = serde_json::to_string_pretty(&next)?;
        write_file_atomic(&self.paths().config_dir().join("ui_prefs.json"), &encoded)?;
        *guard = next.clone();
        Ok(Some(next))
    }

    /// Atomically mutates, normalizes, and persists `ui_prefs.json` while holding the mutex.
    pub fn update_ui_prefs(
        &self,
        f: impl FnOnce(&mut UiPrefs),
    ) -> Result<UiPrefs, StateError> {
        self.update_ui_prefs_if(|prefs| {
            f(prefs);
            true
        })
        .map(|opt| opt.expect("closure always returns true"))
    }

    pub fn save_ui_prefs(&self, prefs: &UiPrefs) -> Result<(), StateError> {
        let candidate = prefs.clone();
        self.update_ui_prefs(|cur| *cur = candidate).map(|_| ())
    }

    pub fn record_pi_session(&self, rec: PiSessionRecord) {
        let mut guard = self
            .pi_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.insert(rec.session_id.clone(), rec);
        let list: Vec<PiSessionRecord> = guard.values().cloned().collect();
        if let Ok(encoded) = serde_json::to_string_pretty(&list) {
            let _ = write_file_atomic(&self.paths().sessions_dir().join("index.json"), &encoded);
        }
    }

    pub fn save_studio_pptx_meta(&self, project_id: &str, meta: StudioPptxMeta) {
        {
            let mut guard = self
                .studio_pptx_meta
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.insert(project_id.to_owned(), meta.clone());
        }
        let dir = self.paths().exports_dir().join(format!("studio-{project_id}"));
        let _ = fs::create_dir_all(&dir);
        if let Ok(encoded) = serde_json::to_string_pretty(&meta) {
            let _ = write_file_atomic(&dir.join("meta.json"), &encoded);
        }
    }
}

pub(super) fn load_ui_prefs(paths: &AppPaths) -> UiPrefs {
    let path = paths.config_dir().join("ui_prefs.json");
    let mut prefs = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<UiPrefs>(&raw).ok())
        .unwrap_or_default();
    prefs.normalize();
    prefs
}

pub(super) fn load_pi_sessions(paths: &AppPaths) -> HashMap<String, PiSessionRecord> {
    let path = paths.sessions_dir().join("index.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<PiSessionRecord>>(&raw) else {
        return HashMap::new();
    };
    list.into_iter()
        .map(|rec| (rec.session_id.clone(), rec))
        .collect()
}

pub(super) fn load_all_studio_pptx_meta(paths: &AppPaths) -> HashMap<String, StudioPptxMeta> {
    let mut map = HashMap::new();
    let Ok(entries) = fs::read_dir(paths.exports_dir()) else {
        return map;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(project_id) = name_str.strip_prefix("studio-") {
            let meta_path = entry.path().join("meta.json");
            if let Ok(raw) = fs::read_to_string(meta_path)
                && let Ok(meta) = serde_json::from_str::<StudioPptxMeta>(&raw)
            {
                map.insert(project_id.to_owned(), meta);
            }
        }
    }
    map
}
