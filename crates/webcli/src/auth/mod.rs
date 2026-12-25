use crate::catalog::{CatalogSnapshot, CommandAccess};
use crate::config::{
    CallResult, ExecMode, ExecRequest, ProfileSelection, SiteSessionMode, WindowMode,
};
use crate::error::{AuthRecovery, WebCliError};
use futures_util::stream::{self, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const AUTH_REFRESH_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;
const AUTH_REFRESH_STATE_VERSION: u32 = 1;
const DEFAULT_AUTH_CONCURRENCY: usize = 4;
const DEFAULT_AUTH_TIMEOUT_SECS: u64 = 30;
const DEFAULT_LOGIN_TIMEOUT_SECS: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthStatusMode {
    #[default]
    Quick,
    Full,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthStatusOptions {
    pub sites: Option<Vec<String>>,
    pub mode: AuthStatusMode,
    pub concurrency: Option<usize>,
    pub timeout: Option<Duration>,
    pub profile: Option<ProfileSelection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatusRow {
    pub site: String,
    pub status: String,
    pub logged_in: Option<bool>,
    pub identity: String,
    pub checked: String,
    pub error: Option<String>,
    pub recovery: Option<AuthRecovery>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthRefreshOptions {
    pub sites: Option<Vec<String>>,
    pub force: bool,
    pub concurrency: Option<usize>,
    pub timeout: Option<Duration>,
    pub profile: Option<ProfileSelection>,
    /// Optional wall-clock override (epoch ms) for deterministic tests.
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthRefreshRow {
    pub site: String,
    pub status: String,
    pub last_touched_at: Option<u64>,
    pub next_refresh_at: Option<u64>,
    pub error: Option<String>,
    pub recovery: Option<AuthRecovery>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthLoginOptions {
    pub timeout: Option<Duration>,
    pub profile: Option<ProfileSelection>,
    pub window_mode: Option<WindowMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthLoginResult {
    pub site: String,
    pub logged_in: bool,
    pub status: String,
    pub identity: String,
    pub data: Value,
    pub elapsed_ms: u64,
}

/// Decoupled execution hook for auth checks, keepalive refresh, and interactive login.
/// Implemented in Task 9 over `JsRuntimePool` (regular pool vs isolated transient runtime).
pub trait AuthRunner: Send + Sync {
    fn run_exec(
        &self,
        req: ExecRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>>;

    fn run_transient(
        &self,
        req: ExecRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>>;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AuthRefreshSiteState {
    last_touched_at: Option<u64>,
    last_attempt_at: Option<u64>,
    last_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuthRefreshState {
    version: u32,
    sites: HashMap<String, AuthRefreshSiteState>,
}

impl Default for AuthRefreshState {
    fn default() -> Self {
        Self {
            version: AUTH_REFRESH_STATE_VERSION,
            sites: HashMap::new(),
        }
    }
}

pub async fn check_auth_status(
    runner: &dyn AuthRunner,
    catalog: &CatalogSnapshot,
    opts: AuthStatusOptions,
) -> Result<Vec<AuthStatusRow>, WebCliError> {
    let target_sites = select_auth_sites(catalog, opts.sites.as_deref());
    let concurrency = opts.concurrency.unwrap_or(DEFAULT_AUTH_CONCURRENCY).max(1);
    let timeout = opts
        .timeout
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_AUTH_TIMEOUT_SECS));
    let mode = opts.mode;
    let profile = opts.profile;

    let mut rows: Vec<AuthStatusRow> = stream::iter(target_sites.into_iter().map(|site| {
        let profile = profile.clone();
        async move { check_single_site(runner, catalog, site, mode, timeout, profile).await }
    }))
    .buffer_unordered(concurrency)
    .collect()
    .await;

    rows.sort_by(|a, b| a.site.cmp(&b.site));
    Ok(rows)
}

async fn check_single_site(
    runner: &dyn AuthRunner,
    catalog: &CatalogSnapshot,
    site: String,
    mode: AuthStatusMode,
    timeout: Duration,
    profile: Option<ProfileSelection>,
) -> AuthStatusRow {
    let mut args = Map::new();
    args.insert("timeout".to_string(), Value::from(timeout.as_secs().max(1)));

    let exec_mode = match mode {
        AuthStatusMode::Quick => ExecMode::AuthQuickCheck,
        AuthStatusMode::Full => ExecMode::Normal,
    };
    let checked_label = match mode {
        AuthStatusMode::Quick => "quick",
        AuthStatusMode::Full => "full",
    };

    let req = ExecRequest {
        site: site.clone(),
        command: "whoami".to_string(),
        args,
        mode: exec_mode,
        timeout,
        window_mode: WindowMode::Background,
        site_session: Some(SiteSessionMode::Ephemeral),
        profile,
        keep_tab: false,
        run_id: None,
        session_override: None,
        is_pooled_slot: false,
        capture_article_in_memory: false,
        snapshot: None,
    };

    match runner.run_exec(req).await {
        Ok(res) => match mode {
            AuthStatusMode::Quick => match extract_logged_in(&res.data) {
                Some(true) => AuthStatusRow {
                    site,
                    status: "logged_in".to_string(),
                    logged_in: Some(true),
                    identity: extract_identity(&res.data),
                    checked: "quick".to_string(),
                    error: None,
                    recovery: None,
                },
                Some(false) => AuthStatusRow {
                    recovery: Some(build_recovery(catalog, &site)),
                    site,
                    status: "not_logged_in".to_string(),
                    logged_in: Some(false),
                    identity: String::new(),
                    checked: "quick".to_string(),
                    error: None,
                },
                None => AuthStatusRow {
                    site,
                    status: "unknown".to_string(),
                    logged_in: None,
                    identity: String::new(),
                    checked: "quick".to_string(),
                    error: Some("quickCheck returned no boolean logged_in signal".to_string()),
                    recovery: None,
                },
            },
            AuthStatusMode::Full => {
                if extract_logged_in(&res.data) == Some(false) {
                    AuthStatusRow {
                        recovery: Some(build_recovery(catalog, &site)),
                        site,
                        status: "not_logged_in".to_string(),
                        logged_in: Some(false),
                        identity: String::new(),
                        checked: "full".to_string(),
                        error: None,
                    }
                } else {
                    AuthStatusRow {
                        site,
                        status: "logged_in".to_string(),
                        logged_in: Some(true),
                        identity: extract_identity(&res.data),
                        checked: "full".to_string(),
                        error: None,
                        recovery: None,
                    }
                }
            }
        },
        Err(WebCliError::AuthRequired { recovery, .. }) => AuthStatusRow {
            recovery: recovery.or_else(|| Some(build_recovery(catalog, &site))),
            site,
            status: "not_logged_in".to_string(),
            logged_in: Some(false),
            identity: String::new(),
            checked: checked_label.to_string(),
            error: None,
        },
        Err(WebCliError::UnsupportedCapability { reason, .. }) => AuthStatusRow {
            site,
            status: "unknown".to_string(),
            logged_in: None,
            identity: String::new(),
            checked: "skipped".to_string(),
            error: Some(reason),
            recovery: None,
        },
        Err(err) => AuthStatusRow {
            site,
            status: "error".to_string(),
            logged_in: None,
            identity: String::new(),
            checked: checked_label.to_string(),
            error: Some(err.to_string()),
            recovery: None,
        },
    }
}

pub async fn refresh_auth(
    runner: &dyn AuthRunner,
    catalog: &CatalogSnapshot,
    state_dir: &Path,
    opts: AuthRefreshOptions,
) -> Result<Vec<AuthRefreshRow>, WebCliError> {
    let state_path = state_dir.join("auth-refresh.json");
    let mut state = load_refresh_state(&state_path)?;
    let now_ms = opts.now_ms.unwrap_or_else(now_epoch_ms);
    let target_sites = select_auth_sites(catalog, opts.sites.as_deref());
    let concurrency = opts.concurrency.unwrap_or(DEFAULT_AUTH_CONCURRENCY).max(1);
    let timeout = opts
        .timeout
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_AUTH_TIMEOUT_SECS));

    let mut rows: Vec<AuthRefreshRow> = Vec::with_capacity(target_sites.len());
    let mut to_run: Vec<(String, Option<u64>)> = Vec::new();

    for site in target_sites {
        let entry = state.sites.get(&site);
        let prev_touched = entry.and_then(|e| e.last_touched_at);
        if !opts.force {
            if let Some(touched) = prev_touched {
                if now_ms.saturating_sub(touched) < AUTH_REFRESH_INTERVAL_MS {
                    rows.push(AuthRefreshRow {
                        site,
                        status: "skipped".to_string(),
                        last_touched_at: Some(touched),
                        next_refresh_at: Some(touched.saturating_add(AUTH_REFRESH_INTERVAL_MS)),
                        error: None,
                        recovery: None,
                    });
                    continue;
                }
            }
        }
        to_run.push((site, prev_touched));
    }

    let profile = opts.profile;
    let executed: Vec<(String, AuthRefreshRow, bool)> =
        stream::iter(to_run.into_iter().map(|(site, prev_touched)| {
            let profile = profile.clone();
            async move {
                refresh_single_site(
                    runner,
                    catalog,
                    site,
                    prev_touched,
                    now_ms,
                    timeout,
                    profile,
                )
                .await
            }
        }))
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let mut dirty = false;
    for (site, row, touched_now) in executed {
        let entry = state.sites.entry(site).or_default();
        entry.last_attempt_at = Some(now_ms);
        entry.last_status = Some(row.status.clone());
        if touched_now {
            entry.last_touched_at = Some(now_ms);
        }
        dirty = true;
        rows.push(row);
    }

    if dirty {
        save_refresh_state(&state_path, &state)?;
    }

    rows.sort_by(|a, b| a.site.cmp(&b.site));
    Ok(rows)
}

async fn refresh_single_site(
    runner: &dyn AuthRunner,
    catalog: &CatalogSnapshot,
    site: String,
    prev_touched: Option<u64>,
    now_ms: u64,
    timeout: Duration,
    profile: Option<ProfileSelection>,
) -> (String, AuthRefreshRow, bool) {
    let mut args = Map::new();
    args.insert("timeout".to_string(), Value::from(timeout.as_secs().max(1)));

    let req = ExecRequest {
        site: site.clone(),
        command: "whoami".to_string(),
        args,
        mode: ExecMode::AuthRefresh,
        timeout,
        window_mode: WindowMode::Background,
        site_session: Some(SiteSessionMode::Persistent),
        profile,
        keep_tab: true,
        run_id: None,
        session_override: None,
        is_pooled_slot: false,
        capture_article_in_memory: false,
        snapshot: None,
    };

    let prev_next = prev_touched.map(|t| t.saturating_add(AUTH_REFRESH_INTERVAL_MS));

    match runner.run_exec(req).await {
        Ok(res) => {
            let status = normalize_refresh_status(&res.data).to_string();
            let row = AuthRefreshRow {
                site: site.clone(),
                status,
                last_touched_at: Some(now_ms),
                next_refresh_at: Some(now_ms.saturating_add(AUTH_REFRESH_INTERVAL_MS)),
                error: None,
                recovery: None,
            };
            (site, row, true)
        }
        Err(WebCliError::AuthRequired { recovery, .. }) => {
            let row = AuthRefreshRow {
                recovery: recovery.or_else(|| Some(build_recovery(catalog, &site))),
                site: site.clone(),
                status: "not_logged_in".to_string(),
                last_touched_at: prev_touched,
                next_refresh_at: prev_next,
                error: None,
            };
            (site, row, false)
        }
        Err(WebCliError::UnsupportedCapability { reason, .. }) => {
            let row = AuthRefreshRow {
                site: site.clone(),
                status: "unsupported".to_string(),
                last_touched_at: prev_touched,
                next_refresh_at: prev_next,
                error: Some(reason),
                recovery: None,
            };
            (site, row, false)
        }
        Err(err) => {
            let row = AuthRefreshRow {
                site: site.clone(),
                status: "error".to_string(),
                last_touched_at: prev_touched,
                next_refresh_at: prev_next,
                error: Some(err.to_string()),
                recovery: None,
            };
            (site, row, false)
        }
    }
}

pub async fn run_auth_login(
    runner: &dyn AuthRunner,
    catalog: &CatalogSnapshot,
    site: &str,
    opts: AuthLoginOptions,
) -> Result<AuthLoginResult, WebCliError> {
    let site_lc = site.trim().to_ascii_lowercase();
    let Some(spec) = catalog.resolve_command(&site_lc, "login") else {
        return Err(WebCliError::UnsupportedCapability {
            site: site_lc,
            command: "login".to_string(),
            reason: "site does not register an interactive login adapter".to_string(),
        });
    };

    let timeout = opts
        .timeout
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_LOGIN_TIMEOUT_SECS));
    let window_mode = opts
        .window_mode
        .or(spec.default_window_mode)
        .unwrap_or(WindowMode::Foreground);

    let mut args = Map::new();
    args.insert("timeout".to_string(), Value::from(timeout.as_secs().max(1)));

    let req = ExecRequest {
        site: spec.site.clone(),
        command: spec.name.clone(),
        args,
        mode: ExecMode::Normal,
        timeout,
        window_mode,
        site_session: Some(SiteSessionMode::Persistent),
        profile: opts.profile,
        keep_tab: true,
        run_id: None,
        session_override: None,
        is_pooled_slot: false,
        capture_article_in_memory: false,
        snapshot: None,
    };

    let res = runner.run_transient(req).await?;
    let logged_in = extract_logged_in(&res.data).unwrap_or(true);
    let status = res
        .data
        .as_object()
        .and_then(|o| o.get("status"))
        .and_then(Value::as_str)
        .unwrap_or(if logged_in { "logged_in" } else { "not_logged_in" })
        .to_string();
    let identity = extract_identity(&res.data);

    Ok(AuthLoginResult {
        site: spec.site.clone(),
        logged_in,
        status,
        identity,
        data: res.data,
        elapsed_ms: res.elapsed_ms,
    })
}

fn select_auth_sites(catalog: &CatalogSnapshot, filter: Option<&[String]>) -> Vec<String> {
    let filter_set: Option<HashSet<String>> = filter.map(|list| {
        list.iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    });

    let mut sites = BTreeSet::new();
    for spec in catalog.commands.values() {
        if spec.name == "whoami" && spec.browser && spec.access == CommandAccess::Read {
            if let Some(ref wanted) = filter_set {
                if !wanted.contains(&spec.site.to_ascii_lowercase()) {
                    continue;
                }
            }
            sites.insert(spec.site.clone());
        }
    }
    sites.into_iter().collect()
}

fn build_recovery(catalog: &CatalogSnapshot, site: &str) -> AuthRecovery {
    if let Some(cap) = catalog.site_capabilities(site) {
        let login_url = cap.login_url.unwrap_or_else(|| {
            cap.domain
                .map(|d| {
                    if d.starts_with("http://") || d.starts_with("https://") {
                        d
                    } else {
                        format!("https://{d}")
                    }
                })
                .unwrap_or_else(|| format!("https://{site}.com"))
        });
        AuthRecovery {
            site: cap.site,
            login_url,
            has_login_command: cap.has_auth_login,
        }
    } else {
        AuthRecovery {
            site: site.to_string(),
            login_url: format!("https://{site}.com"),
            has_login_command: false,
        }
    }
}

pub(crate) fn extract_logged_in(data: &Value) -> Option<bool> {
    match data {
        Value::Bool(b) => Some(*b),
        Value::Object(map) => map.get("logged_in").and_then(Value::as_bool),
        Value::Array(arr) => {
            if arr.len() == 1 {
                extract_logged_in(&arr[0])
            } else {
                // Key-value rows like [{ field: "logged_in", value: true }]
                for row in arr {
                    if let Some(obj) = row.as_object() {
                        if obj.get("field").and_then(Value::as_str) == Some("logged_in") {
                            match obj.get("value") {
                                Some(Value::Bool(b)) => return Some(*b),
                                Some(Value::String(s)) if s == "true" => return Some(true),
                                Some(Value::String(s)) if s == "false" => return Some(false),
                                _ => {}
                            }
                        }
                    }
                }
                None
            }
        }
        _ => None,
    }
}

fn blocked_identity_key_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:email|phone|real.?name|first.?name|last.?name|cookie|token|session|secret|password|csrf|jwt|bearer|wt2)",
        )
        .expect("valid regex")
    })
}

