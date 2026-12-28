//! `webcli` — In-process Rust social media & web adapter runtime compatible with OpenCLI.

pub const ARCHIVE_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/webcli_assets.bin"));

pub mod auth;
pub mod browser;
pub mod catalog;
pub mod config;
pub mod error;
pub mod facade;
pub mod js;
pub mod sync;
pub mod tools;

pub use auth::{
    AuthLoginOptions, AuthLoginResult, AuthRefreshOptions, AuthRefreshRow, AuthStatusMode,
    AuthStatusOptions, AuthStatusRow,
};
pub use catalog::{
    ArgSpec, CatalogSnapshot, CommandAccess, CommandSpec, EmbeddedBundle, Layer, ManifestEntry,
    NavigateBefore, SiteCapabilities, SiteSummary, UpstreamMeta,
};
pub use config::{
    AccessPolicy, AdapterOrigin, BridgeCommandRequest, BridgeCommandResponse, BridgeMode,
    BridgeStatus, BrowserCommandBridge, BrowserProfileInfo, CallRequest, CallResult, CatalogStats,
    DitingBinarySource, DitingUpdateReport, ExecMode, ExecRequest, FsPolicy, ProfileSelection,
    SiteSessionMode, SiteSlotPolicy, UpstreamSource, WebCliBuilder, WebCliConfig, WindowMode,
};
pub use error::{AuthRecovery, BrowserConnectKind, WebCliError};
pub use facade::{
    Comment, CommentsQuery, CommentsResult, CommentsTarget, ContentDetail, ContentKind, Metrics,
    ReadTarget, SearchItem, SearchItemKind, SearchQuery, SearchResult,
};
pub use sync::{SyncMeta, SyncReport};
pub use tools::{tool_schemas, ToolDefinition};

use crate::auth::AuthRunner;
use crate::browser::{
    domains_for_site, generate_run_id, maybe_open_extension_store_if_uninstalled, slot_session_name,
    AdaptiveTransport, CookieStore, SiteSlotScheduler, DEFAULT_CONTEXT_ID, SLOT_WAIT_DEFAULT_MS,
};
use crate::catalog::args::coerce_and_validate_args;
use crate::catalog::manifest::parse_manifest;
use crate::facade::FacadeCaller;
use crate::js::runner::looks_like_cli_module;
use crate::js::{JsRuntimePool, SlotCleanup};
use crate::sync::SyncValidator;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

struct WebCliInner {
    config: Arc<WebCliConfig>,
    snapshot: RwLock<Arc<CatalogSnapshot>>,
    pool: Arc<JsRuntimePool>,
    bridge: Arc<dyn BrowserCommandBridge>,
    adaptive_transport: Option<AdaptiveTransport>,
    site_slots: Arc<SiteSlotScheduler>,
    local_pending_runs: Arc<Mutex<HashSet<String>>>,
    profile_override: RwLock<Option<ProfileSelection>>,
}

impl Drop for WebCliInner {
    fn drop(&mut self) {
        self.pool.shutdown();
        if let Some(ref transport) = self.adaptive_transport {
            transport.shutdown_nonblocking();
        }
    }
}

/// Unified asynchronous Rust social media & web adapter runtime.
///
/// Backed by `Arc<WebCliInner>` (`Clone + Send + Sync`) and safe to share across Tokio tasks.
#[derive(Clone)]
pub struct WebCli {
    inner: Arc<WebCliInner>,
}

impl WebCliBuilder {
    /// Builds a `WebCli` instance backed by `AdaptiveTransport` (prewarming L1/L2 modes).
    pub fn build(self) -> Result<WebCli, WebCliError> {
        let config = Arc::new(self.into_config());
        let transport = AdaptiveTransport::new(Arc::clone(&config));
        transport.prewarm();
        let bridge: Arc<dyn BrowserCommandBridge> = Arc::new(transport.clone());
        let slots = if config.bridge_mode == BridgeMode::DitingWithExtensionFallback {
            SiteSlotScheduler::with_default_ttl()
        } else {
            Arc::clone(transport.site_slots())
        };
        WebCli::build_internal(config, Some(transport), bridge, slots)
    }

    /// Builds a `WebCli` instance with an injected `BrowserCommandBridge` for deterministic offline tests.
    #[doc(hidden)]
    pub fn build_with_transport(
        self,
        transport: Arc<dyn BrowserCommandBridge>,
    ) -> Result<WebCli, WebCliError> {
        let config = Arc::new(self.into_config());
        let slots = SiteSlotScheduler::with_default_ttl();
        WebCli::build_internal(config, None, transport, slots)
    }
}

impl WebCli {
    pub fn builder() -> WebCliBuilder {
        WebCliBuilder::new()
    }

    fn build_internal(
        config: Arc<WebCliConfig>,
        adaptive_transport: Option<AdaptiveTransport>,
        bridge: Arc<dyn BrowserCommandBridge>,
        site_slots: Arc<SiteSlotScheduler>,
    ) -> Result<Self, WebCliError> {
        let embedded = EmbeddedBundle::load();
        let synced_dir = sync::load_active_synced_dir(
            &config.upstream_cache_dir,
            &embedded.meta().version,
            embedded.bundle_sha256(),
        );

        let base_snapshot = Arc::new(CatalogSnapshot::build(
            &config,
            embedded,
            synced_dir.clone(),
            Vec::new(),
        )?);
        let pool = Arc::new(JsRuntimePool::new(
            Arc::clone(&config),
            Arc::clone(&base_snapshot),
            Arc::clone(&bridge),
        )?);

        let final_snapshot = if let Some(ref ext_dir) = config.external_adapters_dir {
            let ext_entries =
                discover_external_entries_blocking(ext_dir, &pool, Arc::clone(&base_snapshot))?;
            let snap = Arc::new(CatalogSnapshot::build(
                &config,
                embedded,
                synced_dir,
                ext_entries,
            )?);
            pool.reload(Arc::clone(&snap));
            snap
        } else {
            base_snapshot
        };

        let initial_profile = config.profile.clone();
        Ok(Self {
            inner: Arc::new(WebCliInner {
                config,
                snapshot: RwLock::new(final_snapshot),
                pool,
                bridge,
                adaptive_transport,
                site_slots,
                local_pending_runs: Arc::new(Mutex::new(HashSet::new())),
                profile_override: RwLock::new(initial_profile),
            }),
        })
    }

