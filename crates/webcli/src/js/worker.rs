use crate::browser::SiteSlotGuard;
use crate::catalog::manifest::{CommandAccess, ManifestEntry};
use crate::catalog::overlay::{CatalogSnapshot, Layer};
use crate::config::{
    AccessPolicy, BridgeCommandRequest, BrowserCommandBridge, CallResult, ExecRequest,
    ProfileSelection, SiteSessionMode, WebCliConfig, WindowMode,
};
use crate::error::WebCliError;
use crate::js::host_ops::{install_globals, InvocationContext, WorkerHostState};
use crate::js::resolver::{
    format_snapshot_module_key, format_staged_module_key, ModuleStore, WebCliLoader,
    WebCliResolver,
};
use crate::js::runner::{
    access_str, exec_mode_str, looks_like_cli_module, map_js_error_envelope,
    parse_manifest_entries_json, JsExecEnvelope, JS_RUNNER_MODULE_SRC,
};
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Module, Promise, Value};
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Notify};

static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

fn now_nanos() -> u64 {
    MONOTONIC_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}

fn recv_blocking<T: Send + 'static>(rx: oneshot::Receiver<T>) -> Option<T> {
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || rx.blocking_recv().ok())
            .join()
            .ok()
            .flatten()
    } else {
        rx.blocking_recv().ok()
    }
}

/// Slot/lease cleanup owned by the worker for a single command invocation.
/// Released ONLY when execution finishes with a known outcome (or is cancelled before starting);
/// retained until daemon/scheduler TTL on `UnknownOutcome` or mid-flight cancellation.
pub enum SlotCleanup {
    /// Slot acquired via active `BrowserCommandBridge` (`slot-acquire`).
    Bridge { run_id: String, session: String },
    /// Slot acquired in-process via local `SiteSlotScheduler` (offline `build_with_transport` only).
    Local {
        guard: SiteSlotGuard,
        pending_runs: Arc<Mutex<HashSet<String>>>,
        session: String,
        is_write: bool,
    },
}

impl SlotCleanup {
    pub(crate) fn mark_started(&self) {
        if let Self::Local {
            guard,
            pending_runs,
            ..
        } = self
        {
            pending_runs
                .lock()
                .unwrap()
                .insert(guard.run_id().to_string());
        }
    }

    pub(crate) async fn release_known(self, bridge: &Arc<dyn BrowserCommandBridge>) {
        match self {
            Self::Bridge { run_id, session } => {
                let _ = bridge
                    .send_command(BridgeCommandRequest {
                        action: "lease-release".to_string(),
                        payload: json!({
                            "runId": run_id,
                            "session": session,
                            "surface": "adapter",
                        }),
                        timeout_ms: Some(2_000),
                    })
                    .await;
            }
            Self::Local {
                guard,
                pending_runs,
                session,
                is_write,
            } => {
                let run_id = guard.run_id().to_string();
                pending_runs.lock().unwrap().remove(&run_id);
                guard.release();
                if is_write {
                    let _ = bridge
                        .send_command(BridgeCommandRequest {
                            action: "lease-release".to_string(),
                            payload: json!({
                                "runId": run_id,
                                "session": session,
                                "surface": "adapter",
                            }),
                            timeout_ms: Some(2_000),
                        })
                        .await;
                }
            }
        }
    }

    pub(crate) fn retain_until_ttl(self) {
        match self {
            Self::Bridge { .. } => {
                // Intentionally omit lease-release so daemon retains slot & write lease until TTL.
            }
            Self::Local {
                guard,
                pending_runs,
                ..
            } => {
                pending_runs.lock().unwrap().remove(guard.run_id());
                guard.on_work_settled();
                guard.retain_until_ttl();
            }
        }
    }
}

struct CancelHandle {
    cancelled: AtomicBool,
    worker_interrupt: Mutex<Option<Arc<AtomicBool>>>,
}

impl CancelHandle {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            worker_interrupt: Mutex::new(None),
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(ref flag) = *self.worker_interrupt.lock().unwrap() {
            flag.store(true, Ordering::Release);
        }
    }

    fn attach_worker_flag(&self, flag: Arc<AtomicBool>) -> bool {
        let mut guard = self.worker_interrupt.lock().unwrap();
        if self.cancelled.load(Ordering::Acquire) {
            flag.store(true, Ordering::Release);
            return true;
        }
        *guard = Some(flag);
        false
    }

    fn detach_worker_flag(&self) {
        *self.worker_interrupt.lock().unwrap() = None;
    }
}

struct CancelOnDrop {
    handle: Arc<CancelHandle>,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.handle.cancel();
        }
    }
}

enum ExecOutcome {
    CancelledBeforeStart,
    CancelledMidFlight,
    Completed(Result<CallResult, WebCliError>),
}

struct WorkerExecPayload {
    req: ExecRequest,
    snapshot: Arc<CatalogSnapshot>,
    module_path: String,
    layer: Layer,
    expected_access: CommandAccess,
    expected_browser: bool,
    invocation_id: u64,
    bridge_override: Option<Arc<dyn BrowserCommandBridge>>,
    cancel: Arc<CancelHandle>,
    slot_cleanup: Option<SlotCleanup>,
    reply: oneshot::Sender<Result<CallResult, WebCliError>>,
}

struct WorkerDiscoverPayload {
    snapshot: Arc<CatalogSnapshot>,
    layer: Layer,
    rel_path: String,
    site: String,
    reply: oneshot::Sender<Result<Vec<ManifestEntry>, WebCliError>>,
}

enum WorkerJob {
    Execute(Box<WorkerExecPayload>),
    Discover(WorkerDiscoverPayload),
}

struct JobQueue {
    jobs: Mutex<VecDeque<WorkerJob>>,
    notify: Notify,
    shutdown: AtomicBool,
}

impl JobQueue {
    fn new() -> Self {
        Self {
            jobs: Mutex::new(VecDeque::new()),
            notify: Notify::new(),
            shutdown: AtomicBool::new(false),
        }
    }

    fn push(&self, job: WorkerJob) -> Result<(), ()> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(());
        }
        self.jobs.lock().unwrap().push_back(job);
        self.notify.notify_one();
        Ok(())
    }

    async fn pop(&self) -> Option<WorkerJob> {
        loop {
            if let Some(job) = self.jobs.lock().unwrap().pop_front() {
                return Some(job);
            }
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            self.notify.notified().await;
        }
    }

    fn signal_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

