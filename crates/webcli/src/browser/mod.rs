//! Chrome Extension 19825 bridge, session leases, site slots, adaptive transport, and Direct CDP.

pub mod bridge;
pub mod cdp;
pub mod cookies;
pub mod diting;
pub mod diting_updater;
pub mod extension_prompt;
pub mod leases;
pub mod protocol;
pub mod slots;
pub mod transport;

pub use bridge::{EmbeddedBridge, LogEntry};
pub use cdp::DirectCdpTransport;
pub use cookies::{domains_for_site, CanonicalCookie, Channel2Importer, CookieStore};
pub use diting::{resolve_diting_binary, DitingManager, L1CdpBridge, RunningSidecar};
pub use diting_updater::{CurrentPointer, DitingUpdater, UpdateCheckOutcome, UpdateState};
pub use extension_prompt::{
    is_opencli_extension_installed, is_opencli_extension_installed_in,
    maybe_open_extension_store_if_uninstalled, OPENCLI_EXTENSION_ID, OPENCLI_EXTENSION_STORE_URL,
};
pub use leases::{
    build_session_busy_failure, is_session_lease_command, parse_pid_from_run_id, session_lease_key,
    LeaseTouchResult, SessionBusyFailure, SessionLeaseHolder, SessionLeaseRegistry,
    SessionLeaseSnapshot, SESSION_BUSY_CODE, SESSION_LEASE_TTL_MS,
};
pub use protocol::{
    generate_cmd_id, generate_run_id, is_daemon_version_compatible, is_pre_dispatch_error,
    now_epoch_ms, resolve_profile_route, supports_command_journal, BrowserProfileStatus,
    DaemonCommand, DaemonResult, DaemonStatus, ExtensionMessage, ProfileRouteErrorCode,
    ProfileRouteResult, COMMAND_RESULT_UNKNOWN_CODE, COMMAND_RESULT_UNKNOWN_HINT, DAEMON_HOST,
    DAEMON_VERSION, DEFAULT_CONTEXT_ID, DEFAULT_DAEMON_PORT, MAX_COMMAND_BODY_BYTES,
    MAX_WS_MESSAGE_BYTES, MIN_COMPATIBLE_DAEMON_VERSION, MIN_JOURNAL_EXTENSION_VERSION,
    PROFILE_DISCONNECTED_HINT,
};
pub use slots::{
    parse_slot_session, slot_pool_key, slot_session_name, SiteSlotGrant, SiteSlotGuard,
    SiteSlotScheduler, SlotAcquireError, SlotGrantInfo, SlotStatusEntry, MAX_SITE_SLOTS,
    SLOT_WAIT_DEFAULT_MS,
};
pub use transport::{check_fs_policy_for_command, AdaptiveTransport};
