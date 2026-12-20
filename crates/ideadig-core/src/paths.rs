//! Local data directory layout for IdeaDig.

use std::fs;
use std::path::PathBuf;

use crate::error::Result;

/// Canonical directory layout rooted at `<data_dir>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub root: PathBuf,
}

impl AppPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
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
        self.root.join("sessions")
    }

    pub fn db_dir(&self) -> PathBuf {
        self.root.join("db")
    }

    pub fn db_path(&self) -> PathBuf {
        self.db_dir().join("ideadig.db")
    }

    pub fn wiki_dir(&self) -> PathBuf {
        self.root.join("wiki")
    }

    pub fn wiki_config_path(&self) -> PathBuf {
        self.cache_dir().join("llm-wiki").join("config.toml")
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.root.join("uploads")
    }

    pub fn exports_dir(&self) -> PathBuf {
        self.root.join("exports")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Creates all required directories under `root`.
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