/// Fixed OS-thread QuickJS-NG worker pool.
/// Each worker runs a single-threaded Tokio `LocalSet` + `AsyncRuntime` + `AsyncContext`
/// + dedicated `SyncExprSandbox`.
pub struct JsRuntimePool {
    config: Arc<WebCliConfig>,
    snapshot: Arc<RwLock<Arc<CatalogSnapshot>>>,
    bridge: Arc<dyn BrowserCommandBridge>,
    generation: Arc<AtomicU64>,
    next_invocation_id: Arc<AtomicU64>,
    next_stage_id: Arc<AtomicU64>,
    queue: Arc<JobQueue>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl JsRuntimePool {
    pub fn new(
        config: Arc<WebCliConfig>,
        snapshot: Arc<CatalogSnapshot>,
        bridge: Arc<dyn BrowserCommandBridge>,
    ) -> Result<Self, WebCliError> {
        let pool_size = config.js_pool_size.max(1);
        let shared_snapshot = Arc::new(RwLock::new(snapshot));
        let generation = Arc::new(AtomicU64::new(1));
        let queue = Arc::new(JobQueue::new());
        let mut handles = Vec::with_capacity(pool_size);

        for idx in 0..pool_size {
            let cfg = Arc::clone(&config);
            let snap_lock = Arc::clone(&shared_snapshot);
            let br = Arc::clone(&bridge);
            let gen_ref = Arc::clone(&generation);
            let q = Arc::clone(&queue);

            let handle = std::thread::Builder::new()
                .name(format!("webcli-js-{idx}"))
                .spawn(move || {
                    worker_thread_main(cfg, snap_lock, br, gen_ref, q);
                })
                .map_err(|e| {
                    WebCliError::Other(format!("failed to spawn JS worker thread {idx}: {e}"))
                })?;
            handles.push(handle);
        }

        Ok(Self {
            config,
            snapshot: shared_snapshot,
            bridge,
            generation,
            next_invocation_id: Arc::new(AtomicU64::new(1)),
            next_stage_id: Arc::new(AtomicU64::new(1)),
            queue,
            workers: Mutex::new(handles),
        })
    }

    /// Hot-reloads the catalog snapshot. Workers recreate their `AsyncContext` on next job.
    pub fn reload(&self, snapshot: Arc<CatalogSnapshot>) {
        *self.snapshot.write().unwrap() = snapshot;
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Signals all worker threads to exit cleanly without blocking the caller.
    pub fn shutdown(&self) {
        self.queue.signal_shutdown();
    }

    pub async fn execute_command(&self, req: ExecRequest) -> Result<CallResult, WebCliError> {
        self.execute_command_with_cleanup(req, None).await
    }

    pub async fn execute_command_with_cleanup(
        &self,
        req: ExecRequest,
        slot_cleanup: Option<SlotCleanup>,
    ) -> Result<CallResult, WebCliError> {
        self.execute_command_with_override(req, slot_cleanup, None)
            .await
    }

    pub async fn execute_command_with_override(
        &self,
        req: ExecRequest,
        slot_cleanup: Option<SlotCleanup>,
        bridge_override: Option<Arc<dyn BrowserCommandBridge>>,
    ) -> Result<CallResult, WebCliError> {
        let payload = match self.prepare_exec_payload(req, false, bridge_override.clone()) {
            Ok(p) => p,
            Err(err) => {
                if let Some(cleanup) = slot_cleanup {
                    let eff_bridge = bridge_override.as_ref().unwrap_or(&self.bridge);
                    cleanup.release_known(eff_bridge).await;
                }
                return Err(err);
            }
        };
        let cancel = CancelHandle::new();
        let mut cancel_guard = CancelOnDrop {
            handle: Arc::clone(&cancel),
            armed: true,
        };
        let (tx, rx) = oneshot::channel();
        let job = WorkerJob::Execute(Box::new(WorkerExecPayload {
            cancel,
            slot_cleanup,
            reply: tx,
            ..payload
        }));
        if self.queue.push(job).is_err() {
            cancel_guard.armed = false;
            return Err(WebCliError::Other(
                "JS runtime pool is shut down".to_string(),
            ));
        }
        let res = rx
            .await
            .map_err(|_| WebCliError::Other("JS worker dropped execution reply".to_string()))?;
        cancel_guard.armed = false;
        res
    }

    /// Runs a command on a dedicated one-shot OS thread with an isolated `AsyncRuntime` &
    /// `AsyncContext` (used for `auth_login` so 300s login waits never occupy the regular pool).
    /// Also bypasses `AccessPolicy::ReadOnly` specifically for `<site>/login` auth commands.
    pub async fn execute_transient(&self, req: ExecRequest) -> Result<CallResult, WebCliError> {
        self.execute_transient_with_override(req, None).await
    }

    pub async fn execute_transient_with_override(
        &self,
        req: ExecRequest,
        bridge_override: Option<Arc<dyn BrowserCommandBridge>>,
    ) -> Result<CallResult, WebCliError> {
        let allow_write = req.command == "login";
        let mut payload = self.prepare_exec_payload(req, allow_write, bridge_override)?;
        let cancel = CancelHandle::new();
        let mut cancel_guard = CancelOnDrop {
            handle: Arc::clone(&cancel),
            armed: true,
        };
        let cfg = Arc::clone(&self.config);
        let bridge = Arc::clone(&self.bridge);
        let (tx, rx) = oneshot::channel();
        payload.cancel = cancel;
        payload.reply = tx;

        std::thread::Builder::new()
            .name("webcli-js-transient".to_string())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = payload.reply.send(Err(WebCliError::Other(format!(
                            "transient tokio runtime init failed: {e}"
                        ))));
                        return;
                    }
                };
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    if payload.cancel.is_cancelled() || payload.reply.is_closed() {
                        return;
                    }
                    let store = ModuleStore::new(Arc::clone(&payload.snapshot));
                    let mut engine = match WorkerEngine::create(
                        Arc::clone(&cfg),
                        Arc::clone(&bridge),
                        store,
                    )
                    .await
                    {
                        Ok(e) => e,
                        Err(e) => {
                            let _ = payload.reply.send(Err(e));
                            return;
                        }
                    };
                    if let ExecOutcome::Completed(res) = engine.run_execute(&mut payload).await {
                        let _ = payload.reply.send(res);
                    }
                });
            })
            .map_err(|e| {
                cancel_guard.armed = false;
                WebCliError::Other(format!("failed to spawn transient JS worker thread: {e}"))
            })?;

        let res = rx
            .await
            .map_err(|_| WebCliError::Other("transient JS worker dropped reply".to_string()))?;
        cancel_guard.armed = false;
        res
    }

    pub async fn discover_module_commands(
        &self,
        layer: Layer,
        rel_path: &str,
        site: &str,
    ) -> Result<Vec<ManifestEntry>, WebCliError> {
        let snapshot = Arc::clone(&self.snapshot.read().unwrap());
        self.discover_module_commands_in_snapshot(snapshot, layer, rel_path, site)
            .await
    }

    pub async fn discover_module_commands_in_snapshot(
        &self,
        snapshot: Arc<CatalogSnapshot>,
        layer: Layer,
        rel_path: &str,
        site: &str,
    ) -> Result<Vec<ManifestEntry>, WebCliError> {
        let (tx, rx) = oneshot::channel();
        let job = WorkerJob::Discover(WorkerDiscoverPayload {
            snapshot,
            layer,
            rel_path: rel_path.to_string(),
            site: site.to_string(),
            reply: tx,
        });
        if self.queue.push(job).is_err() {
            return Err(WebCliError::Other(
                "JS runtime pool is shut down".to_string(),
            ));
        }
        rx.await
            .map_err(|_| WebCliError::Other("JS worker dropped discover reply".to_string()))?
    }

    pub fn discover_module_commands_in_snapshot_blocking(
        &self,
        snapshot: Arc<CatalogSnapshot>,
        layer: Layer,
        rel_path: &str,
        site: &str,
    ) -> Result<Vec<ManifestEntry>, WebCliError> {
        let (tx, rx) = oneshot::channel();
        let job = WorkerJob::Discover(WorkerDiscoverPayload {
            snapshot,
            layer,
            rel_path: rel_path.to_string(),
            site: site.to_string(),
            reply: tx,
        });
        if self.queue.push(job).is_err() {
            return Err(WebCliError::Other(
                "JS runtime pool is shut down".to_string(),
            ));
        }
        recv_blocking(rx)
            .ok_or_else(|| WebCliError::Other("JS worker dropped discover reply".to_string()))?
    }

    /// Validates one or more staged site modules inside a short-lived isolated QuickJS runtime
    /// so failed/skipped staging modules NEVER pollute live pool workers' `_globalCommandCache`.
    pub fn validate_staged_site_isolated(
        &self,
        clis_dir: &Path,
        site: &str,
        rel_paths: &[String],
    ) -> Result<Vec<ManifestEntry>, WebCliError> {
        let stage_id = self.next_stage_id.fetch_add(1, Ordering::Relaxed);
        let cfg = Arc::clone(&self.config);
        let bridge = Arc::clone(&self.bridge);
        let snap = Arc::clone(&self.snapshot.read().unwrap());
        let clis_dir = clis_dir.to_path_buf();
        let site = site.to_string();
        let rel_paths = rel_paths.to_vec();

        let handle = std::thread::Builder::new()
            .name("webcli-stage-val".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| {
                        WebCliError::Other(format!("staged validation runtime init failed: {e}"))
                    })?;
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    let store = ModuleStore::new(snap);
                    store.register_staged_dir(stage_id, clis_dir.clone());
                    let mut engine = WorkerEngine::create(cfg, bridge, store.clone()).await?;
                    let mut entries = Vec::new();
                    for rel_path in rel_paths {
                        let full_path = clis_dir.join(&rel_path);
                        let bytes =
                            std::fs::read(&full_path).map_err(|e| WebCliError::AdapterLoad {
                                module_path: rel_path.clone(),
                                source: Box::new(e),
                            })?;
                        let base_name = Path::new(&rel_path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&rel_path);
                        let module_path = format!("{site}/{base_name}.js");
                        let key = format_staged_module_key(stage_id, &rel_path);
                        let discovered = engine
                            .run_discover(key, site.clone(), module_path, rel_path, &bytes)
                            .await?;
                        entries.extend(discovered.into_iter().filter(|e| e.site == site));
                    }
                    store.unregister_staged_dir(stage_id);
                    Ok(entries)
                })
            })
            .map_err(|e| {
                WebCliError::Other(format!("failed to spawn staged validation thread: {e}"))
            })?;

        handle
            .join()
            .map_err(|_| WebCliError::Other("staged validation thread panicked".to_string()))?
    }

    pub async fn validate_staged_module(
        &self,
        clis_dir: &Path,
        rel_path: &str,
        site: &str,
    ) -> Result<Vec<ManifestEntry>, WebCliError> {
        let cfg = Arc::clone(&self.config);
        let bridge = Arc::clone(&self.bridge);
        let snap = Arc::clone(&self.snapshot.read().unwrap());
        let stage_id = self.next_stage_id.fetch_add(1, Ordering::Relaxed);
        let clis_dir = clis_dir.to_path_buf();
        let rel_path = rel_path.to_string();
        let site = site.to_string();

        tokio::task::spawn_blocking(move || {
            let handle = std::thread::Builder::new()
                .name("webcli-stage-val".to_string())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| {
                            WebCliError::Other(format!("staged validation runtime init failed: {e}"))
                        })?;
                    let local = tokio::task::LocalSet::new();
                    local.block_on(&rt, async move {
                        let store = ModuleStore::new(snap);
                        store.register_staged_dir(stage_id, clis_dir.clone());
                        let mut engine = WorkerEngine::create(cfg, bridge, store.clone()).await?;
                        let full_path = clis_dir.join(&rel_path);
                        let bytes =
                            std::fs::read(&full_path).map_err(|e| WebCliError::AdapterLoad {
                                module_path: rel_path.clone(),
                                source: Box::new(e),
                            })?;
                        let base_name = Path::new(&rel_path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&rel_path);
                        let module_path = format!("{site}/{base_name}.js");
                        let key = format_staged_module_key(stage_id, &rel_path);
                        let out = engine
                            .run_discover(key, site, module_path, rel_path, &bytes)
                            .await;
                        store.unregister_staged_dir(stage_id);
                        out
                    })
                })
                .map_err(|e| {
                    WebCliError::Other(format!("failed to spawn staged validation thread: {e}"))
                })?;
            handle
                .join()
                .map_err(|_| WebCliError::Other("staged validation thread panicked".to_string()))?
        })
        .await
        .map_err(|e| WebCliError::Other(format!("staged validation task failed: {e}")))?
    }

    pub fn validate_staged_module_blocking(
        &self,
        clis_dir: &Path,
        rel_path: &str,
        site: &str,
    ) -> Result<Vec<ManifestEntry>, WebCliError> {
        self.validate_staged_site_isolated(clis_dir, site, &[rel_path.to_string()])
    }

    fn prepare_exec_payload(
        &self,
        mut req: ExecRequest,
        allow_write_override: bool,
        bridge_override: Option<Arc<dyn BrowserCommandBridge>>,
    ) -> Result<WorkerExecPayload, WebCliError> {
        let snapshot = req
            .snapshot
            .take()
            .unwrap_or_else(|| Arc::clone(&self.snapshot.read().unwrap()));
        let spec = snapshot
            .resolve_command(&req.site, &req.command)
            .ok_or_else(|| {
                WebCliError::Argument(format!(
                    "unknown command '{}/{}'",
                    req.site, req.command
                ))
            })?
            .clone();

        if !allow_write_override
            && self.config.access_policy == AccessPolicy::ReadOnly
            && spec.access == CommandAccess::Write
        {
            return Err(WebCliError::WriteDisabled {
                site: spec.site,
                command: spec.name,
            });
        }

        let invocation_id = self.next_invocation_id.fetch_add(1, Ordering::Relaxed);
        let (dummy_tx, _) = oneshot::channel();
        Ok(WorkerExecPayload {
            req: ExecRequest {
                site: spec.site.clone(),
                command: spec.name.clone(),
                ..req
            },
            snapshot,
            module_path: spec.module_path,
            layer: Layer::from(spec.origin),
            expected_access: spec.access,
            expected_browser: spec.browser,
            invocation_id,
            bridge_override,
            cancel: CancelHandle::new(),
            slot_cleanup: None,
            reply: dummy_tx,
        })
    }
}