fn scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(crate) fn extract_identity(data: &Value) -> String {
    let blocked = blocked_identity_key_regex();
    let priority_keys = [
        "username",
        "screen_name",
        "handle",
        "nickname",
        "name",
        "user_id",
        "id",
        "url_token",
        "url",
    ];

    if let Value::Array(arr) = data {
        if arr.len() > 1 {
            // Key-value rows like [{ field: "Username", value: "u/alice" }, ...]
            for key in priority_keys {
                if blocked.is_match(key) {
                    continue;
                }
                for row in arr {
                    if let Some(obj) = row.as_object() {
                        if let Some(field) = obj.get("field").and_then(Value::as_str) {
                            if field.trim().eq_ignore_ascii_case(key) {
                                if let Some(val) = obj.get("value").and_then(scalar_string) {
                                    return val;
                                }
                            }
                        }
                    }
                }
            }
            return String::new();
        }
    }

    let obj = match data {
        Value::Object(m) => m,
        Value::Array(arr) if arr.len() == 1 => match arr[0].as_object() {
            Some(m) => m,
            None => return String::new(),
        },
        _ => return String::new(),
    };

    for key in priority_keys {
        if blocked.is_match(key) {
            continue;
        }
        if let Some(val) = obj.get(key).and_then(scalar_string) {
            return val;
        }
    }
    for (k, v) in obj {
        if k == "site" || k == "logged_in" || k == "status" || blocked.is_match(k) {
            continue;
        }
        if let Some(val) = scalar_string(v) {
            return val;
        }
    }
    String::new()
}

