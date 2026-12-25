//! Detection and debounced Chrome Web Store opener for the OpenCLI browser extension.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const OPENCLI_EXTENSION_ID: &str = "ildkmabpimmkaediidaifkhjpohdnifk";
pub const OPENCLI_EXTENSION_STORE_URL: &str =
    "https://chromewebstore.google.com/detail/opencli/ildkmabpimmkaediidaifkhjpohdnifk";

const STORE_OPEN_DEBOUNCE: Duration = Duration::from_secs(600);

static LAST_STORE_OPEN: Mutex<Option<Instant>> = Mutex::new(None);

fn chrome_user_data_root() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return dirs::home_dir().map(|h| h.join("Library/Application Support/Google/Chrome"));
    }
    #[cfg(target_os = "linux")]
    {
        return dirs::home_dir().map(|h| h.join(".config/google-chrome"));
    }
    #[cfg(target_os = "windows")]
    {
        return std::env::var_os("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join("Google").join("Chrome").join("User Data"));
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// Checks `<chrome_root>/{Default,Profile *}/Extensions/<OPENCLI_EXTENSION_ID>/<ver>/`.
pub fn is_opencli_extension_installed_in(chrome_root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(chrome_root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str != "Default" && !name_str.starts_with("Profile ") {
            continue;
        }
        let ext_dir = entry.path().join("Extensions").join(OPENCLI_EXTENSION_ID);
        let Ok(versions) = fs::read_dir(&ext_dir) else {
            continue;
        };
        if versions.flatten().any(|v| v.path().is_dir()) {
            return true;
        }
    }
    false
}

pub fn is_opencli_extension_installed() -> bool {
    chrome_user_data_root()
        .as_deref()
        .is_some_and(is_opencli_extension_installed_in)
}

fn try_acquire_debounce_slot(last: &mut Option<Instant>, now: Instant, cooldown: Duration) -> bool {
    if let Some(prev) = *last {
        if now.saturating_duration_since(prev) < cooldown {
            return false;
        }
    }
    *last = Some(now);
    true
}

/// Opens the OpenCLI Chrome Web Store page if `enabled`, the extension is absent from local
/// Chrome profiles, and the 600s debounce window has elapsed.
pub fn maybe_open_extension_store_if_uninstalled(enabled: bool) -> bool {
    if !enabled || is_opencli_extension_installed() {
        return false;
    }
    let allowed = {
        let mut guard = LAST_STORE_OPEN.lock().unwrap();
        try_acquire_debounce_slot(&mut guard, Instant::now(), STORE_OPEN_DEBOUNCE)
    };
    if !allowed {
        return false;
    }
    open_url_in_os_browser(OPENCLI_EXTENSION_STORE_URL)
}

fn open_url_in_os_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.args(["-u", url]);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = url;
        return false;
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_prompt_detects_installed_profile_and_debounces() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!is_opencli_extension_installed_in(tmp.path()));

        let ver_dir = tmp
            .path()
            .join("Default")
            .join("Extensions")
            .join(OPENCLI_EXTENSION_ID)
            .join("1.0.22_0");
        fs::create_dir_all(&ver_dir).unwrap();
        assert!(is_opencli_extension_installed_in(tmp.path()));

        // Profile 2 also detected
        let tmp2 = tempfile::tempdir().unwrap();
        let ver_dir2 = tmp2
            .path()
            .join("Profile 2")
            .join("Extensions")
            .join(OPENCLI_EXTENSION_ID)
            .join("1.1.0_0");
        fs::create_dir_all(&ver_dir2).unwrap();
        assert!(is_opencli_extension_installed_in(tmp2.path()));

        // Disabled -> never triggers
        assert!(!maybe_open_extension_store_if_uninstalled(false));

        // Debounce blocks repeat triggers within 600s
        let mut last = None;
        let t0 = Instant::now();
        assert!(try_acquire_debounce_slot(&mut last, t0, STORE_OPEN_DEBOUNCE));
        assert!(!try_acquire_debounce_slot(
            &mut last,
            t0 + Duration::from_secs(300),
            STORE_OPEN_DEBOUNCE
        ));
        assert!(try_acquire_debounce_slot(
            &mut last,
            t0 + Duration::from_secs(601),
            STORE_OPEN_DEBOUNCE
        ));
    }
}
