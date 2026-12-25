use std::path::PathBuf;
use std::time::Duration;

use crate::types::PoolRoutingMode;

/// Controls Tier 1 (DeepL iOS Oneshot REST / self-hosted DeepLX) activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tier1Mode {
    /// Enables anonymous DeepL iOS Oneshot REST plus optional Pro / self-hosted DeepLX.
    Enabled,
    /// Uses only user-configured self-hosted DeepLX URLs or Pro `dl_session`; skips anonymous endpoint in 0ms.
    #[default]
    SelfHostedOnly,
    /// Completely skips Tier 1 in 0ms.
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier1Config {
    pub mode: Tier1Mode,
    pub skip_warm: bool,
    pub dl_session: Option<String>,
    pub self_hosted_deeplx_urls: Vec<String>,
    pub self_hosted_token: Option<String>,
    pub attempt_timeout: Duration,
}

impl Default for Tier1Config {
    fn default() -> Self {
        Self {
            mode: Tier1Mode::SelfHostedOnly,
            skip_warm: true,
            dl_session: None,
            self_hosted_deeplx_urls: Vec::new(),
            self_hosted_token: None,
            attempt_timeout: Duration::from_millis(8_000),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tier2Config {
    pub enabled: bool,
    pub pool_concurrency: usize,
    pub pool_routing_mode: PoolRoutingMode,
    pub mymemory_email: Option<String>,
}

impl Default for Tier2Config {
    fn default() -> Self {
        Self {
            enabled: true,
            pool_concurrency: 6,
            pool_routing_mode: PoolRoutingMode::Balanced,
            mymemory_email: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tier3Config {
    pub enabled: bool,
}

impl Default for Tier3Config {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone)]
pub struct WaterfallConfig {
    pub total_timeout: Duration,
    pub tier1: Tier1Config,
    pub tier2: Tier2Config,
    pub tier3: Tier3Config,
    pub transient_cooldown_base: Duration,
    pub persist_path: Option<PathBuf>,
}

impl Default for WaterfallConfig {
    fn default() -> Self {
        Self {
            total_timeout: Duration::from_millis(35_000),
            tier1: Tier1Config::default(),
            tier2: Tier2Config::default(),
            tier3: Tier3Config::default(),
            transient_cooldown_base: Duration::from_millis(60_000),
            persist_path: None,
        }
    }
}
