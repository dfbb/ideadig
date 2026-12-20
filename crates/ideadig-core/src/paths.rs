//! Local data directory layout for IdeaDig.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::config::write_file_atomic;
use crate::error::Result;

pub const STORAGE_CONFIG_FILENAME: &str = "storage.json";

/// Optional per-directory overrides persisted at `<bootstrap_dir>/storage.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageDirsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wiki_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploads_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exports_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions_dir: Option<PathBuf>,
}

fn normalize_opt_path(slot: &mut Option<PathBuf>) {
    if let Some(p) = slot.as_ref() {
        let trimmed = p.to_string_lossy().trim().to_owned();
        if trimmed.is_empty() {
            *slot = None;
        } else if trimmed != p.to_string_lossy() {
            *slot = Some(PathBuf::from(trimmed));
        }
    }
}

impl StorageDirsConfig {
    /// Trims whitespace and clears empty override entries.
    pub fn normalize(&mut self) {
        normalize_opt_path(&mut self.data_root);
        normalize_opt_path(&mut self.db_dir);
        normalize_opt_path(&mut self.wiki_dir);
        normalize_opt_path(&mut self.cache_dir);
        normalize_opt_path(&mut self.media_dir);
        normalize_opt_path(&mut self.uploads_dir);
        normalize_opt_path(&mut self.exports_dir);
        normalize_opt_path(&mut self.sessions_dir);
    }
}

/// Canonical directory layout rooted at `<data_dir>` with optional per-directory overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub root: PathBuf,
    pub overrides: StorageDirsConfig,
}

impl AppPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            overrides: StorageDirsConfig::default(),
        }
    }

    pub fn with_overrides(root: impl Into<PathBuf>, mut overrides: StorageDirsConfig) -> Self {
        overrides.normalize();
        Self {
            root: root.into(),
            overrides,
        }
    }

    pub fn storage_config_path_in(bootstrap_dir: &Path) -> PathBuf {
        bootstrap_dir.join(STORAGE_CONFIG_FILENAME)
    }

    pub fn from_storage_config(bootstrap_dir: &Path, mut cfg: StorageDirsConfig) -> Self {
        cfg.normalize();
        let root = cfg
            .data_root
            .clone()
            .unwrap_or_else(|| bootstrap_dir.to_path_buf());
        Self {
            root,
            overrides: cfg,
        }
    }

    /// Loads `<bootstrap_dir>/storage.json`, falling back to empty overrides if absent or invalid.
    pub fn load_storage_config_from(bootstrap_dir: &Path) -> StorageDirsConfig {
        let path = Self::storage_config_path_in(bootstrap_dir);
        match fs::read_to_string(&path) {
            Ok(raw) => {
                if raw.trim().is_empty() {
                    return StorageDirsConfig::default();
                }
                match serde_json::from_str::<StorageDirsConfig>(&raw) {
                    Ok(mut cfg) => {
                        cfg.normalize();
                        cfg
                    }
                    Err(err) => {
                        warn!(
                            path = %path.display(),
                            "failed to parse storage.json: {err}; falling back to defaults"
                        );
                        StorageDirsConfig::default()
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => StorageDirsConfig::default(),
            Err(err) => {
                warn!(
                    path = %path.display(),
                    "failed to read storage.json: {err}; falling back to defaults"
                );
                StorageDirsConfig::default()
            }
        }
    }

    /// Atomically persists `<bootstrap_dir>/storage.json`.
    pub fn save_storage_config_to(bootstrap_dir: &Path, cfg: &StorageDirsConfig) -> Result<()> {
        let mut normalized = cfg.clone();
        normalized.normalize();
        let encoded = serde_json::to_string_pretty(&normalized)?;
        write_file_atomic(&Self::storage_config_path_in(bootstrap_dir), &encoded)
    }

    /// Loads startup paths by reading `<default_user_dir>/storage.json`.
    pub fn load_for_startup() -> Self {
        let bootstrap_dir = Self::default_user_dir();
        let cfg = Self::load_storage_config_from(&bootstrap_dir);
        Self::from_storage_config(&bootstrap_dir, cfg)
    }

    /// Resolves the default user data directory:
    /// - `IDEADIG_DATA_DIR` environment override when non-empty
    /// - macOS: `~/Library/Application Support/IdeaDig`
    /// - Windows: `%APPDATA%\IdeaDig`
    /// - Other Unix: `$XDG_DATA_HOME/ideadig` or `~/.local/share/ideadig`
    pub fn default_user_dir() -> PathBuf {
        if let Ok(override_dir) = std::env::var("IDEADIG_DATA_DIR") {
            let trimmed = override_dir.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }

        #[cfg(target_os = "macos")]
        {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("IdeaDig");
            }
        }

        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                return PathBuf::from(appdata).join("IdeaDig");
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
                let trimmed = xdg.trim();
                if !trimmed.is_empty() {
                    return PathBuf::from(trimmed).join("ideadig");
                }
            }
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("ideadig");
            }
        }

        PathBuf::from(".ideadig")
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.config_dir().join("settings.toml")
    }

    pub fn secrets_path(&self) -> PathBuf {
        self.config_dir().join("secrets.enc")
    }

    pub fn profile_path(&self) -> PathBuf {
        self.config_dir().join("profile.yaml")
    }

    pub fn interests_path(&self) -> PathBuf {
        self.config_dir().join("interests.yaml")
    }

    pub fn methodology_path(&self) -> PathBuf {
        self.config_dir().join("methodology.md")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.root.join("skills")
    }

    pub fn adapters_dir(&self) -> PathBuf {
        self.root.join("adapters")
    }

    pub fn pi_agent_dir(&self) -> PathBuf {
        self.root.join("pi-agent")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.overrides
            .sessions_dir
            .clone()
            .unwrap_or_else(|| self.root.join("sessions"))
    }

    pub fn db_dir(&self) -> PathBuf {
        self.overrides
            .db_dir
            .clone()
            .unwrap_or_else(|| self.root.join("db"))
    }

    pub fn db_path(&self) -> PathBuf {
        self.db_dir().join("ideadig.db")
    }

    pub fn wiki_dir(&self) -> PathBuf {
        self.overrides
            .wiki_dir
            .clone()
            .unwrap_or_else(|| self.root.join("wiki"))
    }

    pub fn wiki_config_path(&self) -> PathBuf {
        self.cache_dir().join("llm-wiki").join("config.toml")
    }

    pub fn media_dir(&self) -> PathBuf {
        self.overrides
            .media_dir
            .clone()
            .unwrap_or_else(|| self.root.join("media"))
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.overrides
            .uploads_dir
            .clone()
            .unwrap_or_else(|| self.root.join("uploads"))
    }

    pub fn exports_dir(&self) -> PathBuf {
        self.overrides
            .exports_dir
            .clone()
            .unwrap_or_else(|| self.root.join("exports"))
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.overrides
            .cache_dir
            .clone()
            .unwrap_or_else(|| self.root.join("cache"))
    }

    /// Creates all required directories (honoring configured overrides).
    pub fn ensure_dirs(&self) -> Result<()> {
        let dirs = [
            self.root.clone(),
            self.config_dir(),
            self.skills_dir(),
            self.adapters_dir(),
            self.pi_agent_dir(),
            self.sessions_dir(),
            self.db_dir(),
            self.wiki_dir(),
            self.media_dir(),
            self.uploads_dir(),
            self.exports_dir(),
            self.cache_dir(),
            self.cache_dir().join("llm-wiki"),
        ];
        for dir in dirs {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}