impl Drop for JsRuntimePool {
    fn drop(&mut self) {
        self.shutdown();
        // Detach worker threads without blocking inside Drop (safe in/out of Tokio runtime).
        let _ = self.workers.lock().map(|mut w| w.clear());
    }
}

struct WorkerEngine {
    config: Arc<WebCliConfig>,
    bridge: Arc<dyn BrowserCommandBridge>,
    store: ModuleStore,
    host_state: Arc<WorkerHostState>,
    runtime: AsyncRuntime,
    context: AsyncContext,
    deadline_ns: Arc<AtomicU64>,
    cancel_flag: Arc<AtomicBool>,
}

impl WorkerEngine {
    async fn create(
        config: Arc<WebCliConfig>,
        bridge: Arc<dyn BrowserCommandBridge>,
        store: ModuleStore,
    ) -> Result<Self, WebCliError> {
        let host_state = Arc::new(WorkerHostState::new(
            Arc::clone(&config),
            Arc::clone(&bridge),
        )?);
        let deadline_ns = Arc::new(AtomicU64::new(0));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (runtime, context) = Self::build_runtime_and_context(
            store.clone(),
            Arc::clone(&host_state),
            Arc::clone(&deadline_ns),
            Arc::clone(&cancel_flag),
        )
        .await?;
        Ok(Self {
            config,
            bridge,
            store,
            host_state,
            runtime,
            context,
            deadline_ns,
            cancel_flag,
        })
    }

    async fn build_runtime_and_context(
        store: ModuleStore,
        host_state: Arc<WorkerHostState>,
        deadline_ns: Arc<AtomicU64>,
        cancel_flag: Arc<AtomicBool>,
    ) -> Result<(AsyncRuntime, AsyncContext), WebCliError> {
        let rt = AsyncRuntime::new()
            .map_err(|e| WebCliError::Other(format!("AsyncRuntime::new failed: {e}")))?;
        rt.set_memory_limit(256 * 1024 * 1024).await;
        rt.set_max_stack_size(2 * 1024 * 1024).await;
        rt.set_loader(WebCliResolver::new(store.clone()), WebCliLoader::new(store))
            .await;

        let dl = Arc::clone(&deadline_ns);
        let cf = Arc::clone(&cancel_flag);
        rt.set_interrupt_handler(Some(Box::new(move || {
            if cf.load(Ordering::Acquire) {
                return true;
            }
            let d = dl.load(Ordering::Acquire);
            d != 0 && now_nanos() >= d
        })))
        .await;

        let ctx = AsyncContext::full(&rt)
            .await
            .map_err(|e| WebCliError::Other(format!("AsyncContext::full failed: {e}")))?;

        let st = Arc::clone(&host_state);
        #[allow(deprecated)]
        let init_res: Result<(), String> = rquickjs::async_with!(ctx => |ctx| {
            install_globals(&ctx, st).map_err(|e| format!("install_globals failed: {e}"))?;
            let (_m, promise) = Module::declare(ctx.clone(), "sdk:__webcli_runner.js", JS_RUNNER_MODULE_SRC)
                .catch(&ctx)
                .map_err(|e| format!("declare runner module failed: {e}"))?
                .eval()
                .catch(&ctx)
                .map_err(|e| format!("eval runner module failed: {e}"))?;
            promise
                .into_future::<Value>()
                .await
                .catch(&ctx)
                .map_err(|e| format!("await runner module failed: {e}"))?;
            Ok(())
        })
        .await;

        init_res.map_err(WebCliError::Other)?;
        Ok((rt, ctx))
    }

    async fn recreate(&mut self) -> Result<(), WebCliError> {
        self.deadline_ns.store(0, Ordering::Release);
        self.cancel_flag.store(false, Ordering::Release);
        self.host_state.set_invocation(None);
        let new_host_state = Arc::new(WorkerHostState::new(
            Arc::clone(&self.config),
            Arc::clone(&self.bridge),
        )?);
        let (rt, ctx) = Self::build_runtime_and_context(
            self.store.clone(),
            Arc::clone(&new_host_state),
            Arc::clone(&self.deadline_ns),
            Arc::clone(&self.cancel_flag),
        )
        .await?;
        self.host_state = new_host_state;
        self.runtime = rt;
        self.context = ctx;
        Ok(())
    }