    fn current_snapshot(&self) -> Arc<CatalogSnapshot> {
        Arc::clone(&self.inner.snapshot.read().unwrap())
    }

    // ── Layer 1: Unified Read-Only Social Facade ─────────────────────────────

    pub async fn search(&self, query: SearchQuery) -> Result<SearchResult, WebCliError> {
        facade::search(self, query).await
    }

    pub async fn read(&self, target: ReadTarget) -> Result<ContentDetail, WebCliError> {
        facade::read(self, target).await
    }

    pub async fn comments(&self, query: CommentsQuery) -> Result<CommentsResult, WebCliError> {
        facade::comments(self, query).await
    }

    // ── Layer 2: Discovery, Generic Adapter Execution, Auth & Lifecycle ──────

    pub fn sites(&self) -> Vec<SiteSummary> {
        self.current_snapshot().sites_summary()
    }

    pub fn site(&self, site: &str) -> Option<SiteCapabilities> {
        self.current_snapshot().site_capabilities(site)
    }

    pub fn command(&self, site: &str, name: &str) -> Option<CommandSpec> {
        self.current_snapshot().resolve_command(site, name).cloned()
    }

    pub fn search_commands(&self, query: &str) -> Vec<CommandSpec> {
        self.current_snapshot().search_commands(query)
    }

    pub async fn call(
        &self,
        site: &str,
        command: &str,
        args: Value,
    ) -> Result<CallResult, WebCliError> {
        self.call_with_options(CallRequest::new(site, command, args))
            .await
    }

    pub async fn call_with_options(&self, req: CallRequest) -> Result<CallResult, WebCliError> {
        let snapshot = self.current_snapshot();
        let spec = snapshot
            .resolve_command(&req.site, &req.command)
            .ok_or_else(|| {
                WebCliError::Argument(format!(
                    "unknown command '{}/{}'",
                    req.site, req.command
                ))
            })?
            .clone();

        if self.inner.config.access_policy == AccessPolicy::ReadOnly
            && spec.access == CommandAccess::Write
        {
            return Err(WebCliError::WriteDisabled {
                site: spec.site,
                command: spec.name,
            });
        }

        let args_map = coerce_and_validate_args(&spec, req.args)?;

        // Timeout precedence: req.timeout > (kwargs["timeout"] + 30s if declared) > config.command_timeout
        let timeout = resolve_effective_timeout(
            &spec,
            &args_map,
            req.timeout,
            self.inner.config.command_timeout,
        );

        let effective_profile = req.profile.or_else(|| self.profile());
        let window_mode = req.window_mode.unwrap_or(self.inner.config.window_mode);
        let needs_browser = spec_needs_browser(&spec);

        // Budget connect_timeout strictly BEFORE starting JS worker command_timeout
        // (skip 45s L2 ensure_ready under DitingWithExtensionFallback; L1/L2 budgets run inside tier fallback).
        if needs_browser
            && self.inner.config.bridge_mode != BridgeMode::DitingWithExtensionFallback
        {
            if let Some(ref transport) = self.inner.adaptive_transport {
                transport
                    .ensure_ready(effective_profile.as_ref(), self.inner.config.connect_timeout)
                    .await?;
            }
        }

        // Acquire SiteSlot BEFORE borrowing a JS worker when browser is needed (unless Ephemeral or DirectCdp)
        let is_ephemeral = req.site_session == Some(SiteSessionMode::Ephemeral);
        let is_direct_cdp = matches!(self.inner.config.bridge_mode, BridgeMode::DirectCdp(_));
        let slot_policy = if needs_browser && !is_ephemeral && !is_direct_cdp {
            self.inner
                .config
                .site_slots
                .get(&spec.site)
                .or_else(|| {
                    self.inner
                        .config
                        .site_slots
                        .get(&spec.site.to_ascii_lowercase())
                })
                .cloned()
        } else {
            None
        };

        let (run_id, session_override, is_pooled_slot, slot_cleanup) =
            if let Some(policy) = slot_policy {
                let wait_budget = Duration::from_millis(SLOT_WAIT_DEFAULT_MS).max(timeout);
                if self.inner.adaptive_transport.is_some()
                    && matches!(
                        self.inner.config.bridge_mode,
                        BridgeMode::Auto | BridgeMode::EmbeddedOnly | BridgeMode::ExternalOnly
                    )
                {
                    // Real bridge (EmbeddedBridge or External Daemon): acquire via `slot-acquire`
                    // so the daemon resolves the actual connected Chrome Extension contextId.
                    let run_id = generate_run_id();
                    let mut payload = json!({
                        "site": spec.site,
                        "runId": run_id,
                        "poolSize": policy.pool_size,
                        "minIntervalMs": policy.min_interval_ms,
                        "maxIntervalMs": policy.max_interval_ms,
                        "waitMs": wait_budget.as_millis() as u64,
                    });
                    if let Some(obj) = payload.as_object_mut() {
                        match effective_profile.as_ref() {
                            Some(ProfileSelection::Required(c)) => {
                                obj.insert("contextId".to_string(), Value::String(c.clone()));
                            }
                            Some(ProfileSelection::Preferred(c)) => {
                                obj.insert(
                                    "preferredContextId".to_string(),
                                    Value::String(c.clone()),
                                );
                            }
                            None => {}
                        }
                    }
                    let resp = self
                        .inner
                        .bridge
                        .send_command(BridgeCommandRequest {
                            action: "slot-acquire".to_string(),
                            payload,
                            timeout_ms: Some(wait_budget.as_millis() as u64),
                        })
                        .await?;
                    let session = resp
                        .data
                        .get("session")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| slot_session_name(&spec.site, 0));
                    let cleanup = SlotCleanup::Bridge {
                        run_id: run_id.clone(),
                        session: session.clone(),
                    };
                    (Some(run_id), Some(session), true, Some(cleanup))
                } else {
                    // Offline injected build_with_transport mode: local SiteSlotScheduler with real pending-work tracking.
                    let context_id = match effective_profile.as_ref() {
                        Some(ProfileSelection::Required(c) | ProfileSelection::Preferred(c)) => {
                            c.as_str()
                        }
                        None => DEFAULT_CONTEXT_ID,
                    };
                    let pending = Arc::clone(&self.inner.local_pending_runs);
                    let grant = self
                        .inner
                        .site_slots
                        .acquire_with_pending(
                            context_id,
                            &spec.site,
                            &policy,
                            wait_budget,
                            &move |rid| pending.lock().unwrap().contains(rid),
                        )
                        .await?;
                    let run_id = grant.guard.run_id().to_string();
                    let session = grant.session;
                    let cleanup = SlotCleanup::Local {
                        guard: grant.guard,
                        pending_runs: Arc::clone(&self.inner.local_pending_runs),
                        session: session.clone(),
                        is_write: spec.access == CommandAccess::Write,
                    };
                    (Some(run_id), Some(session), true, Some(cleanup))
                }
            } else {
                (None, None, false, None)
            };

