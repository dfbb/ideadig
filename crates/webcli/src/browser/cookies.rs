//! Dual-channel cookie persistence (`<state_dir>/diting/cookies.json`) and
//! Channel 2 offline Chrome cookie import via short-lived `diting --allow-file-access`.

use crate::catalog::CatalogSnapshot;
use crate::error::{BrowserConnectKind, WebCliError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};

const COOKIE_STORE_VERSION: u32 = 1;
const COOKIE_IMPORT_COOLDOWN: Duration = Duration::from_secs(15 * 60);
const IMPORT_HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const IMPORT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Canonical cookie record persisted under `<state_dir>/diting/cookies.json` (mode `0600`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanonicalCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_only: Option<bool>,
}

impl CanonicalCookie {
    fn key(&self) -> (String, String, String) {
        (
            self.domain.trim().to_ascii_lowercase(),
            self.path.clone(),
            self.name.clone(),
        )
    }

    fn is_valid_for_cdp(&self, now_secs: i64) -> bool {
        if self.name.trim().is_empty() || self.domain.trim().is_empty() {
            return false;
        }
        if let Some(exp) = self.expires {
            if exp <= now_secs {
                return false;
            }
        }
        true
    }

    fn to_cdp_value(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("name".to_string(), Value::String(self.name.clone()));
        obj.insert("value".to_string(), Value::String(self.value.clone()));
        obj.insert("domain".to_string(), Value::String(self.domain.clone()));
        obj.insert(
            "path".to_string(),
            Value::String(if self.path.is_empty() {
                "/".to_string()
            } else {
                self.path.clone()
            }),
        );
        obj.insert("secure".to_string(), Value::Bool(self.secure));
        obj.insert("httpOnly".to_string(), Value::Bool(self.http_only));
        if let Some(ref ss) = self.same_site {
            obj.insert("sameSite".to_string(), Value::String(ss.clone()));
        }
        if let Some(exp) = self.expires {
            obj.insert("expires".to_string(), Value::from(exp));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCookieFile {
    version: u32,
    updated_at_ms: u64,
    cookies: Vec<CanonicalCookie>,
}

/// Manages `<state_dir>/diting/cookies.json` with atomic `0600` writes.
#[derive(Debug, Clone)]
pub struct CookieStore {
    diting_dir: PathBuf,
    path: PathBuf,
    lock: Arc<std::sync::Mutex<()>>,
}

impl CookieStore {
    pub fn new(state_dir: &Path) -> Self {
        let diting_dir = state_dir.join("diting");
        let path = diting_dir.join("cookies.json");
        Self {
            diting_dir,
            path,
            lock: Arc::new(std::sync::Mutex::new(())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn diting_dir(&self) -> &Path {
        &self.diting_dir
    }

    pub fn load(&self) -> Vec<CanonicalCookie> {
        let Ok(bytes) = fs::read(&self.path) else {
            return Vec::new();
        };
        let Ok(parsed) = serde_json::from_slice::<PersistedCookieFile>(&bytes) else {
            return Vec::new();
        };
        let now = now_epoch_secs();
        parsed
            .cookies
            .into_iter()
            .filter(|c| c.is_valid_for_cdp(now))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.load().is_empty()
    }

    pub fn has_cookies_for_domains(&self, domains: &[String]) -> bool {
        if domains.is_empty() {
            return false;
        }
        let targets: Vec<String> = domains
            .iter()
            .map(|d| d.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        if targets.is_empty() {
            return false;
        }
        self.load().into_iter().any(|c| {
            let cd = c.domain.trim().trim_start_matches('.').to_ascii_lowercase();
            targets
                .iter()
                .any(|t| cd == *t || cd.ends_with(&format!(".{t}")) || t.ends_with(&format!(".{cd}")))
        })
    }

    /// Upsert cookies by `(domain.to_ascii_lowercase(), path, name)`, prune expired/invalid
    /// entries, and atomically write `<state_dir>/diting/cookies.json` with Unix mode `0600`.
    pub fn merge_and_save_0600(&self, incoming: &[CanonicalCookie]) -> Result<Vec<CanonicalCookie>, WebCliError> {
        let _guard = self.lock.lock().unwrap();
        let now = now_epoch_secs();
        let mut map: BTreeMap<(String, String, String), CanonicalCookie> = BTreeMap::new();
        for c in self.load() {
            if c.is_valid_for_cdp(now) {
                map.insert(c.key(), c);
            }
        }
        for c in incoming {
            if c.is_valid_for_cdp(now) {
                map.insert(c.key(), c.clone());
            }
        }
        let merged: Vec<CanonicalCookie> = map.into_values().collect();
        let file_data = PersistedCookieFile {
            version: COOKIE_STORE_VERSION,
            updated_at_ms: now_epoch_ms(),
            cookies: merged.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&file_data)
            .map_err(|e| WebCliError::Other(format!("failed to serialize cookies.json: {e}")))?;
        write_file_atomic_0600(&self.diting_dir, &self.path, &bytes)?;
        Ok(merged)
    }

    pub fn to_cdp_values(cookies: &[CanonicalCookie]) -> Vec<Value> {
        let now = now_epoch_secs();
        cookies
            .iter()
            .filter(|c| c.is_valid_for_cdp(now))
            .map(CanonicalCookie::to_cdp_value)
            .collect()
    }

    /// Normalize cookies returned by the L2 Chrome Extension (`cookies` command).
    /// Maps Chrome `sameSite`:
    /// - `"no_restriction"` / `"none"` -> `Some("None")`
    /// - `"lax"` -> `Some("Lax")`
    /// - `"strict"` -> `Some("Strict")`
    /// - `"unspecified"` / empty -> `None` (omitted so `diting`'s `Storage.setCookies` accepts the batch)
    pub fn from_extension_cookies(raw: &Value) -> Vec<CanonicalCookie> {
        let items = if let Some(arr) = raw.as_array() {
            arr.as_slice()
        } else if let Some(arr) = raw.get("cookies").and_then(Value::as_array) {
            arr.as_slice()
        } else {
            return Vec::new();
        };

        let now = now_epoch_secs();
        let mut out = Vec::new();
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let domain = obj
                .get("domain")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() || domain.is_empty() {
                continue;
            }
            let value = obj
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let path = obj
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
                .unwrap_or("/")
                .to_string();
            let secure = obj.get("secure").and_then(Value::as_bool).unwrap_or(false);
            let http_only = obj.get("httpOnly").and_then(Value::as_bool).unwrap_or(false);
            let host_only = obj.get("hostOnly").and_then(Value::as_bool);

            let same_site = obj
                .get("sameSite")
                .and_then(Value::as_str)
                .and_then(normalize_chrome_same_site);

            let expires_raw = obj
                .get("expirationDate")
                .or_else(|| obj.get("expires"))
                .and_then(Value::as_f64);
            let expires = match expires_raw {
                Some(f) if f.is_finite() && f > 0.0 => {
                    let secs = f.floor() as i64;
                    if secs <= now {
                        continue;
                    }
                    Some(secs)
                }
                _ => None,
            };

            out.push(CanonicalCookie {
                name,
                value,
                domain,
                path,
                secure,
                http_only,
                same_site,
                expires,
                host_only,
            });
        }
        out
    }

    /// Parse RFC 6265 `Set-Cookie` lines returned by `diting`'s `GET /session/:id/cookies`.
    pub fn from_set_cookie_lines(lines: &[String]) -> Vec<CanonicalCookie> {
        let now = now_epoch_secs();
        let mut out = Vec::new();
        for line in lines {
            if let Some(cookie) = parse_set_cookie_line(line, now) {
                out.push(cookie);
            }
        }
        out
    }
}

fn normalize_chrome_same_site(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "no_restriction" | "none" => Some("None".to_string()),
        "lax" => Some("Lax".to_string()),
        "strict" => Some("Strict".to_string()),
        _ => None,
    }
}

fn parse_set_cookie_line(line: &str, now_secs: i64) -> Option<CanonicalCookie> {
    let mut parts = line.split(';');
    let name_val = parts.next()?.trim();
    let (raw_name, raw_val) = name_val.split_once('=')?;
    let name = raw_name.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let value = raw_val.trim().to_string();

    let mut domain: Option<String> = None;
    let mut path = "/".to_string();
    let mut secure = false;
    let mut http_only = false;
    let mut same_site: Option<String> = None;
    let mut max_age: Option<i64> = None;
    let mut expires: Option<i64> = None;

    for attr in parts {
        let trimmed = attr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "domain" => {
                    if !val.is_empty() {
                        domain = Some(val.to_string());
                    }
                }
                "path" => {
                    if !val.is_empty() {
                        path = val.to_string();
                    }
                }
                "samesite" => {
                    same_site = normalize_chrome_same_site(val);
                }
                "max-age" => {
                    if let Ok(secs) = val.parse::<i64>() {
                        max_age = Some(secs);
                    }
                }
                "expires" => {
                    expires = parse_http_date_epoch_secs(val);
                }
                _ => {}
            }
        } else {
            match trimmed.to_ascii_lowercase().as_str() {
                "secure" => secure = true,
                "httponly" => http_only = true,
                _ => {}
            }
        }
    }

    let final_expires = if let Some(ma) = max_age {
        if ma <= 0 {
            return None;
        }
        Some(now_secs.saturating_add(ma))
    } else if let Some(exp) = expires {
        if exp <= now_secs {
            return None;
        }
        Some(exp)
    } else {
        None
    };

    // RFC 6265 §5.2.3: an explicit Domain attribute always matches subdomains.
    let (domain_str, host_only) = match domain {
        Some(d) => {
            let clean = d.trim().trim_start_matches('.');
            if clean.is_empty() {
                (String::new(), Some(true))
            } else {
                (format!(".{clean}"), Some(false))
            }
        }
        None => (String::new(), Some(true)),
    };

    Some(CanonicalCookie {
        name,
        value,
        domain: domain_str,
        path,
        secure,
        http_only,
        same_site,
        expires: final_expires,
        host_only,
    })
}

/// Minimal RFC 7231 / IMF-fixdate / RFC 850 HTTP-date parser returning Unix epoch seconds.
fn parse_http_date_epoch_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    // Strip optional weekday prefix ("Wed, 21 Oct 2015 07:28:00 GMT")
    let body = s.split_once(',').map(|(_, rest)| rest.trim()).unwrap_or(s);
    let tokens: Vec<&str> = body
        .split(|c: char| c.is_ascii_whitespace() || c == '-')
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() < 4 {
        return None;
    }
    let day: i64 = tokens[0].parse().ok()?;
    let month: i64 = match tokens[1].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let mut year: i64 = tokens[2].parse().ok()?;
    if year < 100 {
        year += if year >= 70 { 1900 } else { 2000 };
    }
    let time_parts: Vec<&str> = tokens[3].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour: i64 = time_parts[0].parse().ok()?;
    let min: i64 = time_parts[1].parse().ok()?;
    let sec: i64 = time_parts[2].parse().ok()?;
    if !(1..=31).contains(&day) || !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec) {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Howard Hinnant's civil-from-days inverse (days since 1970-01-01).
fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub(crate) fn ensure_dir_0700(dir: &Path) -> Result<(), WebCliError> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub(crate) fn write_file_atomic_0600(
    dir: &Path,
    dest: &Path,
    bytes: &[u8],
) -> Result<(), WebCliError> {
    ensure_dir_0700(dir)?;
    let tmp = dir.join(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
    {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&tmp, bytes)?;
        }
    }
    if let Err(err) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dest, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Derive explicit, non-wildcard target domains for a site from `CatalogSnapshot`.
pub fn domains_for_site(snapshot: &CatalogSnapshot, site: &str) -> Vec<String> {
    let lower = site.trim().to_ascii_lowercase();
    let mut set: BTreeSet<String> = BTreeSet::new();

    match lower.as_str() {
        "twitter" | "x" => {
            set.insert("x.com".to_string());
            set.insert("twitter.com".to_string());
        }
        "weibo" => {
            set.insert("weibo.com".to_string());
            set.insert("weibo.cn".to_string());
        }
        "zhihu" => {
            set.insert("zhihu.com".to_string());
        }
        "reddit" => {
            set.insert("reddit.com".to_string());
        }
        _ => {}
    }

    if let Some(cap) = snapshot.site_capabilities(&lower) {
        if let Some(ref d) = cap.domain {
            push_normalized_domain(&mut set, d);
        }
    }
    for spec in snapshot.commands.values() {
        if spec.site.eq_ignore_ascii_case(&lower) {
            if let Some(ref d) = spec.domain {
                push_normalized_domain(&mut set, d);
            }
        }
    }

    set.into_iter().collect()
}

fn push_normalized_domain(set: &mut BTreeSet<String>, raw: &str) {
    let cleaned = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if !cleaned.is_empty() && cleaned != "*" && cleaned.contains('.') {
        set.insert(cleaned);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CookieImportState {
    last_failure_at_ms: Option<u64>,
    last_error: Option<String>,
}

/// Channel 2 offline Chrome cookie importer backed by a short-lived `diting --allow-file-access`
/// child process with a persisted 15-minute failure/Keychain-denial cooldown.
#[derive(Clone)]
pub struct Channel2Importer {
    inner: Arc<Channel2ImporterInner>,
}

struct Channel2ImporterInner {
    diting_dir: PathBuf,
    state_path: PathBuf,
    lock: tokio::sync::Mutex<()>,
    http: reqwest::Client,
}

struct TempChildGuard {
    child: Option<tokio::process::Child>,
    db_path: PathBuf,
}

impl TempChildGuard {
    async fn shutdown_and_cleanup(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if let Some(pid) = child.id() {
                send_sigterm_unix(pid);
            }
            let exited = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            if exited.is_err() {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            }
            let _ = self.child.take();
        }
        cleanup_temp_db_files(&self.db_path);
    }
}

impl Drop for TempChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if let Some(pid) = child.id() {
                send_sigterm_unix(pid);
            }
            let _ = child.start_kill();
        }
        cleanup_temp_db_files(&self.db_path);
    }
}

fn cleanup_temp_db_files(db_path: &Path) {
    let _ = fs::remove_file(db_path);
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    let _ = fs::remove_file(PathBuf::from(wal));
    let mut shm = db_path.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = fs::remove_file(PathBuf::from(shm));
}

#[cfg(unix)]
fn send_sigterm_unix(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn send_sigterm_unix(_pid: u32) {}

impl Channel2Importer {
    pub fn new(state_dir: &Path) -> Self {
        let diting_dir = state_dir.join("diting");
        let state_path = diting_dir.join("cookie_import_state.json");
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("failed to build loopback HTTP client for Channel 2 cookie import");
        Self {
            inner: Arc::new(Channel2ImporterInner {
                diting_dir,
                state_path,
                lock: tokio::sync::Mutex::new(()),
                http,
            }),
        }
    }

    pub fn is_in_cooldown(&self) -> bool {
        self.is_in_cooldown_at(now_epoch_ms())
    }

    fn is_in_cooldown_at(&self, now_ms: u64) -> bool {
        let state = self.load_state();
        matches!(
            state.last_failure_at_ms,
            Some(ts) if now_ms.saturating_sub(ts) < COOKIE_IMPORT_COOLDOWN.as_millis() as u64
        )
    }

    fn load_state(&self) -> CookieImportState {
        let Ok(bytes) = fs::read(&self.inner.state_path) else {
            return CookieImportState::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    fn record_failure(&self, err_msg: &str) {
        let state = CookieImportState {
            last_failure_at_ms: Some(now_epoch_ms()),
            last_error: Some(err_msg.to_string()),
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&state) {
            let _ = write_file_atomic_0600(&self.inner.diting_dir, &self.inner.state_path, &bytes);
        }
    }

    fn clear_failure(&self) {
        let _ = fs::remove_file(&self.inner.state_path);
    }

    /// Import Chrome cookies strictly scoped to `domains` using a short-lived
    /// `diting --allow-file-access` child process. Returns `Ok(vec![])` if `domains` is empty
    /// or if the persisted 15-minute failure cooldown is active.
    pub async fn import_chrome_cookies(
        &self,
        diting_bin: &Path,
        domains: &[String],
    ) -> Result<Vec<CanonicalCookie>, WebCliError> {
        self.import_chrome_cookies_inner(diting_bin, domains, false)
            .await
    }

    /// Explicit user-initiated Chrome cookie import (bypasses the 15-minute failure cooldown).
    pub async fn import_chrome_cookies_force(
        &self,
        diting_bin: &Path,
        domains: &[String],
    ) -> Result<Vec<CanonicalCookie>, WebCliError> {
        self.import_chrome_cookies_inner(diting_bin, domains, true)
            .await
    }

    async fn import_chrome_cookies_inner(
        &self,
        diting_bin: &Path,
        domains: &[String],
        bypass_cooldown: bool,
    ) -> Result<Vec<CanonicalCookie>, WebCliError> {
        let scoped_domains: Vec<String> = domains
            .iter()
            .map(|d| d.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty() && d != "*")
            .collect();
        if scoped_domains.is_empty() {
            debug!("[diting/cookies] Channel 2 skipped: empty domain scope");
            return Ok(Vec::new());
        }

        let _guard = self.inner.lock.lock().await;
        if !bypass_cooldown && self.is_in_cooldown() {
            debug!("[diting/cookies] Channel 2 skipped: persisted failure cooldown active");
            return Ok(Vec::new());
        }

        match self.run_short_lived_import(diting_bin, &scoped_domains).await {
            Ok(cookies) => {
                self.clear_failure();
                Ok(cookies)
            }
            Err(err) => {
                warn!("[diting/cookies] Channel 2 import failed (cooldown 15m): {err}");
                self.record_failure(&err.to_string());
                Err(err)
            }
        }
    }

    async fn run_short_lived_import(
        &self,
        diting_bin: &Path,
        domains: &[String],
    ) -> Result<Vec<CanonicalCookie>, WebCliError> {
        ensure_dir_0700(&self.inner.diting_dir)?;
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            listener.local_addr()?.port()
        };
        let db_path = self
            .inner
            .diting_dir
            .join(format!(".import-{}.db", uuid::Uuid::new_v4().simple()));

        let mut cmd = tokio::process::Command::new(diting_bin);
        cmd.arg("--allow-file-access")
            .env("DITING_BIND", format!("127.0.0.1:{port}"))
            .env("DITING_STORE_PATH", &db_path)
            .env("DITING_NO_PLUGINS", "1")
            .env("DITING_RESTORE_SESSIONS", "0")
            .env_remove("DITING_ALLOW_ANY_HOST")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let child = cmd.spawn().map_err(|e| WebCliError::BrowserConnect {
            kind: BrowserConnectKind::DaemonUnavailable,
            message: format!("Failed to spawn short-lived diting cookie importer: {e}"),
            hint: None,
        })?;

        let mut guard = TempChildGuard {
            child: Some(child),
            db_path,
        };

        let base = format!("http://127.0.0.1:{port}");
        let result = self.drive_import_http(&base, domains).await;
        guard.shutdown_and_cleanup().await;
        result
    }

    async fn drive_import_http(
        &self,
        base: &str,
        domains: &[String],
    ) -> Result<Vec<CanonicalCookie>, WebCliError> {
        // 1. Wait for /health
        let health_url = format!("{base}/health");
        let deadline = tokio::time::Instant::now() + IMPORT_HEALTH_TIMEOUT;
        loop {
            if let Ok(resp) = self
                .inner
                .http
                .get(&health_url)
                .timeout(Duration::from_millis(500))
                .send()
                .await
            {
                if resp.status().is_success() {
                    break;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(WebCliError::Other(
                    "short-lived diting cookie importer /health timed out".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // 2. POST /account/import_browser
        let import_resp = self
            .inner
            .http
            .post(format!("{base}/account/import_browser"))
            .timeout(IMPORT_REQUEST_TIMEOUT)
            .json(&json!({
                "name": "chrome_import",
                "browser": "chrome",
                "domains": domains,
            }))
            .send()
            .await
            .map_err(|e| WebCliError::Other(format!("import_browser request failed: {e}")))?;
        if !import_resp.status().is_success() {
            let status = import_resp.status();
            let body = import_resp.text().await.unwrap_or_default();
            return Err(WebCliError::Other(format!(
                "import_browser failed with HTTP {status}: {body}"
            )));
        }

        // 3. POST /session/create
        let sess_resp = self
            .inner
            .http
            .post(format!("{base}/session/create"))
            .timeout(Duration::from_secs(10))
            .json(&json!({ "account": "chrome_import" }))
            .send()
            .await
            .map_err(|e| WebCliError::Other(format!("session/create request failed: {e}")))?;
        if !sess_resp.status().is_success() {
            let status = sess_resp.status();
            let body = sess_resp.text().await.unwrap_or_default();
            return Err(WebCliError::Other(format!(
                "session/create failed with HTTP {status}: {body}"
            )));
        }
        let sess_json: Value = sess_resp
            .json()
            .await
            .map_err(|e| WebCliError::Other(format!("invalid session/create JSON: {e}")))?;
        let session_id = sess_json
            .get("session_id")
            .or_else(|| sess_json.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| WebCliError::Other("session/create missing session_id".to_string()))?;

        // 4. GET /session/:id/cookies
        let cookies_resp = self
            .inner
            .http
            .get(format!("{base}/session/{session_id}/cookies"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| WebCliError::Other(format!("GET /session/cookies failed: {e}")))?;
        if !cookies_resp.status().is_success() {
            let status = cookies_resp.status();
            let body = cookies_resp.text().await.unwrap_or_default();
            return Err(WebCliError::Other(format!(
                "GET /session/cookies failed with HTTP {status}: {body}"
            )));
        }
        let cookies_json: Value = cookies_resp
            .json()
            .await
            .map_err(|e| WebCliError::Other(format!("invalid cookies JSON: {e}")))?;
        let lines: Vec<String> = cookies_json
            .get("cookies")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok(CookieStore::from_set_cookie_lines(&lines))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cookie_normalization_omits_unspecified_samesite_and_parses_set_cookie_lines() {
        let future = now_epoch_secs() + 3600;
        let past = now_epoch_secs() - 3600;
        let raw = json!([
            {
                "name": "a",
                "value": "1",
                "domain": ".example.com",
                "path": "/",
                "secure": true,
                "httpOnly": true,
                "sameSite": "unspecified",
                "expirationDate": future as f64
            },
            {
                "name": "b",
                "value": "2",
                "domain": ".example.com",
                "sameSite": "no_restriction"
            },
            {
                "name": "c",
                "value": "3",
                "domain": ".example.com",
                "sameSite": "lax"
            },
            {
                "name": "d",
                "value": "4",
                "domain": ".example.com",
                "sameSite": "strict"
            },
            {
                "name": "expired",
                "value": "x",
                "domain": ".example.com",
                "expirationDate": past as f64
            },
            {
                "name": "neg",
                "value": "y",
                "domain": ".example.com",
                "expirationDate": -1.0
            },
            {
                "name": "",
                "value": "empty_name",
                "domain": ".example.com"
            }
        ]);

        let normalized = CookieStore::from_extension_cookies(&raw);
        assert_eq!(normalized.len(), 5);
        assert_eq!(normalized[0].same_site, None);
        assert_eq!(normalized[1].same_site.as_deref(), Some("None"));
        assert_eq!(normalized[2].same_site.as_deref(), Some("Lax"));
        assert_eq!(normalized[3].same_site.as_deref(), Some("Strict"));
        assert_eq!(normalized[4].name, "neg");
        assert_eq!(normalized[4].expires, None);

        let cdp_vals = CookieStore::to_cdp_values(&normalized);
        assert!(cdp_vals[0].get("sameSite").is_none());
        assert_eq!(cdp_vals[1]["sameSite"], json!("None"));

        let lines = vec![
            "sid=abc123; Domain=.x.com; Path=/home; Secure; HttpOnly; SameSite=Lax; Max-Age=7200"
                .to_string(),
            "hostonly=v; Path=/; SameSite=unspecified".to_string(),
            "exp_ok=1; Domain=zhihu.com; Expires=Wed, 21 Oct 2099 07:28:00 GMT".to_string(),
            "exp_old=1; Domain=zhihu.com; Expires=Wed, 21 Oct 2015 07:28:00 GMT".to_string(),
            "ma_zero=1; Domain=zhihu.com; Max-Age=0".to_string(),
        ];
        let parsed = CookieStore::from_set_cookie_lines(&lines);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "sid");
        assert_eq!(parsed[0].domain, ".x.com");
        assert_eq!(parsed[0].path, "/home");
        assert!(parsed[0].secure && parsed[0].http_only);
        assert_eq!(parsed[0].same_site.as_deref(), Some("Lax"));
        assert!(parsed[0].expires.is_some());

        assert_eq!(parsed[1].name, "hostonly");
        assert_eq!(parsed[1].host_only, Some(true));
        assert_eq!(parsed[1].same_site, None);

        assert_eq!(parsed[2].name, "exp_ok");
        assert_eq!(parsed[2].domain, ".zhihu.com");
        assert_eq!(parsed[2].host_only, Some(false));
        assert!(parsed[2].expires.unwrap() > now_epoch_secs());
    }

    #[test]
    fn cookie_store_saves_atomically_with_0600_mode_and_merges_by_key() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CookieStore::new(tmp.path());
        let first = vec![
            CanonicalCookie {
                name: "sid".to_string(),
                value: "v1".to_string(),
                domain: ".Example.COM".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some("Lax".to_string()),
                expires: None,
                host_only: None,
            },
            CanonicalCookie {
                name: "other".to_string(),
                value: "keep".to_string(),
                domain: "zhihu.com".to_string(),
                path: "/".to_string(),
                secure: false,
                http_only: false,
                same_site: None,
                expires: None,
                host_only: None,
            },
        ];
        store.merge_and_save_0600(&first).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let update = vec![CanonicalCookie {
            name: "sid".to_string(),
            value: "v2".to_string(),
            domain: ".example.com".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: None,
            expires: None,
            host_only: None,
        }];
        let merged = store.merge_and_save_0600(&update).unwrap();
        assert_eq!(merged.len(), 2);
        let sid = merged.iter().find(|c| c.name == "sid").unwrap();
        assert_eq!(sid.value, "v2");
        assert!(sid.same_site.is_none());
    }

    #[tokio::test]
    async fn channel2_skips_when_domains_empty_and_respects_persisted_failure_cooldown() {
        let tmp = tempfile::tempdir().unwrap();
        let importer = Channel2Importer::new(tmp.path());

        // Empty domains -> Ok(vec![]) without spawning
        let res = importer
            .import_chrome_cookies(Path::new("/nonexistent/diting"), &[])
            .await
            .unwrap();
        assert!(res.is_empty());

        // Persisted failure timestamp blocks retries for 15m
        importer.record_failure("Keychain denied");
        assert!(importer.is_in_cooldown());
        let res2 = importer
            .import_chrome_cookies(
                Path::new("/nonexistent/diting"),
                &["x.com".to_string()],
            )
            .await
            .unwrap();
        assert!(res2.is_empty());
    }
}