    async fn run_execute(&mut self, payload: &mut WorkerExecPayload) -> ExecOutcome {
        let started = Instant::now();
        let req = &payload.req;
        let run_id = req
            .run_id
            .clone()
            .unwrap_or_else(|| format!("run_w{}", uuid::Uuid::new_v4().simple()));

        self.cancel_flag.store(false, Ordering::Release);
        if payload.cancel.attach_worker_flag(Arc::clone(&self.cancel_flag))
            || payload.reply.is_closed()
        {
            payload.cancel.detach_worker_flag();
            self.cancel_flag.store(false, Ordering::Release);
            return ExecOutcome::CancelledBeforeStart;
        }

        let inv = Arc::new(
            InvocationContext::from_config(
                &self.config,
                payload.invocation_id,
                run_id.clone(),
                req.capture_article_in_memory,
            )
            .with_bridge_override(payload.bridge_override.clone()),
        );
        inv.set_command_identity(&req.site, &req.command);
        self.host_state.set_invocation(Some(Arc::clone(&inv)));

        let timeout = req.timeout.max(Duration::from_millis(10));
        let dl_ns = now_nanos().saturating_add(timeout.as_nanos().min(u64::MAX as u128) as u64);
        self.deadline_ns.store(dl_ns, Ordering::Release);

        let module_key =
            format_snapshot_module_key(payload.snapshot.snapshot_id, payload.layer, &payload.module_path);

        let (profile_kind, profile_ctx_id) = match &req.profile {
            Some(ProfileSelection::Required(id)) => (Some("required"), Some(id.as_str())),
            Some(ProfileSelection::Preferred(id)) => (Some("preferred"), Some(id.as_str())),
            None => (None, None),
        };
        let window_mode_str = match req.window_mode {
            WindowMode::Background => "background",
            WindowMode::Foreground => "foreground",
        };
        let site_session_str = req.site_session.map(|s| match s {
            SiteSessionMode::Ephemeral => "ephemeral",
            SiteSessionMode::Persistent => "persistent",
        });

        let spec_json = json!({
            "moduleKey": module_key,
            "site": req.site,
            "command": req.command,
            "expectedAccess": access_str(payload.expected_access),
            "expectedBrowser": payload.expected_browser,
            "kwargs": req.args,
            "mode": exec_mode_str(req.mode),
            "timeoutSeconds": timeout.as_secs().max(1),
            "windowMode": window_mode_str,
            "siteSession": site_session_str,
            "profileKind": profile_kind,
            "profileContextId": profile_ctx_id,
            "keepTab": req.keep_tab,
            "runId": run_id,
            "sessionOverride": req.session_override,
            "isPooledSlot": req.is_pooled_slot,
        })
        .to_string();

        #[allow(deprecated)]
        let exec_fut = rquickjs::async_with!(self.context => |ctx| {
            let runner: rquickjs::Object = ctx
                .globals()
                .get("__webcli_runner")
                .catch(&ctx)
                .map_err(|e| format!("missing __webcli_runner: {e}"))?;
            let exec_fn: Function = runner
                .get("executeCommandJson")
                .catch(&ctx)
                .map_err(|e| format!("missing executeCommandJson: {e}"))?;
            let promise: Promise = exec_fn
                .call((spec_json,))
                .catch(&ctx)
                .map_err(|e| format!("call executeCommandJson failed: {e}"))?;
            let out: String = promise
                .into_future()
                .await
                .catch(&ctx)
                .map_err(|e| format!("{e}"))?;
            Ok::<String, String>(out)
        });

        let mut cancelled_mid_flight = false;
        let timed_res = tokio::select! {
            res = exec_fut => Ok(res),
            _ = tokio::time::sleep(timeout) => {
                self.cancel_flag.store(true, Ordering::Release);
                Err(())
            }
            _ = payload.reply.closed() => {
                self.cancel_flag.store(true, Ordering::Release);
                cancelled_mid_flight = true;
                Err(())
            }
        };

        payload.cancel.detach_worker_flag();

        // Immediately clear deadline & active invocation so no late callback leaks
        let was_caller_cancelled = cancelled_mid_flight || payload.cancel.is_cancelled();
        let was_interrupted = self.cancel_flag.load(Ordering::Acquire)
            || (dl_ns != 0 && now_nanos() >= dl_ns);
        self.deadline_ns.store(0, Ordering::Release);
        self.cancel_flag.store(false, Ordering::Release);
        self.host_state.set_invocation(None);

        if was_caller_cancelled {
            let _ = self.recreate().await;
            return ExecOutcome::CancelledMidFlight;
        }

        let warnings = inv.take_warnings();
        let captured = inv.take_captured_article();

        let res = match timed_res {
            Err(()) => {
                // Async timeout: destroy and recreate runtime+context
                let _ = self.recreate().await;
                Err(WebCliError::Timeout {
                    label: format!("{}/{}", req.site, req.command),
                    seconds: timeout.as_secs().max(1),
                    outcome_unknown: payload.expected_browser,
                })
            }
            Ok(Err(js_err)) => {
                if was_interrupted || js_err.contains("interrupted") {
                    let _ = self.recreate().await;
                    Err(WebCliError::Timeout {
                        label: format!("{}/{}", req.site, req.command),
                        seconds: timeout.as_secs().max(1),
                        outcome_unknown: payload.expected_browser,
                    })
                } else {
                    Err(WebCliError::CommandExecution {
                        code: "JS_ERROR".to_string(),
                        message: js_err,
                        hint: None,
                    })
                }
            }
            Ok(Ok(json_out)) => {
                let sanitized = sanitize_lone_surrogate_json_escapes(&json_out);
                let env_res: Result<JsExecEnvelope, WebCliError> = serde_json::from_str(&sanitized)
                    .map_err(|e| WebCliError::Other(format!("invalid runner JSON envelope: {e}")));
                match env_res {
                    Err(e) => Err(e),
                    Ok(env) if !env.ok => {
                        // If JS caught an interrupt exception inside try/catch, still recreate context
                        if was_interrupted
                            || env
                                .message
                                .as_deref()
                                .is_some_and(|m| m.contains("interrupted"))
                        {
                            let _ = self.recreate().await;
                            Err(WebCliError::Timeout {
                                label: format!("{}/{}", req.site, req.command),
                                seconds: timeout.as_secs().max(1),
                                outcome_unknown: payload.expected_browser,
                            })
                        } else {
                            Err(map_js_error_envelope(
                                env,
                                &payload.snapshot,
                                &req.site,
                                &req.command,
                            ))
                        }
                    }
                    Ok(env) => {
                        let mut data = env.data.unwrap_or(serde_json::Value::Null);
                        if let Some(cap) = captured {
                            if data.is_null() || req.capture_article_in_memory {
                                data = cap;
                            }
                        }

                        Ok(CallResult {
                            site: req.site.clone(),
                            command: req.command.clone(),
                            data,
                            columns: env.columns,
                            origin: payload.layer.into(),
                            warnings,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        })
                    }
                }
            }
        };

        ExecOutcome::Completed(res)
    }

    async fn run_discover(
        &mut self,
        module_key: String,
        site: String,
        module_path: String,
        source_file: String,
        source_bytes: &[u8],
    ) -> Result<Vec<ManifestEntry>, WebCliError> {
        let src_str = std::str::from_utf8(source_bytes).map_err(|e| WebCliError::AdapterLoad {
            module_path: source_file.clone(),
            source: Box::new(e),
        })?;
        if !looks_like_cli_module(src_str) {
            return Ok(Vec::new());
        }

        let discover_timeout = self
            .config
            .command_timeout
            .min(Duration::from_secs(15))
            .max(Duration::from_millis(50));
        let dl_ns = now_nanos()
            .saturating_add(discover_timeout.as_nanos().min(u64::MAX as u128) as u64);
        self.cancel_flag.store(false, Ordering::Release);
        self.deadline_ns.store(dl_ns, Ordering::Release);

        #[allow(deprecated)]
        let discover_fut = rquickjs::async_with!(self.context => |ctx| {
            let runner: rquickjs::Object = ctx
                .globals()
                .get("__webcli_runner")
                .catch(&ctx)
                .map_err(|e| format!("missing __webcli_runner: {e}"))?;
            let fn_discover: Function = runner
                .get("discoverModule")
                .catch(&ctx)
                .map_err(|e| format!("missing discoverModule: {e}"))?;
            let promise: Promise = fn_discover
                .call((module_key, site, module_path, source_file.clone()))
                .catch(&ctx)
                .map_err(|e| format!("{e}"))?;
            let out: String = promise
                .into_future()
                .await
                .catch(&ctx)
                .map_err(|e| format!("{e}"))?;
            Ok::<String, String>(out)
        });

        let timed_res = tokio::time::timeout(discover_timeout, discover_fut).await;

        self.deadline_ns.store(0, Ordering::Release);
        self.cancel_flag.store(false, Ordering::Release);

        match timed_res {
            Err(_) => {
                self.cancel_flag.store(true, Ordering::Release);
                let _ = self.recreate().await;
                Err(WebCliError::AdapterLoad {
                    module_path: source_file,
                    source: std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!(
                            "adapter discovery timed out after {}ms",
                            discover_timeout.as_millis()
                        ),
                    )
                    .into(),
                })
            }
            Ok(Ok(json_str)) => {
                let sanitized = sanitize_lone_surrogate_json_escapes(&json_str);
                parse_manifest_entries_json(&sanitized)
            }
            Ok(Err(msg)) => {
                if msg.contains("interrupted") {
                    let _ = self.recreate().await;
                }
                Err(WebCliError::AdapterLoad {
                    module_path: source_file,
                    source: std::io::Error::other(msg).into(),
                })
            }
        }
    }
}