        let access = spec.access;
        let exec_req = ExecRequest {
            site: spec.site,
            command: spec.name,
            args: args_map,
            mode: ExecMode::Normal,
            timeout,
            window_mode,
            site_session: req.site_session,
            profile: effective_profile,
            keep_tab: req.keep_tab,
            run_id,
            session_override,
            is_pooled_slot,
            capture_article_in_memory: req.capture_article_in_memory,
            snapshot: Some(snapshot),
        };

        self.execute_with_tier_fallback(exec_req, slot_cleanup, access, needs_browser)
            .await
    }

    async fn execute_with_tier_fallback(
        &self,
        req: ExecRequest,
        slot_cleanup: Option<SlotCleanup>,
        access: CommandAccess,
        needs_browser: bool,
    ) -> Result<CallResult, WebCliError> {
        let Some(ref transport) = self.inner.adaptive_transport else {
            return self
                .inner
                .pool
                .execute_command_with_cleanup(req, slot_cleanup)
                .await;
        };
        if self.inner.config.bridge_mode != BridgeMode::DitingWithExtensionFallback
            || !needs_browser
        {
            return self
                .inner
                .pool
                .execute_command_with_cleanup(req, slot_cleanup)
                .await;
        }

        let snapshot = req
            .snapshot
            .clone()
            .unwrap_or_else(|| self.current_snapshot());
        let domains = domains_for_site(&snapshot, &req.site);
        let l1_budget = self
            .inner
            .config
            .connect_timeout
            .min(Duration::from_secs(10));
        let l2_budget = self
            .inner
            .config
            .connect_timeout
            .min(Duration::from_secs(3));
        let mut slot_guard = FallbackSlotGuard::new(slot_cleanup);
        slot_guard.mark_started();
        let is_required_profile = matches!(req.profile, Some(ProfileSelection::Required(_)));

        // 1. L1 Attempt (diting browser-level CDP), bypassed when caller pins a Required profile.
        let mut l1_err: WebCliError;
        let mut l1_healthy = false;
        let mut auth_false_res: Option<CallResult> = None;
        if is_required_profile {
            l1_err = WebCliError::BrowserConnect {
                kind: BrowserConnectKind::ProfileRequired,
                message: "Explicit Required profile routed directly to L2 Chrome Extension."
                    .to_string(),
                hint: None,
            };
        } else {
            match transport.ensure_l1_ready_for_site(Some(&req.site), l1_budget).await {
                Ok(()) => {
                    l1_healthy = true;

                    // Seed missing cookies for target domains strictly BEFORE acquiring L1 read guard.
                    let seeded_cdp_vals = if !domains.is_empty()
                        && !transport
                            .diting_manager()
                            .cookie_store()
                            .has_cookies_for_domains(&domains)
                    {
                        let seeded = if transport
                            .is_extension_connected_fast_for_profile(req.profile.as_ref())
                            .await
                        {
                            transport
                                .fetch_extension_cookies_for_profile(
                                    req.profile.as_ref(),
                                    &domains,
                                    Duration::from_secs(3),
                                )
                                .await
                                .ok()
                        } else if let Some((bin, _)) = transport.diting_manager().resolved_binary()
                        {
                            transport
                                .cookie_importer()
                                .import_chrome_cookies(&bin, &domains)
                                .await
                                .ok()
                        } else {
                            None
                        };
                        match seeded {
                            Some(ref cookies) if !cookies.is_empty() => {
                                let _ = transport
                                    .diting_manager()
                                    .cookie_store()
                                    .merge_and_save_0600(cookies);
                                CookieStore::to_cdp_values(cookies)
                            }
                            _ => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };

                    // Single read guard per L1 attempt; NO re-entrant read/write lock calls inside.
                    let l1_outcome = {
                        let guard = transport.diting_manager().acquire_read_guard().await;
                        if let Some(ref sc) = *guard {
                            if !seeded_cdp_vals.is_empty() {
                                let _ = sc
                                    .cdp
                                    .set_browser_cookies(&seeded_cdp_vals, Duration::from_secs(3))
                                    .await;
                            }
                            let sidecar_gen = sc.generation;
                            let sidecar_cdp = Arc::clone(&sc.cdp);
                            let l1_bridge = transport.l1_bridge_for_cdp(Arc::clone(&sc.cdp));
                            let res = self
                                .inner
                                .pool
                                .execute_command_with_override(
                                    req.clone(),
                                    None,
                                    Some(Arc::clone(&l1_bridge)),
                                )
                                .await;
                            Some((res, l1_bridge, sidecar_gen, sidecar_cdp))
                        } else {
                            None
                        }
                        // `guard` dropped here strictly before any retry, backfill, or L2 call.
                    };

                    match l1_outcome {
                        Some((Ok(res), l1_bridge, _, _)) => {
                            if is_auth_false_result(&req, &res) {
                                auth_false_res = Some(res);
                                l1_err = WebCliError::AuthRequired {
                                    domain: domains
                                        .first()
                                        .cloned()
                                        .unwrap_or_else(|| req.site.clone()),
                                    message: "L1 auth check reported logged_in=false".to_string(),
                                    recovery: None,
                                };
                            } else {
                                slot_guard.release_known(&l1_bridge).await;
                                return Ok(res);
                            }
                        }
                        Some((Err(err), l1_bridge, sidecar_gen, sidecar_cdp)) => {
                            let unresponsive = sidecar_cdp.is_unhealthy()
                                || !sidecar_cdp.is_alive()
                                || is_l1_unresponsive_error(&err);

                            // NEVER retry or fallback on Write + UnknownOutcome, but still
                            // recover a wedged diting sidecar so subsequent commands stay healthy.
                            if access == CommandAccess::Write && err.is_outcome_unknown() {
                                if unresponsive {
                                    let _ = transport
                                        .diting_manager()
                                        .recover_unresponsive(
                                            sidecar_gen,
                                            Some(&req.site),
                                            l1_budget,
                                            &err.to_string(),
                                        )
                                        .await;
                                }
                                slot_guard.retain_until_ttl();
                                return Err(err);
                            }

                            if unresponsive && access == CommandAccess::Read {
                                match transport
                                    .diting_manager()
                                    .recover_unresponsive(
                                        sidecar_gen,
                                        Some(&req.site),
                                        l1_budget,
                                        &err.to_string(),
                                    )
                                    .await
                                {
                                    Ok(_) => {
                                        let retry_outcome = {
                                            let guard = transport
                                                .diting_manager()
                                                .acquire_read_guard()
                                                .await;
                                            if let Some(ref sc) = *guard {
                                                let retry_cdp = Arc::clone(&sc.cdp);
                                                let retry_bridge = transport
                                                    .l1_bridge_for_cdp(Arc::clone(&sc.cdp));
                                                let res = self
                                                    .inner
                                                    .pool
                                                    .execute_command_with_override(
                                                        req.clone(),
                                                        None,
                                                        Some(Arc::clone(&retry_bridge)),
                                                    )
                                                    .await;
                                                Some((res, retry_bridge, retry_cdp))
                                            } else {
                                                None
                                            }
                                        };
                                        match retry_outcome {
                                            Some((Ok(res), retry_bridge, _)) => {
                                                if is_auth_false_result(&req, &res) {
                                                    auth_false_res = Some(res);
                                                    l1_err = WebCliError::AuthRequired {
                                                        domain: domains
                                                            .first()
                                                            .cloned()
                                                            .unwrap_or_else(|| req.site.clone()),
                                                        message:
                                                            "L1 auth check reported logged_in=false"
                                                                .to_string(),
                                                        recovery: None,
                                                    };
                                                } else {
                                                    slot_guard.release_known(&retry_bridge).await;
                                                    return Ok(res);
                                                }
                                            }
                                            Some((Err(err2), retry_bridge, retry_cdp)) => {
                                                let retry_unresponsive = retry_cdp.is_unhealthy()
                                                    || !retry_cdp.is_alive()
                                                    || is_l1_unresponsive_error(&err2);
                                                if retry_unresponsive {
                                                    retry_cdp.mark_unhealthy();
                                                    l1_err = err2;
                                                } else if !is_tier_fallback_eligible(&err2) {
                                                    slot_guard.release_known(&retry_bridge).await;
                                                    return Err(err2);
                                                } else {
                                                    l1_err = err2;
                                                }
                                            }
                                            None => {
                                                l1_healthy = false;
                                                l1_err = err;
                                            }
                                        }
                                    }
                                    Err(restart_err) => {
                                        l1_healthy = false;
                                        l1_err = restart_err;
                                    }
                                }
                            } else {
                                if unresponsive {
                                    let _ = transport
                                        .diting_manager()
                                        .recover_unresponsive(
                                            sidecar_gen,
                                            Some(&req.site),
                                            l1_budget,
                                            &err.to_string(),
                                        )
                                        .await;
                                }
                                if !is_tier_fallback_eligible(&err) {
                                    slot_guard.release_known(&l1_bridge).await;
                                    return Err(err);
                                }
                                l1_err = err;
                            }
                        }
                        None => {
                            l1_healthy = false;
                            l1_err = WebCliError::BrowserConnect {
                                kind: BrowserConnectKind::DaemonUnavailable,
                                message: "Diting sidecar disappeared before L1 dispatch"
                                    .to_string(),
                                hint: None,
                            };
                        }
                    }
                }
                Err(err) => {
                    l1_err = err;
                }
            }
        }

        // 2. Channel 2 offline cookie refresh shortcut (read guard already dropped)
        if l1_healthy
            && matches!(
                l1_err,
                WebCliError::AuthRequired { .. } | WebCliError::LoginWall { .. }
            )
            && !domains.is_empty()
            && !transport
                .is_extension_connected_fast_for_profile(req.profile.as_ref())
                .await
        {
            if let Some((bin, _)) = transport.diting_manager().resolved_binary() {
                if let Ok(cookies) = transport
                    .cookie_importer()
                    .import_chrome_cookies(&bin, &domains)
                    .await
                {
                    if !cookies.is_empty() {
                        let _ = transport
                            .diting_manager()
                            .cookie_store()
                            .merge_and_save_0600(&cookies);
                        let cdp_vals = CookieStore::to_cdp_values(&cookies);
                        let retry_outcome = {
                            let guard = transport.diting_manager().acquire_read_guard().await;
                            if let Some(ref sc) = *guard {
                                if !cdp_vals.is_empty() {
                                    let _ = sc
                                        .cdp
                                        .set_browser_cookies(&cdp_vals, Duration::from_secs(3))
                                        .await;
                                }
                                let l1_bridge =
                                    transport.l1_bridge_for_cdp(Arc::clone(&sc.cdp));
                                let res = self
                                    .inner
                                    .pool
                                    .execute_command_with_override(
                                        req.clone(),
                                        None,
                                        Some(Arc::clone(&l1_bridge)),
                                    )
                                    .await;
                                Some((res, l1_bridge))
                            } else {
                                None
                            }
                        };
                        match retry_outcome {
                            Some((Ok(res), l1_bridge)) => {
                                if is_auth_false_result(&req, &res) {
                                    auth_false_res = Some(res);
                                } else {
                                    slot_guard.release_known(&l1_bridge).await;
                                    return Ok(res);
                                }
                            }
                            Some((Err(err), l1_bridge)) => {
                                if access == CommandAccess::Write && err.is_outcome_unknown() {
                                    slot_guard.retain_until_ttl();
                                    return Err(err);
                                }
                                if !is_tier_fallback_eligible(&err) {
                                    slot_guard.release_known(&l1_bridge).await;
                                    return Err(err);
                                }
                                l1_err = err;
                            }
                            None => {}
                        }
                    }
                }
            }
        }

        // 3. L2 Chrome Extension 19825 fallback (read guard already dropped)
        match transport
            .ensure_l2_ready(req.profile.as_ref(), l2_budget)
            .await
        {
            Ok(()) => {
                let l2_bridge = transport.l2_bridge();
                let mut l2_req = req;
                let profile_for_backfill = l2_req.profile.clone();
                l2_req.run_id = None;
                l2_req.session_override = None;
                l2_req.is_pooled_slot = false;
                let res = self
                    .inner
                    .pool
                    .execute_command_with_override(l2_req, None, Some(Arc::clone(&l2_bridge)))
                    .await;
                let outcome_unknown = res.as_ref().err().is_some_and(|e| e.is_outcome_unknown());
                if outcome_unknown {
                    slot_guard.retain_until_ttl();
                } else {
                    slot_guard.release_known(&l2_bridge).await;
                }
                if let Ok(ref ok_res) = res {
                    let l2_logged_out =
                        crate::auth::extract_logged_in(&ok_res.data) == Some(false);
                    if auth_false_res.is_some() && l2_logged_out {
                        return Ok(auth_false_res.unwrap());
                    }
                    if !domains.is_empty()
                        && !matches!(profile_for_backfill, Some(ProfileSelection::Required(_)))
                    {
                        self.backfill_cookies_from_l2_to_l1(
                            transport,
                            profile_for_backfill.as_ref(),
                            &domains,
                        )
                        .await;
                    }
                }
                res
            }
            Err(l2_err) => {
                let noop: Arc<dyn BrowserCommandBridge> = Arc::new(NoopCleanupBridge);
                slot_guard.release_known(&noop).await;
                if matches!(
                    l2_err,
                    WebCliError::BrowserConnect {
                        kind: BrowserConnectKind::ExtensionNotConnected,
                        ..
                    }
                ) {
                    maybe_open_extension_store_if_uninstalled(
                        self.inner.config.open_extension_store_on_missing,
                    );
                }
                if let Some(orig) = auth_false_res {
                    Ok(orig)
                } else if matches!(l1_err, WebCliError::BrowserConnect { .. }) {
                    Err(l2_err)
                } else {
                    Err(annotate_offline_l2_hint(l1_err))
                }
            }
        }
    }

    async fn backfill_cookies_from_l2_to_l1(
        &self,
        transport: &AdaptiveTransport,
        profile: Option<&ProfileSelection>,
        domains: &[String],
    ) {
        if matches!(profile, Some(ProfileSelection::Required(_))) {
            return;
        }
        let Ok(cookies) = transport
            .fetch_extension_cookies_for_profile(profile, domains, Duration::from_secs(3))
            .await
        else {
            return;
        };
        if cookies.is_empty() {
            return;
        }
        let _ = transport
            .diting_manager()
            .cookie_store()
            .merge_and_save_0600(&cookies);
        // Inject only the newly fetched cookies so fresh cookies rotated by other sites in L1 stay intact.
        let cdp_vals = CookieStore::to_cdp_values(&cookies);
        if cdp_vals.is_empty() {
            return;
        }
        let guard = transport.diting_manager().acquire_read_guard().await;
        if let Some(ref sc) = *guard {
            let _ = sc
                .cdp
                .set_browser_cookies(&cdp_vals, Duration::from_secs(3))
                .await;
        }
    }

    pub async fn auth_status(
        &self,
        mut opts: AuthStatusOptions,
    ) -> Result<Vec<AuthStatusRow>, WebCliError> {
        // Under L1 diting, serialize default multi-site auth checks so heavy SPAs do not
        // compete inside one V8 process or race on site-switch sidecar restarts.
        if opts.concurrency.is_none()
            && self.inner.config.bridge_mode == BridgeMode::DitingWithExtensionFallback
        {
            opts.concurrency = Some(1);
        }
        let snapshot = self.current_snapshot();
        auth::check_auth_status(self, &snapshot, opts).await
    }

    pub async fn auth_refresh(
        &self,
        opts: AuthRefreshOptions,
    ) -> Result<Vec<AuthRefreshRow>, WebCliError> {
        let snapshot = self.current_snapshot();
        auth::refresh_auth(self, &snapshot, &self.inner.config.state_dir, opts).await
    }

    pub async fn auth_login(
        &self,
        site: &str,
        opts: AuthLoginOptions,
    ) -> Result<AuthLoginResult, WebCliError> {
        let snapshot = self.current_snapshot();

        // When L2 Chrome Extension is offline under DitingWithExtensionFallback, first try
        // exporting fresh cookies from Chrome (Channel 2) and verifying identity on L1 diting.
        if let Some(ref transport) = self.inner.adaptive_transport {
            let effective_profile = opts.profile.clone().or_else(|| self.profile());
            if self.inner.config.bridge_mode == BridgeMode::DitingWithExtensionFallback
                && !matches!(effective_profile, Some(ProfileSelection::Required(_)))
                && !transport
                    .is_extension_connected_fast_for_profile(effective_profile.as_ref())
                    .await
            {
                let site_lc = site.trim().to_ascii_lowercase();
                let domains = domains_for_site(&snapshot, &site_lc);
                if !domains.is_empty() {
                    if let Some((bin, _)) = transport.diting_manager().resolved_binary() {
                        if let Ok(cookies) = transport
                            .cookie_importer()
                            .import_chrome_cookies_force(&bin, &domains)
                            .await
                        {
                            if !cookies.is_empty() {
                                let _ = transport
                                    .diting_manager()
                                    .cookie_store()
                                    .merge_and_save_0600(&cookies);
                                let l1_budget = self
                                    .inner
                                    .config
                                    .connect_timeout
                                    .min(Duration::from_secs(10));
                                if transport
                                    .ensure_l1_ready_for_site(Some(&site_lc), l1_budget)
                                    .await
                                    .is_ok()
                                {
                                    let cdp_vals = CookieStore::to_cdp_values(&cookies);
                                    let verify_timeout = opts
                                        .timeout
                                        .unwrap_or_else(|| Duration::from_secs(30))
                                        .min(Duration::from_secs(30));
                                    let mut verify_args = serde_json::Map::new();
                                    verify_args.insert(
                                        "timeout".to_string(),
                                        Value::from(verify_timeout.as_secs().max(1)),
                                    );
                                    let verify_req = ExecRequest {
                                        site: site_lc.clone(),
                                        command: "whoami".to_string(),
                                        args: verify_args,
                                        mode: ExecMode::Normal,
                                        timeout: verify_timeout,
                                        window_mode: WindowMode::Background,
                                        site_session: Some(SiteSessionMode::Ephemeral),
                                        profile: effective_profile,
                                        keep_tab: false,
                                        run_id: None,
                                        session_override: None,
                                        is_pooled_slot: false,
                                        capture_article_in_memory: false,
                                        snapshot: Some(Arc::clone(&snapshot)),
                                    };
                                    let verify_res = {
                                        let guard =
                                            transport.diting_manager().acquire_read_guard().await;
                                        if let Some(ref sc) = *guard {
                                            if !cdp_vals.is_empty() {
                                                let _ = sc
                                                    .cdp
                                                    .set_browser_cookies(
                                                        &cdp_vals,
                                                        Duration::from_secs(3),
                                                    )
                                                    .await;
                                            }
                                            let l1_bridge =
                                                transport.l1_bridge_for_cdp(Arc::clone(&sc.cdp));
                                            Some(
                                                self.inner
                                                    .pool
                                                    .execute_command_with_override(
                                                        verify_req,
                                                        None,
                                                        Some(l1_bridge),
                                                    )
                                                    .await,
                                            )
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some(Ok(res)) = verify_res {
                                        if auth::extract_logged_in(&res.data) != Some(false) {
                                            let identity = auth::extract_identity(&res.data);
                                            return Ok(AuthLoginResult {
                                                site: site_lc,
                                                logged_in: true,
                                                status: "logged_in".to_string(),
                                                identity,
                                                data: res.data,
                                                elapsed_ms: res.elapsed_ms,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        auth::run_auth_login(self, &snapshot, site, opts).await
    }

    pub async fn profiles(&self) -> Result<Vec<BrowserProfileInfo>, WebCliError> {
        match &self.inner.adaptive_transport {
            Some(transport) => transport.profiles().await,
            None => Ok(Vec::new()),
        }
    }

    pub fn profile(&self) -> Option<ProfileSelection> {
        self.inner.profile_override.read().unwrap().clone()
    }

    pub fn set_profile(&self, profile: Option<ProfileSelection>) {
        *self.inner.profile_override.write().unwrap() = profile.clone();
        if let Some(ref transport) = self.inner.adaptive_transport {
            transport.set_profile(profile);
        }
    }

    pub async fn bridge_status(&self) -> Result<BridgeStatus, WebCliError> {
        match &self.inner.adaptive_transport {
            Some(transport) => transport.bridge_status().await,
            None => Ok(BridgeStatus {
                mode: "custom".to_string(),
                connected: true,
                port: self.inner.config.bridge_port,
                ..Default::default()
            }),
        }
    }

    /// Ensures the L1 `diting` sidecar is running under `DitingWithExtensionFallback`.
    pub async fn ensure_diting_running(&self) -> Result<(), WebCliError> {
        if let Some(ref transport) = self.inner.adaptive_transport {
            if matches!(
                self.inner.config.bridge_mode,
                BridgeMode::DitingWithExtensionFallback
            ) {
                transport
                    .diting_manager()
                    .ensure_running(self.inner.config.connect_timeout)
                    .await?;
            }
        }
        Ok(())
    }

    /// Gracefully restarts the managed L1 `diting` sidecar under `DitingWithExtensionFallback`.
    pub async fn restart_diting(&self, reason: &str) -> Result<(), WebCliError> {
        if let Some(ref transport) = self.inner.adaptive_transport {
            if matches!(
                self.inner.config.bridge_mode,
                BridgeMode::DitingWithExtensionFallback
            ) {
                transport
                    .restart_l1(reason, self.inner.config.connect_timeout)
                    .await?;
            }
        }
        Ok(())
    }

    pub fn set_diting_auto_update(&self, enabled: bool) {
        if let Some(ref transport) = self.inner.adaptive_transport {
            transport.diting_manager().set_auto_update(enabled);
        }
    }

    pub fn diting_auto_update(&self) -> bool {
        self.inner
            .adaptive_transport
            .as_ref()
            .is_some_and(|t| t.diting_manager().auto_update())
    }

    pub async fn check_diting_update(&self, apply: bool) -> Result<DitingUpdateReport, WebCliError> {
        match &self.inner.adaptive_transport {
            Some(transport) => transport.diting_manager().check_update(apply).await,
            None => Ok(DitingUpdateReport {
                current_version: None,
                latest_version: None,
                update_available: false,
                applied: false,
                hot_swapped: false,
                message: "No managed diting sidecar configured".to_string(),
            }),
        }
    }

    pub fn shutdown_nonblocking(&self) {
        self.inner.pool.shutdown();
        if let Some(ref transport) = self.inner.adaptive_transport {
            transport.shutdown_nonblocking();
        }
    }

    pub async fn sync_upstream(&self) -> Result<SyncReport, WebCliError> {
        let embedded = EmbeddedBundle::load();
        let current = self.current_snapshot();
        let validator: Arc<dyn SyncValidator> = Arc::new(PoolSyncValidator {
            pool: Arc::clone(&self.inner.pool),
        });
        let report = sync::sync_upstream(
            &self.inner.config.upstream_cache_dir,
            &self.inner.config.upstream_source,
            &embedded.meta().version,
            embedded.bundle_sha256(),
            current,
            validator,
        )
        .await?;
        self.reload_adapters().await?;
        Ok(report)
    }

    pub async fn reload_adapters(&self) -> Result<CatalogStats, WebCliError> {
        let embedded = EmbeddedBundle::load();
        let synced_dir = sync::load_active_synced_dir(
            &self.inner.config.upstream_cache_dir,
            &embedded.meta().version,
            embedded.bundle_sha256(),
        );

        let base_snapshot = Arc::new(CatalogSnapshot::build(
            &self.inner.config,
            embedded,
            synced_dir.clone(),
            Vec::new(),
        )?);

        let final_snapshot = if let Some(ref ext_dir) = self.inner.config.external_adapters_dir {
            let ext_entries = discover_external_entries_async(
                ext_dir,
                &self.inner.pool,
                Arc::clone(&base_snapshot),
            )
            .await?;
            Arc::new(CatalogSnapshot::build(
                &self.inner.config,
                embedded,
                synced_dir,
                ext_entries,
            )?)
        } else {
            base_snapshot
        };

        let stats = final_snapshot.stats();
        *self.inner.snapshot.write().unwrap() = Arc::clone(&final_snapshot);
        self.inner.pool.reload(final_snapshot);
        Ok(stats)
    }

    pub async fn shutdown(&self) -> Result<(), WebCliError> {
        self.inner.pool.shutdown();
        if let Some(ref transport) = self.inner.adaptive_transport {
            transport.shutdown().await?;
        }
        Ok(())
    }

    // ── Layer 3: Compact LLM Meta-Tools ──────────────────────────────────────

    pub fn tool_schemas(&self) -> Vec<ToolDefinition> {
        tools::tool_schemas()
    }

    pub async fn dispatch_tool(&self, name: &str, arguments: Value) -> Result<Value, WebCliError> {
        tools::dispatch_tool(self, name, arguments).await
    }
}

impl FacadeCaller for WebCli {
    fn call_adapter(
        &self,
        req: CallRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>> {
        Box::pin(async move { self.call_with_options(req).await })
    }

    fn catalog(&self) -> Arc<CatalogSnapshot> {
        self.current_snapshot()
    }

    fn auth_status_summary(
        &self,
        sites: Option<Vec<String>>,
        quick: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Value, WebCliError>> + Send + '_>> {
        Box::pin(async move {
            let rows = self
                .auth_status(AuthStatusOptions {
                    sites,
                    mode: if quick {
                        AuthStatusMode::Quick
                    } else {
                        AuthStatusMode::Full
                    },
                    ..Default::default()
                })
                .await?;
            serde_json::to_value(rows).map_err(|e| WebCliError::Other(e.to_string()))
        })
    }
}

impl AuthRunner for WebCli {
    fn run_exec(
        &self,
        mut req: ExecRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>> {
        if req.profile.is_none() {
            req.profile = self.profile();
        }
        Box::pin(async move {
            self.execute_with_tier_fallback(req, None, CommandAccess::Read, true)
                .await
        })
    }

    fn run_transient(
        &self,
        mut req: ExecRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>> {
        if req.profile.is_none() {
            req.profile = self.profile();
        }
        Box::pin(async move {
            if let Some(ref transport) = self.inner.adaptive_transport {
                if self.inner.config.bridge_mode == BridgeMode::DitingWithExtensionFallback {
                    let l2_budget = self
                        .inner
                        .config
                        .connect_timeout
                        .min(Duration::from_secs(3));
                    if let Err(err) = transport
                        .ensure_l2_ready(req.profile.as_ref(), l2_budget)
                        .await
                    {
                        if matches!(
                            err,
                            WebCliError::BrowserConnect {
                                kind: BrowserConnectKind::ExtensionNotConnected,
                                ..
                            }
                        ) {
                            maybe_open_extension_store_if_uninstalled(
                                self.inner.config.open_extension_store_on_missing,
                            );
                        }
                        return Err(err);
                    }
                    let snapshot = req
                        .snapshot
                        .clone()
                        .unwrap_or_else(|| self.current_snapshot());
                    let domains = domains_for_site(&snapshot, &req.site);
                    let profile_for_backfill = req.profile.clone();
                    let res = self
                        .inner
                        .pool
                        .execute_transient_with_override(req, Some(transport.l2_bridge()))
                        .await?;
                    let logged_in = crate::auth::extract_logged_in(&res.data).unwrap_or(true);
                    if logged_in
                        && !domains.is_empty()
                        && !matches!(profile_for_backfill, Some(ProfileSelection::Required(_)))
                    {
                        self.backfill_cookies_from_l2_to_l1(
                            transport,
                            profile_for_backfill.as_ref(),
                            &domains,
                        )
                        .await;
                    }
                    return Ok(res);
                }
            }
            self.inner.pool.execute_transient(req).await
        })
    }
}

struct FallbackSlotGuard(Option<SlotCleanup>);

impl FallbackSlotGuard {
    fn new(cleanup: Option<SlotCleanup>) -> Self {
        Self(cleanup)
    }

    fn mark_started(&self) {
        if let Some(ref c) = self.0 {
            c.mark_started();
        }
    }

    async fn release_known(&mut self, bridge: &Arc<dyn BrowserCommandBridge>) {
        if let Some(c) = self.0.take() {
            c.release_known(bridge).await;
        }
    }

    fn retain_until_ttl(&mut self) {
        if let Some(c) = self.0.take() {
            c.retain_until_ttl();
        }
    }
}

impl Drop for FallbackSlotGuard {
    fn drop(&mut self) {
        // If caller future is dropped mid-flight, retain the slot until TTL rather than releasing early.
        if let Some(c) = self.0.take() {
            c.retain_until_ttl();
        }
    }
}

struct NoopCleanupBridge;

impl BrowserCommandBridge for NoopCleanupBridge {
    fn send_command(
        &self,
        _req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        Box::pin(async move {
            Ok(BridgeCommandResponse {
                data: Value::Null,
                page: None,
            })
        })
    }
}

fn is_auth_false_result(req: &ExecRequest, res: &CallResult) -> bool {
    (req.mode == ExecMode::AuthQuickCheck || req.command == "whoami")
        && crate::auth::extract_logged_in(&res.data) == Some(false)
}

/// Returns `true` for explicit WAF / anti-bot / CAPTCHA signals (excluding generic 403/429).
pub fn is_waf_or_captcha_error(err: &WebCliError) -> bool {
    let text = match err {
        WebCliError::LoginWall { body_preview, .. } => body_preview.to_ascii_lowercase(),
        WebCliError::CommandExecution { code, message, hint } => {
            format!("{} {} {}", code, message, hint.as_deref().unwrap_or("")).to_ascii_lowercase()
        }
        WebCliError::AuthRequired { message, .. } => message.to_ascii_lowercase(),
        WebCliError::Other(m) => m.to_ascii_lowercase(),
        _ => return false,
    };
    const MARKERS: &[&str] = &[
        "captcha",
        "turnstile",
        "cf-challenge",
        "cloudflare",
        "perimeterx",
        "datadome",
        "akamai",
        "verify you are human",
        "anti-bot",
        "challenge_detected",
        "risk_control",
    ];
    MARKERS.iter().any(|m| text.contains(m))
}

fn is_l1_unresponsive_error(err: &WebCliError) -> bool {
    match err {
        WebCliError::Timeout { .. } => true,
        WebCliError::UnknownOutcome { code, .. } => {
            matches!(code.as_str(), "cdp_timeout" | "detached_mid_command")
        }
        WebCliError::CommandExecution { code, message, .. } => {
            code == "cdp_error" && crate::browser::cdp::is_cdp_unresponsive_message(message)
        }
        WebCliError::BrowserConnect {
            kind: BrowserConnectKind::ProfileDisconnected | BrowserConnectKind::DaemonUnavailable,
            ..
        } => true,
        _ => false,
    }
}

fn is_tier_fallback_eligible(err: &WebCliError) -> bool {
    if matches!(
        err,
        WebCliError::Argument(_)
            | WebCliError::WriteDisabled { .. }
            | WebCliError::DiskAccessDenied { .. }
            | WebCliError::SessionBusy { .. }
            | WebCliError::EmptyResult { .. }
    ) {
        return false;
    }
    matches!(
        err,
        WebCliError::BrowserConnect { .. }
            | WebCliError::AuthRequired { .. }
            | WebCliError::LoginWall { .. }
            | WebCliError::UnsupportedCapability { .. }
    ) || matches!(
        err,
        WebCliError::CommandExecution { code, .. } if code == "unsupported_capability"
    ) || is_waf_or_captcha_error(err)
}

fn annotate_offline_l2_hint(err: WebCliError) -> WebCliError {
    let suffix = " (L2 Chrome Extension 19825 is offline for fallback)";
    match err {
        WebCliError::AuthRequired {
            domain,
            message,
            recovery,
        } => WebCliError::AuthRequired {
            domain,
            message: format!("{message}{suffix}"),
            recovery,
        },
        WebCliError::UnsupportedCapability {
            site,
            command,
            reason,
        } => WebCliError::UnsupportedCapability {
            site,
            command,
            reason: format!("{reason}{suffix}"),
        },
        WebCliError::CommandExecution {
            code,
            message,
            hint,
        } => WebCliError::CommandExecution {
            code,
            message,
            hint: Some(match hint {
                Some(h) => format!("{h}{suffix}"),
                None => "L2 Chrome Extension 19825 is offline for fallback".to_string(),
            }),
        },
        other => other,
    }
}

struct PoolSyncValidator {
    pool: Arc<JsRuntimePool>,
}

impl SyncValidator for PoolSyncValidator {
    fn validate_site_modules(
        &self,
        clis_dir: &Path,
        site: &str,
        rel_paths: &[String],
    ) -> Result<Vec<ManifestEntry>, String> {
        let discoverable: Vec<String> = rel_paths
            .iter()
            .filter(|rel| {
                let parts: Vec<&str> = rel.split('/').collect();
                parts.len() == 2 && is_discoverable_cli_js_file(parts[1])
            })
            .cloned()
            .collect();
        if discoverable.is_empty() {
            return Ok(Vec::new());
        }
        self.pool
            .validate_staged_site_isolated(clis_dir, site, &discoverable)
            .map_err(|e| e.to_string())
    }
}

fn spec_needs_browser(spec: &CommandSpec) -> bool {
    if !spec.browser {
        return false;
    }
    if matches!(spec.navigate_before, Some(NavigateBefore::Url(_))) {
        return true;
    }
    if let Some(ref steps) = spec.pipeline {
        if !steps.is_empty() {
            const BROWSER_ONLY_STEPS: &[&str] = &[
                "navigate", "click", "type", "fill", "wait", "press", "snapshot", "evaluate",
                "intercept", "tap",
            ];
            return steps.iter().any(|step| {
                step.as_object()
                    .map(|obj| obj.keys().any(|k| BROWSER_ONLY_STEPS.contains(&k.as_str())))
                    .unwrap_or(false)
            });
        }
    }
    true
}

fn resolve_effective_timeout(
    spec: &CommandSpec,
    args_map: &serde_json::Map<String, Value>,
    req_timeout: Option<Duration>,
    default_timeout: Duration,
) -> Duration {
    if let Some(t) = req_timeout {
        return t;
    }
    if spec.args.iter().any(|a| a.name == "timeout") {
        if let Some(secs) = args_map.get("timeout").and_then(|v| {
            v.as_u64().or_else(|| {
                v.as_f64()
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .map(|f| f.ceil() as u64)
            })
        }) {
            return Duration::from_secs(secs.saturating_add(30));
        }
    }
    default_timeout
}

fn is_discoverable_cli_js_file(file_name: &str) -> bool {
    file_name.ends_with(".js")
        && !file_name.ends_with(".d.js")
        && !file_name.ends_with(".test.js")
        && file_name != "index.js"
}

fn collect_external_candidates(ext_dir: &Path) -> Result<Vec<(String, String)>, WebCliError> {
    if !ext_dir.is_dir() {
        return Ok(Vec::new());
    }
    let scan_root: PathBuf = if ext_dir.join("clis").is_dir() {
        ext_dir.join("clis")
    } else {
        ext_dir.to_path_buf()
    };

    let mut targets = Vec::new();
    let mut site_dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&scan_root)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(site) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if site.starts_with('.') {
            continue;
        }
        site_dirs.push((site, path));
    }
    site_dirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (site, site_path) in site_dirs {
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&site_path)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = entry.file_name().to_str().map(String::from) else {
                continue;
            };
            if is_discoverable_cli_js_file(&file_name) {
                files.push((file_name, path));
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));

        for (file_name, file_path) in files {
            let src = fs::read_to_string(&file_path)?;
            if !looks_like_cli_module(&src) {
                continue;
            }
            targets.push((site.clone(), format!("{site}/{file_name}")));
        }
    }

    Ok(targets)
}

fn discover_external_entries_blocking(
    ext_dir: &Path,
    pool: &JsRuntimePool,
    base_snapshot: Arc<CatalogSnapshot>,
) -> Result<Vec<ManifestEntry>, WebCliError> {
    let manifest_path = ext_dir.join("cli-manifest.json");
    if manifest_path.is_file() {
        let bytes = fs::read(&manifest_path)?;
        return parse_manifest(&bytes);
    }

    let candidates = collect_external_candidates(ext_dir)?;
    let mut entries = Vec::new();
    for (site, rel) in candidates {
        let discovered = pool.discover_module_commands_in_snapshot_blocking(
            Arc::clone(&base_snapshot),
            Layer::External,
            &rel,
            &site,
        )?;
        entries.extend(discovered.into_iter().filter(|e| e.site == site));
    }
    Ok(entries)
}

async fn discover_external_entries_async(
    ext_dir: &Path,
    pool: &JsRuntimePool,
    base_snapshot: Arc<CatalogSnapshot>,
) -> Result<Vec<ManifestEntry>, WebCliError> {
    let manifest_path = ext_dir.join("cli-manifest.json");
    if manifest_path.is_file() {
        let bytes = fs::read(&manifest_path)?;
        return parse_manifest(&bytes);
    }

    let candidates = collect_external_candidates(ext_dir)?;
    let mut entries = Vec::new();
    for (site, rel) in candidates {
        let discovered = pool
            .discover_module_commands_in_snapshot(
                Arc::clone(&base_snapshot),
                Layer::External,
                &rel,
                &site,
            )
            .await?;
        entries.extend(discovered.into_iter().filter(|e| e.site == site));
    }
    Ok(entries)
}
