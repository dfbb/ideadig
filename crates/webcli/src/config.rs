use crate::catalog::CatalogSnapshot;
use crate::error::WebCliError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowMode {
    #[default]
    Background,
    Foreground,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccessPolicy {
    #[default]
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum FsPolicy {
    #[default]
    NoDiskIo,
    Sandbox {
        root: PathBuf,
        #[serde(default)]
        read_allowlist: Vec<PathBuf>,
    },
    Unrestricted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DitingBinarySource {
    EnvOverride,
    AutoUpdated,
    Bundled,
    Path,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DitingUpdateReport {
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub applied: bool,
    pub hot_swapped: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", content = "endpoint", rename_all = "kebab-case")]
pub enum BridgeMode {
    #[default]
    DitingWithExtensionFallback,
    /// Explicit extension-only auto mode (Embedded <-> External 19825, no diting).
    Auto,
    EmbeddedOnly,
    ExternalOnly,
    DirectCdp(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "context_id", rename_all = "kebab-case")]
pub enum ProfileSelection {
    Required(String),
    Preferred(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum UpstreamSource {
    Npm {
        package: String,
        version: Option<String>,
        integrity: Option<String>,
    },
    GitHub {
        repo: String,
        git_ref: String,
    },
    TarballUrl {
        url: String,
        sha256: String,
    },
}

impl Default for UpstreamSource {
    fn default() -> Self {
        Self::GitHub {
            repo: "jackwener/OpenCLI".to_string(),
            git_ref: "main".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteSlotPolicy {
    pub pool_size: usize,
    pub min_interval_ms: u64,
    pub max_interval_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteSessionMode {
    Ephemeral,
    Persistent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterOrigin {
    External,
    Synced,
    Embedded,
}

#[derive(Debug, Clone)]
pub struct WebCliConfig {
    pub window_mode: WindowMode,
    pub access_policy: AccessPolicy,
    pub bridge_mode: BridgeMode,
    pub profile: Option<ProfileSelection>,
    pub state_dir: PathBuf,
    pub external_adapters_dir: Option<PathBuf>,
    pub upstream_cache_dir: PathBuf,
    pub upstream_source: UpstreamSource,
    pub disabled_sites: HashSet<String>,
    pub disable_builtins: bool,
    pub site_slots: HashMap<String, SiteSlotPolicy>,
    pub connect_timeout: Duration,
    pub command_timeout: Duration,
    pub js_pool_size: usize,
    pub env_overrides: HashMap<String, String>,
    pub env_allowlist: HashSet<String>,
    pub fs_policy: FsPolicy,
    pub bridge_port: u16,
    pub open_extension_store_on_missing: bool,
    #[doc(hidden)]
    pub http_rewrite_base: Option<String>,
}

pub fn default_open_extension_store_on_missing() -> bool {
    std::env::var("WEBCLI_DISABLE_EXTENSION_PROMPT").as_deref() != Ok("1")
}

pub fn default_state_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".webcli")
}

pub fn default_js_pool_size() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(2, 4)
}

pub fn default_env_allowlist() -> HashSet<String> {
    ["TZ", "LANG", "LC_ALL", "NO_COLOR"]
        .into_iter()
        .map(String::from)
        .collect()
}

impl Default for WebCliConfig {
    fn default() -> Self {
        let state_dir = default_state_dir();
        let upstream_cache_dir = state_dir.join("upstream");
        Self {
            window_mode: WindowMode::Background,
            access_policy: AccessPolicy::ReadOnly,
            bridge_mode: BridgeMode::default(),
            profile: None,
            state_dir,
            external_adapters_dir: None,
            upstream_cache_dir,
            upstream_source: UpstreamSource::default(),
            disabled_sites: HashSet::new(),
            disable_builtins: false,
            site_slots: HashMap::new(),
            connect_timeout: Duration::from_secs(45),
            command_timeout: Duration::from_secs(60),
            js_pool_size: default_js_pool_size(),
            env_overrides: HashMap::new(),
            env_allowlist: default_env_allowlist(),
            fs_policy: FsPolicy::NoDiskIo,
            bridge_port: 19825,
            open_extension_store_on_missing: default_open_extension_store_on_missing(),
            http_rewrite_base: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WebCliBuilder {
    pub window_mode: WindowMode,
    pub access_policy: AccessPolicy,
    pub bridge_mode: BridgeMode,
    pub profile: Option<ProfileSelection>,
    pub state_dir: Option<PathBuf>,
    pub external_adapters_dir: Option<PathBuf>,
    pub upstream_cache_dir: Option<PathBuf>,
    pub upstream_source: UpstreamSource,
    pub disabled_sites: HashSet<String>,
    pub disable_builtins: bool,
    pub site_slots: HashMap<String, SiteSlotPolicy>,
    pub connect_timeout: Duration,
    pub command_timeout: Duration,
    pub js_pool_size: usize,
    pub env_overrides: HashMap<String, String>,
    pub env_allowlist: HashSet<String>,
    pub fs_policy: FsPolicy,
    pub bridge_port: u16,
    pub open_extension_store_on_missing: bool,
    #[doc(hidden)]
    pub http_rewrite_base: Option<String>,
}

impl Default for WebCliBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl WebCliBuilder {
    pub fn new() -> Self {
        Self {
            window_mode: WindowMode::Background,
            access_policy: AccessPolicy::ReadOnly,
            bridge_mode: BridgeMode::default(),
            profile: None,
            state_dir: None,
            external_adapters_dir: None,
            upstream_cache_dir: None,
            upstream_source: UpstreamSource::default(),
            disabled_sites: HashSet::new(),
            disable_builtins: false,
            site_slots: HashMap::new(),
            connect_timeout: Duration::from_secs(45),
            command_timeout: Duration::from_secs(60),
            js_pool_size: default_js_pool_size(),
            env_overrides: HashMap::new(),
            env_allowlist: default_env_allowlist(),
            fs_policy: FsPolicy::NoDiskIo,
            bridge_port: 19825,
            open_extension_store_on_missing: default_open_extension_store_on_missing(),
            http_rewrite_base: None,
        }
    }

    pub fn window_mode(mut self, mode: WindowMode) -> Self {
        self.window_mode = mode;
        self
    }

    pub fn access_policy(mut self, policy: AccessPolicy) -> Self {
        self.access_policy = policy;
        self
    }

    pub fn bridge_mode(mut self, mode: BridgeMode) -> Self {
        self.bridge_mode = mode;
        self
    }

    pub fn profile(mut self, profile: Option<ProfileSelection>) -> Self {
        self.profile = profile;
        self
    }

    pub fn state_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(dir.into());
        self
    }

    pub fn external_adapters_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.external_adapters_dir = Some(dir.into());
        self
    }

    pub fn upstream_cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.upstream_cache_dir = Some(dir.into());
        self
    }

    pub fn upstream_source(mut self, source: UpstreamSource) -> Self {
        self.upstream_source = source;
        self
    }

    pub fn disabled_sites(mut self, sites: impl IntoIterator<Item = String>) -> Self {
        self.disabled_sites = sites.into_iter().collect();
        self
    }

    pub fn disable_builtins(mut self, disable: bool) -> Self {
        self.disable_builtins = disable;
        self
    }

    pub fn site_slot(mut self, site: impl Into<String>, policy: SiteSlotPolicy) -> Self {
        self.site_slots.insert(site.into(), policy);
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    pub fn js_pool_size(mut self, size: usize) -> Self {
        self.js_pool_size = size.max(1);
        self
    }

    pub fn env_override(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.env_overrides.insert(key.into(), val.into());
        self
    }

    pub fn fs_policy(mut self, policy: FsPolicy) -> Self {
        self.fs_policy = policy;
        self
    }

    pub fn bridge_port(mut self, port: u16) -> Self {
        self.bridge_port = port;
        self
    }

    pub fn open_extension_store_on_missing(mut self, open: bool) -> Self {
        self.open_extension_store_on_missing = open;
        self
    }

    #[doc(hidden)]
    pub fn http_rewrite_base(mut self, base: impl Into<String>) -> Self {
        self.http_rewrite_base = Some(base.into());
        self
    }

    pub fn into_config(self) -> WebCliConfig {
        let state_dir = self.state_dir.unwrap_or_else(default_state_dir);
        let upstream_cache_dir = self
            .upstream_cache_dir
            .unwrap_or_else(|| state_dir.join("upstream"));
        WebCliConfig {
            window_mode: self.window_mode,
            access_policy: self.access_policy,
            bridge_mode: self.bridge_mode,
            profile: self.profile,
            state_dir,
            external_adapters_dir: self.external_adapters_dir,
            upstream_cache_dir,
            upstream_source: self.upstream_source,
            disabled_sites: self.disabled_sites,
            disable_builtins: self.disable_builtins,
            site_slots: self.site_slots,
            connect_timeout: self.connect_timeout,
            command_timeout: self.command_timeout,
            js_pool_size: self.js_pool_size.max(1),
            env_overrides: self.env_overrides,
            env_allowlist: self.env_allowlist,
            fs_policy: self.fs_policy,
            bridge_port: self.bridge_port,
            open_extension_store_on_missing: self.open_extension_store_on_missing,
            http_rewrite_base: self.http_rewrite_base,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CallRequest {
    pub site: String,
    pub command: String,
    pub args: serde_json::Value,
    pub timeout: Option<Duration>,
    pub window_mode: Option<WindowMode>,
    pub site_session: Option<SiteSessionMode>,
    pub profile: Option<ProfileSelection>,
    pub keep_tab: bool,
    pub capture_article_in_memory: bool,
}

impl CallRequest {
    pub fn new(
        site: impl Into<String>,
        command: impl Into<String>,
        args: serde_json::Value,
    ) -> Self {
        Self {
            site: site.into(),
            command: command.into(),
            args,
            timeout: None,
            window_mode: None,
            site_session: None,
            profile: None,
            keep_tab: false,
            capture_article_in_memory: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallResult {
    pub site: String,
    pub command: String,
    pub data: serde_json::Value,
    pub columns: Option<Vec<String>>,
    pub origin: AdapterOrigin,
    pub warnings: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogStats {
    pub snapshot_id: u64,
    pub site_count: usize,
    pub command_count: usize,
    pub external_count: usize,
    pub synced_active: bool,
}

// ── Frozen Cross-Slice Bridge & Execution Contracts ──────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeCommandRequest {
    pub action: String,
    pub payload: serde_json::Value,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeCommandResponse {
    pub data: serde_json::Value,
    pub page: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProfileInfo {
    pub context_id: String,
    pub browser_name: Option<String>,
    pub extension_version: Option<String>,
    pub connected_at_ms: Option<u64>,
    pub active_tabs: Option<usize>,
    pub is_default: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeStatus {
    pub mode: String,
    pub connected: bool,
    pub daemon_version: Option<String>,
    pub port: u16,
    pub profiles: Vec<BrowserProfileInfo>,
    pub active_leases: usize,
    #[serde(default)]
    pub diting_running: bool,
    #[serde(default)]
    pub diting_version: Option<String>,
    #[serde(default)]
    pub diting_source: Option<DitingBinarySource>,
    #[serde(default)]
    pub extension_connected: bool,
    #[serde(default)]
    pub extension_version: Option<String>,
}

pub trait BrowserCommandBridge: Send + Sync + 'static {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecMode {
    #[default]
    Normal,
    AuthQuickCheck,
    AuthRefresh,
}

#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub site: String,
    pub command: String,
    pub args: serde_json::Map<String, serde_json::Value>,
    pub mode: ExecMode,
    pub timeout: Duration,
    pub window_mode: WindowMode,
    pub site_session: Option<SiteSessionMode>,
    pub profile: Option<ProfileSelection>,
    pub keep_tab: bool,
    pub run_id: Option<String>,
    pub session_override: Option<String>,
    pub is_pooled_slot: bool,
    pub capture_article_in_memory: bool,
    pub snapshot: Option<Arc<CatalogSnapshot>>,
}