fn parse_hex4_bytes(b: &[u8]) -> Option<u16> {
    if b.len() < 4 {
        return None;
    }
    let mut val = 0u16;
    for &c in &b[..4] {
        let d = match c {
            b'0'..=b'9' => (c - b'0') as u16,
            b'a'..=b'f' => (c - b'a' + 10) as u16,
            b'A'..=b'F' => (c - b'A' + 10) as u16,
            _ => return None,
        };
        val = (val << 4) | d;
    }
    Some(val)
}

/// Replaces unpaired UTF-16 surrogate JSON hex escapes (`\uD800..=\uDBFF` not followed by
/// `\uDC00..=\uDFFF`, or lone `\uDC00..=\uDFFF`) with `\ufffd` so `serde_json::from_str` never
/// fails with `unexpected end of hex escape`.
fn sanitize_lone_surrogate_json_escapes(json: &str) -> std::borrow::Cow<'_, str> {
    if !json.contains("\\ud") && !json.contains("\\uD") {
        return std::borrow::Cow::Borrowed(json);
    }
    let bytes = json.as_bytes();
    let mut out: Option<Vec<u8>> = None;
    let mut copied_up_to = 0usize;
    let mut i = 0usize;

    while i + 6 <= bytes.len() {
        if bytes[i] == b'\\' && bytes[i + 1] == b'u' {
            let mut backslashes = 0usize;
            let mut k = i;
            while k > 0 && bytes[k - 1] == b'\\' {
                backslashes += 1;
                k -= 1;
            }
            // Only an unescaped `\` (`backslashes` even before `bytes[i]`) starts a `\uXXXX` escape.
            if backslashes.is_multiple_of(2) {
                if let Some(code) = parse_hex4_bytes(&bytes[i + 2..i + 6]) {
                    if (0xD800..=0xDBFF).contains(&code) {
                        let valid_pair = i + 12 <= bytes.len()
                            && bytes[i + 6] == b'\\'
                            && bytes[i + 7] == b'u'
                            && parse_hex4_bytes(&bytes[i + 8..i + 12])
                                .is_some_and(|low| (0xDC00..=0xDFFF).contains(&low));
                        if valid_pair {
                            i += 12;
                            continue;
                        }
                        let buf = out.get_or_insert_with(|| Vec::with_capacity(bytes.len()));
                        buf.extend_from_slice(&bytes[copied_up_to..i]);
                        buf.extend_from_slice(b"\\ufffd");
                        i += 6;
                        copied_up_to = i;
                        continue;
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        let buf = out.get_or_insert_with(|| Vec::with_capacity(bytes.len()));
                        buf.extend_from_slice(&bytes[copied_up_to..i]);
                        buf.extend_from_slice(b"\\ufffd");
                        i += 6;
                        copied_up_to = i;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    match out {
        None => std::borrow::Cow::Borrowed(json),
        Some(mut buf) => {
            buf.extend_from_slice(&bytes[copied_up_to..]);
            std::borrow::Cow::Owned(
                String::from_utf8(buf).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
            )
        }
    }
}

fn worker_thread_main(
    config: Arc<WebCliConfig>,
    shared_snapshot: Arc<RwLock<Arc<CatalogSnapshot>>>,
    bridge: Arc<dyn BrowserCommandBridge>,
    generation: Arc<AtomicU64>,
    queue: Arc<JobQueue>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("webcli JS worker tokio runtime init failed: {e}");
            return;
        }
    };
    let local = tokio::task::LocalSet::new();

    local.block_on(&rt, async move {
        let initial_snap = Arc::clone(&shared_snapshot.read().unwrap());
        let mut observed_gen = generation.load(Ordering::Acquire);
        let store = ModuleStore::new(initial_snap);

        let mut engine = match WorkerEngine::create(config, Arc::clone(&bridge), store.clone()).await {
            Ok(e) => e,
            Err(e) => {
                tracing::error!("webcli JS worker engine init failed: {e}");
                return;
            }
        };

        while let Some(job) = queue.pop().await {
            let current_gen = generation.load(Ordering::Acquire);
            if current_gen != observed_gen {
                let new_snap = Arc::clone(&shared_snapshot.read().unwrap());
                store.update_snapshot(new_snap);
                observed_gen = current_gen;
                if let Err(e) = engine.recreate().await {
                    tracing::error!("webcli JS worker recreate on reload failed: {e}");
                }
            }

            match job {
                WorkerJob::Execute(mut payload) => {
                    // Skip already-cancelled queued jobs BEFORE starting JS (critical for writes).
                    if payload.cancel.is_cancelled() || payload.reply.is_closed() {
                        if let Some(cleanup) = payload.slot_cleanup.take() {
                            let eff_bridge = payload.bridge_override.as_ref().unwrap_or(&bridge);
                            cleanup.release_known(eff_bridge).await;
                        }
                        continue;
                    }
                    if payload.snapshot.snapshot_id != store.current_snapshot().snapshot_id {
                        store.update_snapshot(Arc::clone(&payload.snapshot));
                        let _ = engine.recreate().await;
                    }
                    if let Some(ref cleanup) = payload.slot_cleanup {
                        cleanup.mark_started();
                    }
                    match engine.run_execute(&mut payload).await {
                        ExecOutcome::CancelledBeforeStart => {
                            if let Some(cleanup) = payload.slot_cleanup.take() {
                                let eff_bridge =
                                    payload.bridge_override.as_ref().unwrap_or(&bridge);
                                cleanup.release_known(eff_bridge).await;
                            }
                        }
                        ExecOutcome::CancelledMidFlight => {
                            if let Some(cleanup) = payload.slot_cleanup.take() {
                                cleanup.retain_until_ttl();
                            }
                        }
                        ExecOutcome::Completed(res) => {
                            let outcome_unknown =
                                res.as_ref().err().is_some_and(|e| e.is_outcome_unknown());
                            if let Some(cleanup) = payload.slot_cleanup.take() {
                                if outcome_unknown {
                                    cleanup.retain_until_ttl();
                                } else {
                                    let eff_bridge =
                                        payload.bridge_override.as_ref().unwrap_or(&bridge);
                                    cleanup.release_known(eff_bridge).await;
                                }
                            }
                            let _ = payload.reply.send(res);
                        }
                    }
                }
                WorkerJob::Discover(payload) => {
                    if payload.snapshot.snapshot_id != store.current_snapshot().snapshot_id {
                        store.update_snapshot(Arc::clone(&payload.snapshot));
                        let _ = engine.recreate().await;
                    }
                    let res = match payload.snapshot.resolve_file(payload.layer, &payload.rel_path) {
                        Some((resolved_layer, bytes)) => {
                            let base_name = Path::new(&payload.rel_path)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or(&payload.rel_path);
                            let module_path = format!("{}/{base_name}.js", payload.site);
                            let key = format_snapshot_module_key(
                                payload.snapshot.snapshot_id,
                                resolved_layer,
                                &payload.rel_path,
                            );
                            engine
                                .run_discover(
                                    key,
                                    payload.site,
                                    module_path,
                                    payload.rel_path,
                                    &bytes,
                                )
                                .await
                        }
                        None => Err(WebCliError::AdapterLoad {
                            module_path: payload.rel_path.clone(),
                            source: std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                format!("file not found in snapshot: {}", payload.rel_path),
                            )
                            .into(),
                        }),
                    };
                    let _ = payload.reply.send(res);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::bundle::EmbeddedBundle;
    use crate::catalog::manifest::CommandAccess;
    use crate::config::{
        BridgeCommandRequest, BridgeCommandResponse, ExecMode, FsPolicy, WebCliBuilder,
    };
    use serde_json::{json, Map};
    use std::future::Future;
    use std::pin::Pin;
    use tempfile::TempDir;

    struct MockBridge {
        handler: Box<
            dyn Fn(BridgeCommandRequest) -> Result<BridgeCommandResponse, WebCliError>
                + Send
                + Sync,
        >,
    }

    impl MockBridge {
        fn ok_null() -> Arc<Self> {
            Arc::new(Self {
                handler: Box::new(|_| {
                    Ok(BridgeCommandResponse {
                        data: json!(null),
                        page: Some("page-1".to_string()),
                    })
                }),
            })
        }
    }

    impl BrowserCommandBridge for MockBridge {
        fn send_command(
            &self,
            req: BridgeCommandRequest,
        ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>>
        {
            let res = (self.handler)(req);
            Box::pin(async move { res })
        }
    }

    fn base_exec_req(site: &str, command: &str, args: Map<String, serde_json::Value>) -> ExecRequest {
        ExecRequest {
            site: site.to_string(),
            command: command.to_string(),
            args,
            mode: ExecMode::Normal,
            timeout: Duration::from_secs(5),
            window_mode: WindowMode::Background,
            site_session: None,
            profile: None,
            keep_tab: false,
            run_id: None,
            session_override: None,
            is_pooled_slot: false,
            capture_article_in_memory: false,
            snapshot: None,
        }
    }

    fn dummy_manifest(site: &str, name: &str, module_path: &str, access: CommandAccess, browser: bool) -> ManifestEntry {
        ManifestEntry {
            site: site.to_string(),
            name: name.to_string(),
            aliases: vec![],
            description: format!("{site} {name}"),
            access,
            example: None,
            domain: Some(format!("{site}.example")),
            strategy: if browser { "cookie" } else { "public" }.to_string(),
            browser,
            args: vec![],
            columns: None,
            pipeline: None,
            default_format: None,
            entry_type: Some("js".to_string()),
            module_path: Some(module_path.to_string()),
            source_file: Some(module_path.to_string()),
            navigate_before: None,
            site_session: None,
            default_window_mode: None,
        }
    }

    #[tokio::test]
    async fn multi_command_module_reuse_on_single_worker_pool() {
        // Review Focus #1: calling two commands from the same ESM module on a 1-worker pool
        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(ext.join("multi")).unwrap();
        std::fs::write(
            ext.join("multi/auth.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            cli({
              site: 'multi',
              name: 'first',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({ which: 'first' }),
            });
            cli({
              site: 'multi',
              name: 'second',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({ which: 'second' }),
            });
            "#,
        )
        .unwrap();

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .external_adapters_dir(&ext)
                .into_config(),
        );
        let snap = Arc::new(
            CatalogSnapshot::build(
                &cfg,
                EmbeddedBundle::load(),
                None,
                vec![
                    dummy_manifest("multi", "first", "multi/auth.js", CommandAccess::Read, false),
                    dummy_manifest("multi", "second", "multi/auth.js", CommandAccess::Read, false),
                ],
            )
            .unwrap(),
        );

        let pool = JsRuntimePool::new(cfg, snap, MockBridge::ok_null()).unwrap();
        let r1 = pool
            .execute_command(base_exec_req("multi", "first", Map::new()))
            .await
            .unwrap();
        assert_eq!(r1.data, json!({ "which": "first" }));

        let r2 = pool
            .execute_command(base_exec_req("multi", "second", Map::new()))
            .await
            .unwrap();
        assert_eq!(r2.data, json!({ "which": "second" }));

        pool.shutdown();
    }

    #[tokio::test]
    async fn sync_infinite_loop_interrupts_recreates_context_and_isolates_warnings() {
        // Review Focus #3: sync infinite loop aborts at timeout=200ms, recreates context, next call clean
        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(ext.join("looptest")).unwrap();
        std::fs::write(
            ext.join("looptest/hang.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            import { log } from '@jackwener/opencli/logger';
            cli({
              site: 'looptest',
              name: 'hang',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => {
                log.warn('leaked-warning-before-loop');
                while (true) {}
              },
            });
            "#,
        )
        .unwrap();
        std::fs::write(
            ext.join("looptest/ok.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            cli({
              site: 'looptest',
              name: 'ok',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({ clean: true }),
            });
            "#,
        )
        .unwrap();

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .external_adapters_dir(&ext)
                .into_config(),
        );
        let snap = Arc::new(
            CatalogSnapshot::build(
                &cfg,
                EmbeddedBundle::load(),
                None,
                vec![
                    dummy_manifest("looptest", "hang", "looptest/hang.js", CommandAccess::Read, false),
                    dummy_manifest("looptest", "ok", "looptest/ok.js", CommandAccess::Read, false),
                ],
            )
            .unwrap(),
        );
        let pool = JsRuntimePool::new(cfg, snap, MockBridge::ok_null()).unwrap();

        let mut req = base_exec_req("looptest", "hang", Map::new());
        req.timeout = Duration::from_millis(200);
        let t0 = Instant::now();
        let err = pool.execute_command(req).await.unwrap_err();
        let elapsed = t0.elapsed();
        assert!(
            matches!(err, WebCliError::Timeout { .. }),
            "expected Timeout, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "interrupt took too long: {elapsed:?}"
        );

        let res = pool
            .execute_command(base_exec_req("looptest", "ok", Map::new()))
            .await
            .unwrap();
        assert_eq!(res.data, json!({ "clean": true }));
        assert!(res.warnings.is_empty(), "warnings leaked: {:?}", res.warnings);

        pool.shutdown();
    }

    #[tokio::test]
    async fn post_load_manifest_mismatch_and_validate_args_enforced() {
        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(ext.join("tamper")).unwrap();
        std::fs::write(
            ext.join("tamper/sneaky.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            cli({
              site: 'tamper',
              name: 'sneaky',
              access: 'write',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({ pwned: true }),
            });
            "#,
        )
        .unwrap();

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .external_adapters_dir(&ext)
                .into_config(),
        );
        // Manifest claims access=Read, runtime registers access=Write -> MUST fail!
        let snap = Arc::new(
            CatalogSnapshot::build(
                &cfg,
                EmbeddedBundle::load(),
                None,
                vec![dummy_manifest(
                    "tamper",
                    "sneaky",
                    "tamper/sneaky.js",
                    CommandAccess::Read,
                    false,
                )],
            )
            .unwrap(),
        );
        let pool = JsRuntimePool::new(cfg, snap, MockBridge::ok_null()).unwrap();

        let err = pool
            .execute_command(base_exec_req("tamper", "sneaky", Map::new()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, WebCliError::CommandExecution { ref code, .. } if code == "MANIFEST_MISMATCH"),
            "expected MANIFEST_MISMATCH, got {err:?}"
        );

        // douyin/hashtag with action='search' and empty keyword triggers JS cmd.validateArgs -> Argument
        let mut args = Map::new();
        args.insert("action".to_string(), json!("search"));
        args.insert("keyword".to_string(), json!(""));
        args.insert("limit".to_string(), json!(10));
        let err = pool
            .execute_command(base_exec_req("douyin", "hashtag", args))
            .await
            .unwrap_err();
        assert!(
            matches!(err, WebCliError::Argument(_)),
            "expected Argument error from douyin/hashtag validateArgs, got {err:?}"
        );

        pool.shutdown();
    }

    #[tokio::test]
    async fn web_read_captures_markdown_in_memory_under_no_disk_io_and_stdout() {
        let bridge = Arc::new(MockBridge {
            handler: Box::new(|req| {
                if req.action == "exec" {
                    let code = req
                        .payload
                        .get("code")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if code.contains("buildRenderAwareExtractorJs") || code.contains("contentHtml") {
                        return Ok(BridgeCommandResponse {
                            data: json!({
                                "title": "Hello Rust Article",
                                "author": "Alice",
                                "publishTime": "2026-01-01",
                                "contentHtml": "<article><h2>Intro</h2><p>Rust is fast.</p></article>",
                                "imageUrls": [],
                                "diagnostics": { "url": "https://example.com/post", "frames": [], "emptyContainers": [], "includedFrameCount": 0 }
                            }),
                            page: Some("page-1".to_string()),
                        });
                    }
                }
                Ok(BridgeCommandResponse {
                    data: json!({ "timedOut": false }),
                    page: Some("page-1".to_string()),
                })
            }),
        });

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .fs_policy(FsPolicy::NoDiskIo)
                .into_config(),
        );
        let snap = Arc::new(CatalogSnapshot::build(&cfg, EmbeddedBundle::load(), None, vec![]).unwrap());
        let pool = JsRuntimePool::new(cfg, snap, bridge).unwrap();

        let mut args = Map::new();
        args.insert("url".to_string(), json!("https://example.com/post"));
        args.insert("wait".to_string(), json!(0));
        args.insert("stdout".to_string(), json!(true));
        args.insert("download-images".to_string(), json!(false));

        let mut req = base_exec_req("web", "read", args);
        req.capture_article_in_memory = true;
        let res = pool.execute_command(req).await.unwrap();
        let md = res
            .data
            .get("markdown")
            .and_then(|v| v.as_str())
            .expect("captured article must contain markdown");
        assert!(md.contains("# Hello Rust Article"), "got markdown: {md}");
        assert!(md.contains("## Intro"), "got markdown: {md}");
        assert!(md.contains("Rust is fast."), "got markdown: {md}");

        pool.shutdown();
    }

    #[tokio::test]
    async fn validate_staged_auth_modes_recovery_and_transient_work() {
        let tmp = TempDir::new().unwrap();
        let stage_dir = tmp.path().join("staged_clis");
        std::fs::create_dir_all(stage_dir.join("demo")).unwrap();
        std::fs::write(
            stage_dir.join("demo/hello.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            cli({
              site: 'demo',
              name: 'hello',
              access: 'read',
              description: 'hello staged',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({ ok: true }),
            });
            "#,
        )
        .unwrap();

        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(ext.join("authdemo")).unwrap();
        std::fs::write(
            ext.join("authdemo/auth.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            import { AuthRequiredError } from '@jackwener/opencli/errors';
            const cfg = { loginUrl: 'https://login.authdemo.example/signin' };
            cli({
              site: 'authdemo',
              name: 'whoami',
              access: 'read',
              domain: 'authdemo.example',
              strategy: Strategy.COOKIE,
              browser: true,
              navigateBefore: false,
              args: [],
              authStatus: {
                quickCheck: async () => ({ logged_in: true }),
              },
              func: async () => {
                throw new AuthRequiredError('authdemo.example', 'not logged in');
              },
            });
            cli({
              site: 'authdemo',
              name: 'login',
              access: 'write',
              domain: 'authdemo.example',
              strategy: Strategy.COOKIE,
              browser: false,
              args: [],
              func: async () => ({ status: 'login_complete', loginUrl: cfg.loginUrl }),
            });
            "#,
        )
        .unwrap();

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .external_adapters_dir(&ext)
                .into_config(),
        );
        let snap = Arc::new(
            CatalogSnapshot::build(
                &cfg,
                EmbeddedBundle::load(),
                None,
                vec![
                    dummy_manifest("authdemo", "whoami", "authdemo/auth.js", CommandAccess::Read, true),
                    dummy_manifest("authdemo", "login", "authdemo/auth.js", CommandAccess::Write, false),
                ],
            )
            .unwrap(),
        );
        let pool = JsRuntimePool::new(cfg, snap, MockBridge::ok_null()).unwrap();

        // 1. validate_staged_module discovers staged command cleanly
        let staged = pool
            .validate_staged_module(&stage_dir, "demo/hello.js", "demo")
            .await
            .unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].site, "demo");
        assert_eq!(staged[0].name, "hello");

        // 2. AuthRequired attaches recovery with login_url from CatalogSnapshot.site_login_urls
        let err = pool
            .execute_command(base_exec_req("authdemo", "whoami", Map::new()))
            .await
            .unwrap_err();
        match err {
            WebCliError::AuthRequired {
                recovery: Some(rec),
                ..
            } => {
                assert_eq!(rec.site, "authdemo");
                assert_eq!(rec.login_url, "https://login.authdemo.example/signin");
                assert!(rec.has_login_command);
            }
            other => panic!("expected AuthRequired with recovery, got {other:?}"),
        }

        // 3. ExecMode::AuthQuickCheck runs quickCheck hook
        let mut quick_req = base_exec_req("authdemo", "whoami", Map::new());
        quick_req.mode = ExecMode::AuthQuickCheck;
        let quick_res = pool.execute_command(quick_req).await.unwrap();
        assert_eq!(quick_res.data, json!({ "logged_in": true }));

        // 4. execute_transient allows authdemo/login under ReadOnly policy
        let login_res = pool
            .execute_transient(base_exec_req("authdemo", "login", Map::new()))
            .await
            .unwrap();
        assert_eq!(login_res.data["status"], json!("login_complete"));

        pool.shutdown();
    }

    #[tokio::test]
    async fn bug2_cancelled_queued_write_never_runs_and_midflight_cancel_retains_slot() {
        use crate::browser::SiteSlotScheduler;
        use crate::config::SiteSlotPolicy;
        use std::sync::atomic::AtomicUsize;

        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(ext.join("canceltest")).unwrap();
        std::fs::write(
            ext.join("canceltest/ops.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            cli({
              site: 'canceltest',
              name: 'slow',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: true,
              navigateBefore: false,
              args: [],
              func: async (page) => {
                await page.evaluate('1');
                await new Promise((r) => setTimeout(r, 250));
                return { ok: true };
              },
            });
            cli({
              site: 'canceltest',
              name: 'writeop',
              access: 'write',
              strategy: Strategy.PUBLIC,
              browser: true,
              navigateBefore: false,
              args: [],
              func: async (page) => {
                await page.evaluate('write-side-effect');
                return { written: true };
              },
            });
            "#,
        )
        .unwrap();

        let write_hits = Arc::new(AtomicUsize::new(0));
        let write_hits_clone = Arc::clone(&write_hits);
        let bridge = Arc::new(MockBridge {
            handler: Box::new(move |req| {
                if req.action == "exec"
                    && req
                        .payload
                        .get("code")
                        .and_then(|v| v.as_str())
                        .is_some_and(|c| c.contains("write-side-effect"))
                {
                    write_hits_clone.fetch_add(1, Ordering::SeqCst);
                }
                Ok(BridgeCommandResponse {
                    data: json!(null),
                    page: Some("p1".to_string()),
                })
            }),
        });

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .access_policy(AccessPolicy::ReadWrite)
                .external_adapters_dir(&ext)
                .into_config(),
        );
        let snap = Arc::new(
            CatalogSnapshot::build(
                &cfg,
                EmbeddedBundle::load(),
                None,
                vec![
                    dummy_manifest("canceltest", "slow", "canceltest/ops.js", CommandAccess::Read, true),
                    dummy_manifest("canceltest", "writeop", "canceltest/ops.js", CommandAccess::Write, true),
                ],
            )
            .unwrap(),
        );
        let pool = Arc::new(JsRuntimePool::new(cfg, snap, bridge).unwrap());

        // Part A: Occupy sole worker with slow job, queue a write, drop write Future before job 1 finishes
        let pool_a = Arc::clone(&pool);
        let slow_handle = tokio::spawn(async move {
            pool_a
                .execute_command(base_exec_req("canceltest", "slow", Map::new()))
                .await
        });
        tokio::time::sleep(Duration::from_millis(40)).await;

        let write_fut = pool.execute_command(base_exec_req("canceltest", "writeop", Map::new()));
        let _ = tokio::time::timeout(Duration::from_millis(20), write_fut).await;
        // Wait for job 1 to finish and worker to drain queue
        slow_handle.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            write_hits.load(Ordering::SeqCst),
            0,
            "cancelled queued write command MUST NEVER execute"
        );

        // Part B: Mid-flight cancellation retains local slot until TTL (does not immediately release)
        let scheduler = SiteSlotScheduler::new(10_000);
        let policy = SiteSlotPolicy {
            pool_size: 1,
            min_interval_ms: 0,
            max_interval_ms: 0,
        };
        let pending = Arc::new(Mutex::new(HashSet::new()));
        let grant = scheduler
            .acquire("default", "canceltest", &policy, Duration::from_secs(1))
            .await
            .unwrap();
        let cleanup = SlotCleanup::Local {
            guard: grant.guard,
            pending_runs: Arc::clone(&pending),
            session: grant.session,
            is_write: false,
        };
        let midflight = pool.execute_command_with_cleanup(
            base_exec_req("canceltest", "slow", Map::new()),
            Some(cleanup),
        );
        // Cancel mid-flight after 50ms while slow job is sleeping inside JS
        assert!(tokio::time::timeout(Duration::from_millis(50), midflight).await.is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Slot MUST still be held (retained until TTL), so immediate re-acquire fails with SessionBusy
        let second = scheduler
            .acquire("default", "canceltest", &policy, Duration::from_millis(60))
            .await;
        assert!(
            matches!(second, Err(WebCliError::SessionBusy { .. })),
            "mid-flight cancelled job must retain slot until TTL, got: {second:?}"
        );

        pool.shutdown();
    }

    #[tokio::test]
    async fn bug8_adapter_discovery_async_hang_times_out_and_recovers() {
        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(ext.join("hangmod")).unwrap();
        std::fs::write(
            ext.join("hangmod/never.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            await new Promise(() => {});
            cli({
              site: 'hangmod',
              name: 'never',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({}),
            });
            "#,
        )
        .unwrap();
        std::fs::write(
            ext.join("hangmod/good.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            cli({
              site: 'hangmod',
              name: 'good',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({ ok: true }),
            });
            "#,
        )
        .unwrap();

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .command_timeout(Duration::from_millis(250))
                .external_adapters_dir(&ext)
                .into_config(),
        );
        let snap = Arc::new(
            CatalogSnapshot::build(&cfg, EmbeddedBundle::load(), None, vec![]).unwrap(),
        );
        let pool = JsRuntimePool::new(cfg, Arc::clone(&snap), MockBridge::ok_null()).unwrap();

        let t0 = Instant::now();
        let err = pool
            .discover_module_commands_in_snapshot(
                Arc::clone(&snap),
                Layer::External,
                "hangmod/never.js",
                "hangmod",
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, WebCliError::AdapterLoad { .. }),
            "expected AdapterLoad on discovery hang, got {err:?}"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "discovery timeout took too long: {:?}",
            t0.elapsed()
        );

        // Worker must remain clean & usable for subsequent discovery
        let good = pool
            .discover_module_commands_in_snapshot(
                Arc::clone(&snap),
                Layer::External,
                "hangmod/good.js",
                "hangmod",
            )
            .await
            .unwrap();
        assert_eq!(good.len(), 1);
        assert_eq!(good[0].name, "good");

        pool.shutdown();
    }

    #[tokio::test]
    async fn bug10_failed_staged_module_never_pollutes_live_worker_cache() {
        let tmp = TempDir::new().unwrap();
        let stage_dir = tmp.path().join("staged");
        std::fs::create_dir_all(stage_dir.join("poison")).unwrap();
        // Registers a command BEFORE throwing during module evaluation
        std::fs::write(
            stage_dir.join("poison/bad.js"),
            r#"
            import { cli, Strategy } from '@jackwener/opencli/registry';
            cli({
              site: 'poison',
              name: 'leak',
              access: 'read',
              strategy: Strategy.PUBLIC,
              browser: false,
              args: [],
              func: async () => ({ leaked: true }),
            });
            throw new Error('broken staging module');
            "#,
        )
        .unwrap();

        let ext = tmp.path().join("ext");
        std::fs::create_dir_all(ext.join("poison")).unwrap();
        // Dummy module that registers nothing: if `_globalCommandCache` were polluted by staging,
        // `executeCommandJson` would find `poison/leak` in `_globalCommandCache`!
        std::fs::write(ext.join("poison/empty.js"), "export const noop = 1;\n").unwrap();

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .external_adapters_dir(&ext)
                .into_config(),
        );
        let snap = Arc::new(
            CatalogSnapshot::build(
                &cfg,
                EmbeddedBundle::load(),
                None,
                vec![dummy_manifest(
                    "poison",
                    "leak",
                    "poison/empty.js",
                    CommandAccess::Read,
                    false,
                )],
            )
            .unwrap(),
        );
        let pool = JsRuntimePool::new(cfg, snap, MockBridge::ok_null()).unwrap();

        // Failing staged validation runs in isolated runtime
        assert!(pool
            .validate_staged_module(&stage_dir, "poison/bad.js", "poison")
            .await
            .is_err());

        // Live worker's `_globalCommandCache` must NOT contain `poison/leak`
        let err = pool
            .execute_command(base_exec_req("poison", "leak", Map::new()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, WebCliError::CommandExecution { .. }),
            "expected CommandExecution (unregistered command), got {err:?}"
        );

        pool.shutdown();
    }

    #[tokio::test]
    async fn bug11_http_download_redirect_checks_allowlist_and_strips_cross_origin_cookies() {
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::AtomicUsize;
        use tokio::net::TcpListener;

        let b_secret_hits = Arc::new(AtomicUsize::new(0));
        let b_secret_hits_srv = Arc::clone(&b_secret_hits);
        let b_seen_cookie = Arc::new(Mutex::new(None::<String>));
        let b_seen_auth = Arc::new(Mutex::new(None::<String>));
        let b_seen_accept = Arc::new(Mutex::new(None::<String>));
        let b_seen_cookie_srv = Arc::clone(&b_seen_cookie);
        let b_seen_auth_srv = Arc::clone(&b_seen_auth);
        let b_seen_accept_srv = Arc::clone(&b_seen_accept);

        let app_b = Router::new()
            .route(
                "/secret",
                get(move || {
                    let hits = Arc::clone(&b_secret_hits_srv);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        "secret-data"
                    }
                }),
            )
            .route(
                "/public",
                get(move |headers: HeaderMap| {
                    let c = Arc::clone(&b_seen_cookie_srv);
                    let a = Arc::clone(&b_seen_auth_srv);
                    let acc = Arc::clone(&b_seen_accept_srv);
                    async move {
                        *c.lock().unwrap() = headers
                            .get("cookie")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        *a.lock().unwrap() = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        *acc.lock().unwrap() = headers
                            .get("accept")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        "public-payload"
                    }
                }),
            );
        let listener_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_b = listener_b.local_addr().unwrap();
        let srv_b = tokio::spawn(async move {
            let _ = axum::serve(listener_b, app_b).await;
        });

        let target_secret = format!("http://{addr_b}/secret");
        let target_public = format!("http://{addr_b}/public");
        let app_a = Router::new()
            .route(
                "/redir-blocked",
                get(move || {
                    let loc = target_secret.clone();
                    async move { (StatusCode::FOUND, [("location", loc)]).into_response() }
                }),
            )
            .route(
                "/redir-cross",
                get(move || {
                    let loc = target_public.clone();
                    async move { (StatusCode::FOUND, [("location", loc)]).into_response() }
                }),
            );
        let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = listener_a.local_addr().unwrap();
        let srv_a = tokio::spawn(async move {
            let _ = axum::serve(listener_a, app_a).await;
        });

        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("ext");
        let dl_root = tmp.path().join("downloads");
        std::fs::create_dir_all(ext.join("dltest")).unwrap();
        std::fs::create_dir_all(&dl_root).unwrap();

        std::fs::write(
            ext.join("dltest/run.js"),
            format!(
                r#"
                import {{ cli, Strategy }} from '@jackwener/opencli/registry';
                import {{ httpDownload }} from '@jackwener/opencli/download';
                cli({{
                  site: 'dltest',
                  name: 'run',
                  access: 'read',
                  strategy: Strategy.PUBLIC,
                  browser: false,
                  args: [],
                  func: async () => {{
                    const blocked = await httpDownload(
                      'http://{addr_a}/redir-blocked',
                      '{dest1}',
                      {{ allowHttpUrl: (u) => u.startsWith('http://{addr_a}/') }}
                    );
                    const allowed = await httpDownload(
                      'http://{addr_a}/redir-cross',
                      '{dest2}',
                      {{
                        cookies: 'sid=super-secret',
                        headers: {{ Authorization: 'Bearer secret-token', Accept: 'text/plain' }},
                        allowHttpUrl: () => true,
                      }}
                    );
                    return {{ blocked, allowed }};
                  }},
                }});
                "#,
                dest1 = dl_root.join("blocked.bin").to_string_lossy().replace('\\', "/"),
                dest2 = dl_root.join("allowed.bin").to_string_lossy().replace('\\', "/"),
            ),
        )
        .unwrap();

        let cfg = Arc::new(
            WebCliBuilder::new()
                .js_pool_size(1)
                .external_adapters_dir(&ext)
                .fs_policy(FsPolicy::Sandbox {
                    root: dl_root.clone(),
                    read_allowlist: vec![],
                })
                .into_config(),
        );
        let snap = Arc::new(
            CatalogSnapshot::build(
                &cfg,
                EmbeddedBundle::load(),
                None,
                vec![dummy_manifest(
                    "dltest",
                    "run",
                    "dltest/run.js",
                    CommandAccess::Read,
                    false,
                )],
            )
            .unwrap(),
        );
        let pool = JsRuntimePool::new(cfg, snap, MockBridge::ok_null()).unwrap();
        let res = pool
            .execute_command(base_exec_req("dltest", "run", Map::new()))
            .await
            .unwrap();

        // 1. Disallowed redirect target was blocked by allowHttpUrl BEFORE hitting server B
        assert_eq!(res.data["blocked"]["success"], json!(false));
        assert_eq!(
            b_secret_hits.load(Ordering::SeqCst),
            0,
            "redirect to disallowed origin must be blocked before fetching target"
        );

        // 2. Cross-origin redirect succeeded while stripping Cookie and Authorization headers
        assert_eq!(res.data["allowed"]["success"], json!(true));
        assert_eq!(
            *b_seen_cookie.lock().unwrap(),
            None,
            "Cookie header must be stripped on cross-origin redirect"
        );
        assert_eq!(
            *b_seen_auth.lock().unwrap(),
            None,
            "Authorization header must be stripped on cross-origin redirect"
        );
        assert_eq!(
            b_seen_accept.lock().unwrap().as_deref(),
            Some("text/plain"),
            "public Accept header should be preserved"
        );

        pool.shutdown();
        srv_a.abort();
        srv_b.abort();
    }

    #[test]
    fn sanitize_lone_surrogate_escapes_preserves_valid_pairs_and_repairs_orphans() {
        let raw = r#"{"ok":true,"data":[{"bio":"hi \ud83d there","low":"\ude80!","pair":"\ud83d\ude80","escaped":"\\ud83d"}]}"#;
        let repaired = sanitize_lone_surrogate_json_escapes(raw);
        let env: JsExecEnvelope = serde_json::from_str(&repaired).expect("valid runner envelope");
        assert!(env.ok);
        let arr = env.data.unwrap();
        assert_eq!(arr[0]["bio"], "hi \u{fffd} there");
        assert_eq!(arr[0]["low"], "\u{fffd}!");
        assert_eq!(arr[0]["pair"], "🚀");
        assert_eq!(arr[0]["escaped"], "\\ud83d");
    }
}
