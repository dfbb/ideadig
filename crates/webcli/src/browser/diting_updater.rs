//! Background GitHub Releases auto-updater and smoke-tester for prebuilt `diting` binaries.

use crate::browser::cookies::{ensure_dir_0700, write_file_atomic_0600};
use crate::error::WebCliError;
use flate2::read::GzDecoder;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tar::Archive;
use tracing::warn;

pub const DEFAULT_RELEASE_API_URL: &str =
    "https://api.github.com/repos/yinnho/diting/releases/latest";
pub const UPDATE_CHECK_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;
const SMOKE_TIMEOUT: Duration = Duration::from_secs(5);

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentPointer {
    pub version: String,
    pub binary_path: PathBuf,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_binary_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_checked_at_ms: u64,
    #[serde(default)]
    pub blacklisted_versions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct UpdateCheckOutcome {
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub staged_binary: Option<(String, PathBuf)>,
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// Manages `<state_dir>/diting/{current.json,update_state.json,versions/}` and GitHub Releases checks.
/// Uses a standard proxy-aware `reqwest::Client` (NEVER `.no_proxy()`).
#[derive(Clone)]
pub struct DitingUpdater {
    diting_dir: PathBuf,
    versions_dir: PathBuf,
    current_path: PathBuf,
    state_path: PathBuf,
    api_url: String,
    fallback_latest_url: Option<String>,
    target_triple: Option<String>,
    http: reqwest::Client,
    loopback_http: reqwest::Client,
    state_lock: std::sync::Arc<std::sync::Mutex<()>>,
}

impl DitingUpdater {
    pub fn new(state_dir: &Path) -> Self {
        Self::with_api_url(state_dir, DEFAULT_RELEASE_API_URL.to_string(), None)
    }

    pub fn with_api_url(state_dir: &Path, api_url: String, target_triple: Option<String>) -> Self {
        let diting_dir = state_dir.join("diting");
        let versions_dir = diting_dir.join("versions");
        let current_path = diting_dir.join("current.json");
        let state_path = diting_dir.join("update_state.json");
        let fallback_latest_url = github_web_latest_url(&api_url);
        // Standard proxy-aware client respecting HTTP_PROXY / HTTPS_PROXY.
        let http = reqwest::Client::builder()
            .user_agent("ideadig-webcli")
            .timeout(Duration::from_secs(60))
            .build()
            .expect("failed to build proxy-aware reqwest client for DitingUpdater");
        let loopback_http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .expect("failed to build loopback reqwest client for diting smoke test");
        Self {
            diting_dir,
            versions_dir,
            current_path,
            state_path,
            api_url,
            fallback_latest_url,
            target_triple,
            http,
            loopback_http,
            state_lock: std::sync::Arc::new(std::sync::Mutex::new(())),
        }
    }

    #[cfg(test)]
    fn with_fallback_latest_url(mut self, url: String) -> Self {
        self.fallback_latest_url = Some(url);
        self
    }

    pub fn versions_dir(&self) -> &Path {
        &self.versions_dir
    }

    pub fn read_current_pointer(&self) -> Option<CurrentPointer> {
        let bytes = fs::read(&self.current_path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn write_current_pointer_atomic(&self, ptr: &CurrentPointer) -> Result<(), WebCliError> {
        let bytes = serde_json::to_vec_pretty(ptr)
            .map_err(|e| WebCliError::Other(format!("serialize current.json failed: {e}")))?;
        write_file_atomic_0600(&self.diting_dir, &self.current_path, &bytes)
    }

    pub fn remove_current_pointer(&self) {
        let _ = fs::remove_file(&self.current_path);
    }

    pub fn read_update_state(&self) -> UpdateState {
        let Ok(bytes) = fs::read(&self.state_path) else {
            return UpdateState::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn write_update_state_atomic(&self, state: &UpdateState) -> Result<(), WebCliError> {
        let bytes = serde_json::to_vec_pretty(state)
            .map_err(|e| WebCliError::Other(format!("serialize update_state.json failed: {e}")))?;
        write_file_atomic_0600(&self.diting_dir, &self.state_path, &bytes)
    }

    pub fn is_due_for_check(&self, now_ms: u64) -> bool {
        let st = self.read_update_state();
        now_ms.saturating_sub(st.last_checked_at_ms) >= UPDATE_CHECK_INTERVAL_MS
    }

    fn commit_check_state(&self, now_ms: u64, etag: Option<&str>) {
        let _guard = self.state_lock.lock().unwrap();
        let mut st = self.read_update_state();
        st.last_checked_at_ms = now_ms;
        if let Some(e) = etag {
            st.etag = Some(e.to_string());
        }
        let _ = self.write_update_state_atomic(&st);
    }

    pub fn blacklist_version(&self, version: &str) {
        let _guard = self.state_lock.lock().unwrap();
        self.blacklist_version_unlocked(version);
    }

    fn blacklist_version_unlocked(&self, version: &str) {
        let mut st = self.read_update_state();
        let clean = version.trim().trim_start_matches('v').to_string();
        if !clean.is_empty() && !st.blacklisted_versions.iter().any(|v| v == &clean) {
            st.blacklisted_versions.push(clean);
            let _ = self.write_update_state_atomic(&st);
        }
    }

    /// Reverts `current.json` to `previous_version` (or removes it to fall back to Bundled)
    /// and blacklists the failed version ONLY if `current.json` still points to `failed_bin`.
    pub fn rollback_failed_binary(&self, failed_bin: &Path) -> bool {
        let _guard = self.state_lock.lock().unwrap();
        let Some(cur) = self.read_current_pointer() else {
            return false;
        };
        let same = match (fs::canonicalize(&cur.binary_path), fs::canonicalize(failed_bin)) {
            (Ok(a), Ok(b)) => a == b,
            _ => cur.binary_path == failed_bin,
        };
        if !same {
            return false;
        }
        self.blacklist_version_unlocked(&cur.version);
        self.revert_pointer_unlocked(cur);
        true
    }

    /// Reverts `current.json` to `previous_version` (or removes it to fall back to Bundled)
    /// and blacklists the failed version.
    pub fn rollback_failed_version(&self, failed_version: &str) {
        let _guard = self.state_lock.lock().unwrap();
        self.blacklist_version_unlocked(failed_version);
        let Some(cur) = self.read_current_pointer() else {
            return;
        };
        let failed_clean = failed_version.trim().trim_start_matches('v');
        if cur.version.trim().trim_start_matches('v') != failed_clean {
            return;
        }
        self.revert_pointer_unlocked(cur);
    }

    fn revert_pointer_unlocked(&self, cur: CurrentPointer) {
        if let (Some(prev_ver), Some(prev_path)) = (cur.previous_version, cur.previous_binary_path) {
            if prev_path.is_file() {
                let reverted = CurrentPointer {
                    version: prev_ver,
                    binary_path: prev_path,
                    sha256: String::new(),
                    previous_version: None,
                    previous_binary_path: None,
                };
                let _ = self.write_current_pointer_atomic(&reverted);
                return;
            }
        }
        self.remove_current_pointer();
    }

    /// Check GitHub Releases (respecting ETag & 24h TTL unless `force == true`).
    /// When `apply == true` and a newer non-blacklisted release exists, downloads, verifies
    /// SHA-256, extracts, smoke-tests, updates `current.json`, and prunes old revisions.
    pub async fn check_for_update(
        &self,
        current_version: Option<&str>,
        apply: bool,
        force: bool,
    ) -> Result<UpdateCheckOutcome, WebCliError> {
        let now_ms = now_epoch_ms();
        let state = self.read_update_state();
        if !force && now_ms.saturating_sub(state.last_checked_at_ms) < UPDATE_CHECK_INTERVAL_MS {
            return Ok(UpdateCheckOutcome {
                current_version: current_version.map(str::to_string),
                latest_version: current_version.map(str::to_string),
                update_available: false,
                staged_binary: None,
                message: "Skipped update check (within 24h cooldown)".to_string(),
            });
        }

        let mut req = self
            .http
            .get(&self.api_url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(ref etag) = state.etag {
            req = req.header("If-None-Match", etag);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| WebCliError::Other(format!("diting release check failed: {e}")))?;

        if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
            self.commit_check_state(now_ms, None);
            return Ok(UpdateCheckOutcome {
                current_version: current_version.map(str::to_string),
                latest_version: current_version.map(str::to_string),
                update_available: false,
                staged_binary: None,
                message: "Already up to date (304 Not Modified)".to_string(),
            });
        }

        let (release, new_etag, fallback_download_base) = if resp.status().is_success() {
            let new_etag = resp
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let release: GitHubRelease = resp
                .json()
                .await
                .map_err(|e| WebCliError::Other(format!("invalid release JSON: {e}")))?;
            (release, new_etag, None)
        } else if matches!(
            resp.status(),
            reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::TOO_MANY_REQUESTS
        ) {
            if let Some(ref web_url) = self.fallback_latest_url {
                warn!(
                    "[diting/updater] GitHub API returned HTTP {}, falling back to web redirect {}",
                    resp.status(),
                    web_url
                );
                let (tag_name, dl_base) = self.fetch_release_via_web_redirect(web_url).await?;
                (
                    GitHubRelease {
                        tag_name,
                        assets: Vec::new(),
                    },
                    None,
                    Some(dl_base),
                )
            } else {
                return Err(WebCliError::Other(format!(
                    "diting release check returned HTTP {}",
                    resp.status()
                )));
            }
        } else {
            return Err(WebCliError::Other(format!(
                "diting release check returned HTTP {}",
                resp.status()
            )));
        };

        let latest_clean = release.tag_name.trim().trim_start_matches('v').to_string();
        let latest_semver = Version::parse(&latest_clean)
            .map_err(|e| WebCliError::Other(format!("invalid release semver '{latest_clean}': {e}")))?;

        if state.blacklisted_versions.iter().any(|v| v == &latest_clean) {
            self.commit_check_state(now_ms, new_etag.as_deref());
            return Ok(UpdateCheckOutcome {
                current_version: current_version.map(str::to_string),
                latest_version: Some(latest_clean.clone()),
                update_available: false,
                staged_binary: None,
                message: format!("Skipped blacklisted version v{latest_clean}"),
            });
        }

        if let Some(cur_raw) = current_version {
            if let Ok(cur_semver) = Version::parse(cur_raw.trim().trim_start_matches('v')) {
                if latest_semver <= cur_semver {
                    self.commit_check_state(now_ms, new_etag.as_deref());
                    return Ok(UpdateCheckOutcome {
                        current_version: Some(cur_semver.to_string()),
                        latest_version: Some(latest_clean),
                        update_available: false,
                        staged_binary: None,
                        message: format!("Diting v{cur_semver} is up to date"),
                    });
                }
            }
        }

        if !apply {
            // Do not persist new_etag on check-only so a subsequent apply:true does not hit 304.
            self.commit_check_state(now_ms, None);
            return Ok(UpdateCheckOutcome {
                current_version: current_version.map(str::to_string),
                latest_version: Some(latest_clean.clone()),
                update_available: true,
                staged_binary: None,
                message: format!("Update available: v{latest_clean}"),
            });
        }

        let triple = self
            .target_triple
            .clone()
            .or_else(host_target_triple)
            .ok_or_else(|| {
                WebCliError::Other("unsupported host platform for diting auto-update".to_string())
            })?;
        let archive_name = format!("diting-{latest_clean}-{triple}.tar.gz");
        let sha_name = format!("{archive_name}.sha256");

        let archive_url = release
            .assets
            .iter()
            .find(|a| a.name == archive_name)
            .map(|a| a.browser_download_url.clone())
            .or_else(|| {
                fallback_download_base
                    .as_ref()
                    .map(|base| format!("{base}/{archive_name}"))
            })
            .ok_or_else(|| {
                WebCliError::Other(format!("release missing asset '{archive_name}'"))
            })?;
        let sha_url = release
            .assets
            .iter()
            .find(|a| a.name == sha_name)
            .map(|a| a.browser_download_url.clone())
            .or_else(|| {
                fallback_download_base
                    .as_ref()
                    .map(|base| format!("{base}/{sha_name}"))
            })
            .ok_or_else(|| WebCliError::Other(format!("release missing asset '{sha_name}'")))?;

        let expected_sha_text = self
            .http
            .get(&sha_url)
            .send()
            .await
            .map_err(|e| WebCliError::Other(format!("failed to download sha256 asset: {e}")))?
            .error_for_status()
            .map_err(|e| WebCliError::Other(format!("sha256 asset HTTP error: {e}")))?
            .text()
            .await
            .map_err(|e| WebCliError::Other(format!("failed to read sha256 asset: {e}")))?;
        let expected_sha = expected_sha_text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if expected_sha.len() != 64 {
            return Err(WebCliError::Other(format!(
                "invalid sha256 checksum text for {archive_name}"
            )));
        }

        let archive_bytes = self
            .http
            .get(&archive_url)
            .send()
            .await
            .map_err(|e| WebCliError::Other(format!("failed to download {archive_name}: {e}")))?
            .error_for_status()
            .map_err(|e| WebCliError::Other(format!("{archive_name} HTTP error: {e}")))?
            .bytes()
            .await
            .map_err(|e| WebCliError::Other(format!("failed to read {archive_name}: {e}")))?;

        let actual_sha = hex::encode(Sha256::digest(&archive_bytes));
        if actual_sha != expected_sha {
            return Err(WebCliError::Other(format!(
                "SHA-256 mismatch for {archive_name}: expected {expected_sha}, got {actual_sha}"
            )));
        }

        ensure_dir_0700(&self.versions_dir)?;
        let staging_dir = self
            .versions_dir
            .join(format!(".staging-{latest_clean}-{}", uuid::Uuid::new_v4().simple()));
        ensure_dir_0700(&staging_dir)?;

        let staged_res = extract_and_smoke(
            self,
            &archive_bytes,
            &staging_dir,
            &latest_clean,
            &actual_sha,
        )
        .await;
        if let Err(err) = staged_res {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err);
        }
        let staged_bin = staged_res.unwrap();

        let final_dir = self.versions_dir.join(&latest_clean);
        let final_bin = final_dir.join("diting");
        let _ = fs::remove_dir_all(&final_dir);
        fs::create_dir_all(&final_dir)?;
        fs::rename(&staged_bin, &final_bin)?;
        let _ = fs::remove_dir_all(&staging_dir);

        let new_ptr = {
            let _guard = self.state_lock.lock().unwrap();
            let prev_ptr = self.read_current_pointer();
            let ptr = CurrentPointer {
                version: latest_clean.clone(),
                binary_path: final_bin.clone(),
                sha256: actual_sha,
                previous_version: prev_ptr.as_ref().map(|p| p.version.clone()),
                previous_binary_path: prev_ptr.as_ref().map(|p| p.binary_path.clone()),
            };
            self.write_current_pointer_atomic(&ptr)?;
            let mut st = self.read_update_state();
            st.last_checked_at_ms = now_ms;
            if let Some(e) = new_etag {
                st.etag = Some(e);
            }
            let _ = self.write_update_state_atomic(&st);
            ptr
        };

        prune_versions_keep_last_two(
            &self.versions_dir,
            Some(&new_ptr.version),
            new_ptr.previous_version.as_deref(),
        );

        Ok(UpdateCheckOutcome {
            current_version: current_version.map(str::to_string),
            latest_version: Some(latest_clean.clone()),
            update_available: true,
            staged_binary: Some((latest_clean.clone(), final_bin)),
            message: format!("Downloaded and verified diting v{latest_clean}"),
        })
    }

    async fn fetch_release_via_web_redirect(
        &self,
        web_latest_url: &str,
    ) -> Result<(String, String), WebCliError> {
        let resp = self
            .http
            .head(web_latest_url)
            .send()
            .await
            .map_err(|e| WebCliError::Other(format!("diting web release check failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(WebCliError::Other(format!(
                "diting web release check returned HTTP {}",
                resp.status()
            )));
        }
        let final_url = resp.url().clone();
        let (repo_prefix, tag) = final_url
            .path()
            .rsplit_once("/releases/tag/")
            .filter(|(_, t)| !t.is_empty() && !t.contains('/'))
            .ok_or_else(|| {
                WebCliError::Other(format!(
                    "diting web release redirect did not resolve to a tag: {final_url}"
                ))
            })?;
        let tag_name = tag.to_string();
        let mut dl_base = final_url.clone();
        dl_base.set_query(None);
        dl_base.set_fragment(None);
        dl_base.set_path(&format!("{repo_prefix}/releases/download/{tag_name}"));
        Ok((tag_name, dl_base.to_string()))
    }

    pub async fn smoke_test_binary(
        &self,
        bin_path: &Path,
        expected_version: &str,
    ) -> Result<(), WebCliError> {
        // 1. --version check (5s timeout)
        let ver_out = tokio::time::timeout(
            SMOKE_TIMEOUT,
            tokio::process::Command::new(bin_path)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| WebCliError::Other("diting --version smoke test timed out".to_string()))?
        .map_err(|e| WebCliError::Other(format!("failed to execute diting --version: {e}")))?;
        if !ver_out.status.success() {
            return Err(WebCliError::Other(format!(
                "diting --version exited with {}",
                ver_out.status
            )));
        }
        let stdout = String::from_utf8_lossy(&ver_out.stdout);
        let stderr = String::from_utf8_lossy(&ver_out.stderr);
        let combined = format!("{stdout}{stderr}");
        if !combined.contains(expected_version.trim().trim_start_matches('v')) {
            return Err(WebCliError::Other(format!(
                "diting --version output '{combined}' did not contain '{expected_version}'"
            )));
        }

        // 2. Spawn loopback sidecar with DITING_STORE=0 and probe /health + /json/version
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            listener.local_addr()?.port()
        };
        let mut child = tokio::process::Command::new(bin_path)
            .env("DITING_BIND", format!("127.0.0.1:{port}"))
            .env("DITING_STORE", "0")
            .env("DITING_NO_PLUGINS", "1")
            .env("DITING_RESTORE_SESSIONS", "0")
            .env_remove("DITING_ALLOW_FILE_ACCESS")
            .env_remove("DITING_ALLOW_ANY_HOST")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| WebCliError::Other(format!("smoke test spawn failed: {e}")))?;

        let health_url = format!("http://127.0.0.1:{port}/health");
        let version_url = format!("http://127.0.0.1:{port}/json/version");
        let deadline = tokio::time::Instant::now() + SMOKE_TIMEOUT;
        let mut ok = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(WebCliError::Other(format!(
                    "smoke test diting exited early with {status}"
                )));
            }
            let health_ok = match self.loopback_http.get(&health_url).send().await {
                Ok(r) if r.status().is_success() => r
                    .json::<serde_json::Value>()
                    .await
                    .ok()
                    .and_then(|v| v.get("status").and_then(|s| s.as_str()).map(|s| s == "ok"))
                    .unwrap_or(false),
                _ => false,
            };
            if health_ok {
                let cdp_ok = match self.loopback_http.get(&version_url).send().await {
                    Ok(r) if r.status().is_success() => r
                        .json::<serde_json::Value>()
                        .await
                        .ok()
                        .and_then(|v| {
                            v.get("webSocketDebuggerUrl")
                                .and_then(|s| s.as_str())
                                .map(|s| !s.is_empty())
                        })
                        .unwrap_or(false),
                    _ => false,
                };
                if cdp_ok {
                    ok = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;

        if !ok {
            return Err(WebCliError::Other(
                "smoke test diting failed /health + /json/version check within 5s".to_string(),
            ));
        }
        Ok(())
    }
}

fn github_web_latest_url(api_url: &str) -> Option<String> {
    let rest = api_url.strip_prefix("https://api.github.com/repos/")?;
    let repo = rest.strip_suffix("/releases/latest")?;
    if repo.split('/').count() == 2 {
        Some(format!("https://github.com/{repo}/releases/latest"))
    } else {
        None
    }
}

async fn extract_and_smoke(
    updater: &DitingUpdater,
    archive_bytes: &[u8],
    staging_dir: &Path,
    expected_version: &str,
    _sha: &str,
) -> Result<PathBuf, WebCliError> {
    let staged_bin = extract_diting_from_tar_gz(archive_bytes, staging_dir)?;
    updater
        .smoke_test_binary(&staged_bin, expected_version)
        .await?;
    Ok(staged_bin)
}

pub fn extract_diting_from_tar_gz(
    archive_bytes: &[u8],
    dest_dir: &Path,
) -> Result<PathBuf, WebCliError> {
    let decoder = GzDecoder::new(archive_bytes);
    let mut archive = Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| WebCliError::Other(format!("failed to read tar.gz entries: {e}")))?;

    for entry_res in entries {
        let mut entry =
            entry_res.map_err(|e| WebCliError::Other(format!("tar entry error: {e}")))?;
        let path = entry
            .path()
            .map_err(|e| WebCliError::Other(format!("tar entry path error: {e}")))?
            .into_owned();
        if path.file_name().and_then(|n| n.to_str()) == Some("diting") && entry.header().entry_type().is_file() {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| WebCliError::Other(format!("failed to extract diting binary: {e}")))?;
            let out_path = dest_dir.join("diting");
            fs::write(&out_path, &buf)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&out_path, fs::Permissions::from_mode(0o755))?;
            }
            return Ok(out_path);
        }
    }

    Err(WebCliError::Other(
        "tar.gz archive did not contain a 'diting' executable".to_string(),
    ))
}