fn normalize_refresh_status(data: &Value) -> &'static str {
    if let Some(obj) = data.as_object() {
        if obj.get("status").and_then(Value::as_str) == Some("refreshed")
            || obj.get("refreshed").and_then(Value::as_bool) == Some(true)
        {
            return "refreshed";
        }
    }
    "touched"
}

fn load_refresh_state(path: &Path) -> Result<AuthRefreshState, WebCliError> {
    match fs::read(path) {
        Ok(bytes) => {
            if let Ok(parsed) = serde_json::from_slice::<AuthRefreshState>(&bytes) {
                if parsed.version == AUTH_REFRESH_STATE_VERSION {
                    return Ok(parsed);
                }
            }
            Ok(AuthRefreshState::default())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AuthRefreshState::default()),
        Err(e) => Err(WebCliError::Io(e)),
    }
}

fn save_refresh_state(path: &Path, state: &AuthRefreshState) -> Result<(), WebCliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path: PathBuf = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let mut payload = serde_json::to_vec_pretty(state)
        .map_err(|e| WebCliError::Other(format!("serialize auth-refresh.json: {e}")))?;
    payload.push(b'\n');
    fs::write(&tmp_path, &payload)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::EmbeddedBundle;
    use crate::config::{AdapterOrigin, WebCliConfig};
    use serde_json::json;
    use std::sync::Mutex;
    use tempfile::TempDir;

    type MockExecHandler =
        Box<dyn Fn(&ExecRequest) -> Result<CallResult, WebCliError> + Send + Sync>;

    struct MockAuthRunner {
        exec_calls: Mutex<Vec<ExecRequest>>,
        transient_calls: Mutex<Vec<ExecRequest>>,
        exec_handler: MockExecHandler,
    }

    impl MockAuthRunner {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&ExecRequest) -> Result<CallResult, WebCliError> + Send + Sync + 'static,
        {
            Self {
                exec_calls: Mutex::new(Vec::new()),
                transient_calls: Mutex::new(Vec::new()),
                exec_handler: Box::new(f),
            }
        }
    }

    impl AuthRunner for MockAuthRunner {
        fn run_exec(
            &self,
            req: ExecRequest,
        ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>> {
            let res = (self.exec_handler)(&req);
            self.exec_calls.lock().unwrap().push(req);
            Box::pin(async move { res })
        }

        fn run_transient(
            &self,
            req: ExecRequest,
        ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>> {
            let res = (self.exec_handler)(&req);
            self.transient_calls.lock().unwrap().push(req);
            Box::pin(async move { res })
        }
    }

    fn embedded_catalog() -> CatalogSnapshot {
        let cfg = WebCliConfig::default();
        CatalogSnapshot::build(&cfg, EmbeddedBundle::load(), None, vec![]).unwrap()
    }

    #[tokio::test]
    async fn auth_refresh_respects_24h_throttle_and_force_override() {
        let tmp = TempDir::new().unwrap();
        let catalog = embedded_catalog();
        let runner = MockAuthRunner::new(|req| {
            Ok(CallResult {
                site: req.site.clone(),
                command: req.command.clone(),
                data: json!({ "status": "refreshed" }),
                columns: None,
                origin: AdapterOrigin::Embedded,
                warnings: vec![],
                elapsed_ms: 10,
            })
        });

        let t0: u64 = 1_700_000_000_000;
        let first = refresh_auth(
            &runner,
            &catalog,
            tmp.path(),
            AuthRefreshOptions {
                sites: Some(vec!["bilibili".to_string()]),
                force: false,
                now_ms: Some(t0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].status, "refreshed");
        assert_eq!(first[0].last_touched_at, Some(t0));
        assert_eq!(runner.exec_calls.lock().unwrap().len(), 1);
        assert!(tmp.path().join("auth-refresh.json").is_file());

        // 1 hour later -> throttled/skipped, runner NOT invoked
        let t1 = t0 + 60 * 60 * 1000;
        let second = refresh_auth(
            &runner,
            &catalog,
            tmp.path(),
            AuthRefreshOptions {
                sites: Some(vec!["bilibili".to_string()]),
                force: false,
                now_ms: Some(t1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(second[0].status, "skipped");
        assert_eq!(runner.exec_calls.lock().unwrap().len(), 1);

        // With force: true -> executes despite throttle
        let forced = refresh_auth(
            &runner,
            &catalog,
            tmp.path(),
            AuthRefreshOptions {
                sites: Some(vec!["bilibili".to_string()]),
                force: true,
                now_ms: Some(t1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(forced[0].status, "refreshed");
        assert_eq!(forced[0].last_touched_at, Some(t1));
        assert_eq!(runner.exec_calls.lock().unwrap().len(), 2);

        // After 24h -> runs automatically again
        let t2 = t1 + AUTH_REFRESH_INTERVAL_MS + 1;
        let expired = refresh_auth(
            &runner,
            &catalog,
            tmp.path(),
            AuthRefreshOptions {
                sites: Some(vec!["bilibili".to_string()]),
                force: false,
                now_ms: Some(t2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(expired[0].status, "refreshed");
        assert_eq!(runner.exec_calls.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn check_auth_status_handles_quick_full_and_recovery_metadata() {
        let catalog = embedded_catalog();
        let runner = MockAuthRunner::new(|req| match req.site.as_str() {
            "bilibili" => Ok(CallResult {
                site: "bilibili".to_string(),
                command: "whoami".to_string(),
                data: json!({
                    "logged_in": true,
                    "username": "bili_user",
                    "email": "secret@example.com"
                }),
                columns: None,
                origin: AdapterOrigin::Embedded,
                warnings: vec![],
                elapsed_ms: 8,
            }),
            "xiaohongshu" => Err(WebCliError::AuthRequired {
                domain: "xiaohongshu.com".to_string(),
                message: "please login".to_string(),
                recovery: None,
            }),
            _ => Err(WebCliError::UnsupportedCapability {
                site: req.site.clone(),
                command: "whoami".to_string(),
                reason: "quickCheck not implemented".to_string(),
            }),
        });

        let rows = check_auth_status(
            &runner,
            &catalog,
            AuthStatusOptions {
                sites: Some(vec![
                    "bilibili".to_string(),
                    "xiaohongshu".to_string(),
                    "zhihu".to_string(),
                ]),
                mode: AuthStatusMode::Quick,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].site, "bilibili");
        assert_eq!(rows[0].status, "logged_in");
        assert_eq!(rows[0].identity, "bili_user");

        assert_eq!(rows[1].site, "xiaohongshu");
        assert_eq!(rows[1].status, "not_logged_in");
        assert_eq!(rows[1].logged_in, Some(false));
        let rec = rows[1].recovery.as_ref().expect("recovery expected");
        assert!(rec.has_login_command);
        assert!(!rec.login_url.is_empty());

        assert_eq!(rows[2].site, "zhihu");
        assert_eq!(rows[2].status, "unknown");
        assert_eq!(rows[2].checked, "skipped");

        assert_eq!(
            extract_identity(&json!([
                { "field": "Username", "value": "u/alice" },
                { "field": "ID", "value": "t2_123" }
            ])),
            "u/alice"
        );
    }

    #[tokio::test]
    async fn run_auth_login_uses_transient_runner_and_rejects_missing_login() {
        let catalog = embedded_catalog();
        let runner = MockAuthRunner::new(|req| {
            Ok(CallResult {
                site: req.site.clone(),
                command: req.command.clone(),
                data: json!({
                    "status": "logged_in",
                    "logged_in": true,
                    "username": "new_user"
                }),
                columns: None,
                origin: AdapterOrigin::Embedded,
                warnings: vec![],
                elapsed_ms: 120,
            })
        });

        let res = run_auth_login(&runner, &catalog, "bilibili", AuthLoginOptions::default())
            .await
            .unwrap();
        assert!(res.logged_in);
        assert_eq!(res.identity, "new_user");
        assert_eq!(runner.transient_calls.lock().unwrap().len(), 1);
        assert_eq!(runner.exec_calls.lock().unwrap().len(), 0);
        assert_eq!(
            runner.transient_calls.lock().unwrap()[0].window_mode,
            WindowMode::Foreground
        );

        let err = run_auth_login(&runner, &catalog, "hackernews", AuthLoginOptions::default())
            .await
            .unwrap_err();
        assert!(matches!(err, WebCliError::UnsupportedCapability { .. }));
    }
}