/// Keeps only `current_ver` and `previous_ver` subdirectories under `versions_dir`.
pub fn prune_versions_keep_last_two(
    versions_dir: &Path,
    current_ver: Option<&str>,
    previous_ver: Option<&str>,
) {
    let mut keep: BTreeSet<String> = BTreeSet::new();
    if let Some(c) = current_ver {
        keep.insert(c.to_string());
    }
    if let Some(p) = previous_ver {
        keep.insert(p.to_string());
    }
    let Ok(entries) = fs::read_dir(versions_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".staging-") {
            continue;
        }
        if !keep.contains(&name) {
            if let Err(err) = fs::remove_dir_all(&path) {
                warn!("[diting/updater] failed to prune old version dir {path:?}: {err}");
            }
        }
    }
}

pub fn host_target_triple() -> Option<String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return Some("aarch64-apple-darwin".to_string());
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return Some("x86_64-unknown-linux-gnu".to_string());
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::Router;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::sync::Arc;
    use tokio::net::TcpListener as TokioTcpListener;

    #[test]
    fn updater_prunes_to_last_two_revisions_and_rolls_back_on_readiness_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let updater = DitingUpdater::new(tmp.path());
        let vdir = updater.versions_dir();

        for ver in ["0.18.0", "0.18.1", "0.18.2", "0.18.3"] {
            let d = vdir.join(ver);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("diting"), b"bin").unwrap();
        }
        prune_versions_keep_last_two(vdir, Some("0.18.3"), Some("0.18.2"));
        assert!(vdir.join("0.18.3").is_dir());
        assert!(vdir.join("0.18.2").is_dir());
        assert!(!vdir.join("0.18.1").exists());
        assert!(!vdir.join("0.18.0").exists());

        // Rollback reverts current.json to previous_version and blacklists failed version
        let ptr = CurrentPointer {
            version: "0.18.3".to_string(),
            binary_path: vdir.join("0.18.3/diting"),
            sha256: "abc".to_string(),
            previous_version: Some("0.18.2".to_string()),
            previous_binary_path: Some(vdir.join("0.18.2/diting")),
        };
        updater.write_current_pointer_atomic(&ptr).unwrap();
        updater.rollback_failed_version("0.18.3");

        let reverted = updater.read_current_pointer().unwrap();
        assert_eq!(reverted.version, "0.18.2");
        let st = updater.read_update_state();
        assert!(st.blacklisted_versions.contains(&"0.18.3".to_string()));

        // Rollback with no previous removes current.json (falls back to Bundled)
        updater.rollback_failed_version("0.18.2");
        assert!(updater.read_current_pointer().is_none());
        let st2 = updater.read_update_state();
        assert!(st2.blacklisted_versions.contains(&"0.18.2".to_string()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn updater_smoke_test_and_etag_304() {
        use std::os::unix::fs::PermissionsExt;

        // Build a tiny mock diting shell script packaged in a .tar.gz
        let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "diting 0.19.0"
  exit 0
fi
PORT="${DITING_BIND##*:}"
exec python3 -c "
import http.server, json, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/health':
            b = json.dumps({'status':'ok','version':'0.19.0'}).encode()
        elif self.path == '/json/version':
            b = json.dumps({'webSocketDebuggerUrl':'ws://127.0.0.1:$PORT/devtools/browser/mock'}).encode()
        else:
            self.send_response(404); self.end_headers(); return
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length', str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def log_message(self, *args): pass
http.server.HTTPServer(('127.0.0.1', int('$PORT')), H).serve_forever()
"
"#;

        let mut tar_buf = Vec::new();
        {
            let enc = GzEncoder::new(&mut tar_buf, Compression::default());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_size(script.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "diting-0.19.0/diting", script.as_bytes())
                .unwrap();
            builder.finish().unwrap();
        }
        let good_sha = hex::encode(Sha256::digest(&tar_buf));
        let triple = host_target_triple().unwrap();
        let archive_name = format!("diting-0.19.0-{triple}.tar.gz");
        let sha_name = format!("{archive_name}.sha256");

        #[derive(Clone)]
        struct MockState {
            base: String,
            archive: Arc<Vec<u8>>,
            sha_text: String,
            archive_name: String,
            sha_name: String,
            etag: String,
        }

        let listener = TokioTcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let state = MockState {
            base: base.clone(),
            archive: Arc::new(tar_buf),
            sha_text: format!("{good_sha}  {archive_name}\n"),
            archive_name: archive_name.clone(),
            sha_name: sha_name.clone(),
            etag: "\"v0.19.0-etag\"".to_string(),
        };

        let app = Router::new()
            .route(
                "/latest",
                get(|State(st): State<MockState>, headers: HeaderMap| async move {
                    if let Some(inm) = headers.get("If-None-Match").and_then(|v| v.to_str().ok()) {
                        if inm == st.etag {
                            return StatusCode::NOT_MODIFIED.into_response();
                        }
                    }
                    let body = serde_json::json!({
                        "tag_name": "v0.19.0",
                        "assets": [
                            { "name": st.archive_name, "browser_download_url": format!("{}/dl/archive", st.base) },
                            { "name": st.sha_name, "browser_download_url": format!("{}/dl/sha", st.base) }
                        ]
                    });
                    (
                        StatusCode::OK,
                        [(axum::http::header::ETAG, st.etag.clone())],
                        axum::Json(body),
                    )
                        .into_response()
                }),
            )
            .route(
                "/dl/archive",
                get(|State(st): State<MockState>| async move { (*st.archive).clone() }),
            )
            .route(
                "/dl/sha",
                get(|State(st): State<MockState>| async move { st.sha_text.clone() }),
            )
            .with_state(state.clone());

        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = tempfile::tempdir().unwrap();
        let updater = DitingUpdater::with_api_url(
            tmp.path(),
            format!("{base}/latest"),
            Some(triple.clone()),
        );

        // First apply: downloads, verifies SHA-256, smoke-tests, writes current.json
        let out = updater
            .check_for_update(Some("0.18.2"), true, true)
            .await
            .unwrap();
        assert!(out.update_available);
        let (ver, bin_path) = out.staged_binary.unwrap();
        assert_eq!(ver, "0.19.0");
        assert!(fs::metadata(&bin_path).unwrap().permissions().mode() & 0o111 != 0);
        assert_eq!(updater.read_current_pointer().unwrap().version, "0.19.0");

        // Second check sends If-None-Match and receives 304 Not Modified
        let out2 = updater
            .check_for_update(Some("0.19.0"), true, true)
            .await
            .unwrap();
        assert!(!out2.update_available);
        assert!(out2.message.contains("304"));

        // Tampered SHA-256 is rejected
        let tmp_bad = tempfile::tempdir().unwrap();
        let listener2 = TokioTcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let base2 = format!("http://{addr2}");
        let bad_state = MockState {
            base: base2.clone(),
            sha_text: format!("{}  {archive_name}\n", "0".repeat(64)),
            ..state
        };
        let app2 = Router::new()
            .route(
                "/latest",
                get(|State(st): State<MockState>| async move {
                    axum::Json(serde_json::json!({
                        "tag_name": "v0.19.0",
                        "assets": [
                            { "name": st.archive_name, "browser_download_url": format!("{}/dl/archive", st.base) },
                            { "name": st.sha_name, "browser_download_url": format!("{}/dl/sha", st.base) }
                        ]
                    }))
                }),
            )
            .route(
                "/dl/archive",
                get(|State(st): State<MockState>| async move { (*st.archive).clone() }),
            )
            .route(
                "/dl/sha",
                get(|State(st): State<MockState>| async move { st.sha_text.clone() }),
            )
            .with_state(bad_state);
        let server2 = tokio::spawn(async move { axum::serve(listener2, app2).await.unwrap() });
        let updater_bad = DitingUpdater::with_api_url(
            tmp_bad.path(),
            format!("{base2}/latest"),
            Some(triple),
        );
        let err = updater_bad
            .check_for_update(Some("0.18.2"), true, true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"), "got: {err}");

        server.abort();
        server2.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn updater_falls_back_to_web_redirect_on_403_rate_limit() {
        let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "diting 0.19.0"
  exit 0
fi
PORT="${DITING_BIND##*:}"
exec python3 -c "
import http.server, json
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/health':
            b = json.dumps({'status':'ok','version':'0.19.0'}).encode()
        elif self.path == '/json/version':
            b = json.dumps({'webSocketDebuggerUrl':'ws://127.0.0.1:$PORT/devtools/browser/mock'}).encode()
        else:
            self.send_response(404); self.end_headers(); return
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length', str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def log_message(self, *args): pass
http.server.HTTPServer(('127.0.0.1', int('$PORT')), H).serve_forever()
"
"#;
        let mut tar_buf = Vec::new();
        {
            let enc = GzEncoder::new(&mut tar_buf, Compression::default());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_size(script.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "diting-0.19.0/diting", script.as_bytes())
                .unwrap();
            builder.finish().unwrap();
        }
        let good_sha = hex::encode(Sha256::digest(&tar_buf));
        let triple = host_target_triple().unwrap();
        let archive_name = format!("diting-0.19.0-{triple}.tar.gz");
        let sha_name = format!("{archive_name}.sha256");

        let listener = TokioTcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let archive_arc = Arc::new(tar_buf);
        let sha_text = format!("{good_sha}  {archive_name}\n");

        let app = Router::new()
            .route(
                "/api/latest",
                get(|| async { (StatusCode::FORBIDDEN, "API rate limit exceeded") }),
            )
            .route(
                "/yinnho/diting/releases/latest",
                get(|| async {
                    axum::response::Redirect::temporary("/yinnho/diting/releases/tag/v0.19.0")
                }),
            )
            .route(
                "/yinnho/diting/releases/tag/v0.19.0",
                get(|| async { StatusCode::OK }),
            )
            .route(
                &format!("/yinnho/diting/releases/download/v0.19.0/{archive_name}"),
                get({
                    let a = archive_arc.clone();
                    move || {
                        let a = a.clone();
                        async move { (*a).clone() }
                    }
                }),
            )
            .route(
                &format!("/yinnho/diting/releases/download/v0.19.0/{sha_name}"),
                get(move || {
                    let s = sha_text.clone();
                    async move { s }
                }),
            );

        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        assert_eq!(
            github_web_latest_url(DEFAULT_RELEASE_API_URL).as_deref(),
            Some("https://github.com/yinnho/diting/releases/latest")
        );

        let tmp = tempfile::tempdir().unwrap();
        let updater = DitingUpdater::with_api_url(
            tmp.path(),
            format!("{base}/api/latest"),
            Some(triple),
        )
        .with_fallback_latest_url(format!("{base}/yinnho/diting/releases/latest"));

        let out = updater
            .check_for_update(Some("0.18.2"), true, true)
            .await
            .unwrap();
        assert!(out.update_available);
        assert_eq!(out.latest_version.as_deref(), Some("0.19.0"));
        assert_eq!(updater.read_current_pointer().unwrap().version, "0.19.0");

        server.abort();
    }
}
