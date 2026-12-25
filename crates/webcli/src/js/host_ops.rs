use crate::config::{BridgeCommandRequest, BrowserCommandBridge, FsPolicy, WebCliConfig};
use crate::error::WebCliError;
use crate::js::expr_sandbox::SyncExprSandbox;
use crate::js::intl;
use crate::js::node_crypto;
use crate::js::node_fs::{self, FdTable, FsOpRequest};
use crate::js::node_net::{self, FetchRequestPayload, HttpDownloadRequest, HttpsGetRequest};
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine;
use rquickjs::function::Async;
use rquickjs::{Ctx, Function, Result as QResult, Value};
use serde_json::{json, Value as JsonValue};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

pub const BOOTSTRAP_JS: &str = include_str!("bootstrap.js");

/// Per-invocation mutable context shared between Rust host ops and the active JS execution.
pub struct InvocationContext {
    pub invocation_id: u64,
    pub run_id: String,
    pub warnings: Mutex<Vec<String>>,
    pub captured_article: Mutex<Option<JsonValue>>,
    pub fs_policy: FsPolicy,
    pub state_dir: PathBuf,
    pub external_adapters_dir: Option<PathBuf>,
    pub upstream_cache_dir: PathBuf,
    pub env: HashMap<String, String>,
    pub capture_article_in_memory: bool,
    pub site: Mutex<String>,
    pub command: Mutex<String>,
    pub bridge_override: Option<Arc<dyn BrowserCommandBridge>>,
}

impl InvocationContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        invocation_id: u64,
        run_id: String,
        fs_policy: FsPolicy,
        state_dir: PathBuf,
        external_adapters_dir: Option<PathBuf>,
        upstream_cache_dir: PathBuf,
        env: HashMap<String, String>,
        capture_article_in_memory: bool,
    ) -> Self {
        Self {
            invocation_id,
            run_id,
            warnings: Mutex::new(Vec::new()),
            captured_article: Mutex::new(None),
            fs_policy,
            state_dir,
            external_adapters_dir,
            upstream_cache_dir,
            env,
            capture_article_in_memory,
            site: Mutex::new(String::new()),
            command: Mutex::new(String::new()),
            bridge_override: None,
        }
    }

    pub fn with_bridge_override(
        mut self,
        bridge_override: Option<Arc<dyn BrowserCommandBridge>>,
    ) -> Self {
        self.bridge_override = bridge_override;
        self
    }

    pub fn from_config(
        config: &WebCliConfig,
        invocation_id: u64,
        run_id: String,
        capture_article_in_memory: bool,
    ) -> Self {
        Self::new(
            invocation_id,
            run_id,
            config.fs_policy.clone(),
            config.state_dir.clone(),
            config.external_adapters_dir.clone(),
            config.upstream_cache_dir.clone(),
            build_sanitized_env(config),
            capture_article_in_memory,
        )
    }

    pub fn set_command_identity(&self, site: &str, command: &str) {
        *self.site.lock().unwrap() = site.to_string();
        *self.command.lock().unwrap() = command.to_string();
    }

    pub fn push_warning(&self, msg: String) {
        self.warnings.lock().unwrap().push(msg);
    }

    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *self.warnings.lock().unwrap())
    }

    pub fn set_captured_article(&self, val: JsonValue) {
        *self.captured_article.lock().unwrap() = Some(val);
    }

    pub fn take_captured_article(&self) -> Option<JsonValue> {
        self.captured_article.lock().unwrap().take()
    }
}

/// Builds the sanitized `process.env` map: ONLY `env_overrides` + `env_allowlist` from host env.
/// Never leaks host secrets (LLM keys, AWS tokens, etc.).
pub fn build_sanitized_env(config: &WebCliConfig) -> HashMap<String, String> {
    let mut env = HashMap::new();
    for key in &config.env_allowlist {
        if let Ok(val) = std::env::var(key) {
            env.insert(key.clone(), val);
        }
    }
    for (k, v) in &config.env_overrides {
        env.insert(k.clone(), v.clone());
    }
    env
}

/// Worker-local host state attached to an `AsyncContext`.
/// The active `InvocationContext` slot is swapped before/after each invocation so late callbacks
/// from an expired invocation cannot leak into the next call.
pub struct WorkerHostState {
    pub config: Arc<WebCliConfig>,
    pub bridge: Arc<dyn BrowserCommandBridge>,
    pub active_invocation: Mutex<Option<Arc<InvocationContext>>>,
    pub fds: FdTable,
    pub expr_sandbox: RefCell<Option<SyncExprSandbox>>,
}

// WorkerHostState lives exclusively on its dedicated OS worker thread, wrapped in Arc for
// async host-op futures running on that thread's LocalSet.
unsafe impl Send for WorkerHostState {}
unsafe impl Sync for WorkerHostState {}

impl WorkerHostState {
    pub fn new(
        config: Arc<WebCliConfig>,
        bridge: Arc<dyn BrowserCommandBridge>,
    ) -> Result<Self, WebCliError> {
        let sandbox = SyncExprSandbox::new()?;
        Ok(Self {
            config,
            bridge,
            active_invocation: Mutex::new(None),
            fds: FdTable::new(),
            expr_sandbox: RefCell::new(Some(sandbox)),
        })
    }

    pub fn set_invocation(&self, inv: Option<Arc<InvocationContext>>) {
        *self.active_invocation.lock().unwrap() = inv;
    }

    pub fn current_invocation(&self) -> Arc<InvocationContext> {
        if let Some(inv) = self.active_invocation.lock().unwrap().as_ref() {
            return Arc::clone(inv);
        }
        Arc::new(InvocationContext::from_config(
            &self.config,
            0,
            format!("run_w{}", uuid::Uuid::new_v4().simple()),
            false,
        ))
    }
}

fn rewrite_url_for_mock(base: &str, raw_url: &str) -> String {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    let Some(host) = parsed.host_str() else {
        return raw_url.to_string();
    };
    if host == "127.0.0.1" || host == "localhost" || host == "::1" {
        return raw_url.to_string();
    }
    let base_trimmed = base.trim_end_matches('/');
    let mut rewritten = format!("{base_trimmed}/__host/{host}{}", parsed.path());
    if let Some(q) = parsed.query() {
        rewritten.push('?');
        rewritten.push_str(q);
    }
    rewritten
}

/// Installs all Rust host callbacks and executes `bootstrap.js` on a QuickJS `Ctx`.
pub fn install_globals(ctx: &Ctx<'_>, state: Arc<WorkerHostState>) -> QResult<()> {
    let globals = ctx.globals();

    // __webcli_get_env() -> JSON string of sanitized process.env
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_get_env",
            Function::new(ctx.clone(), move || -> String {
                let env = build_sanitized_env(&st.config);
                serde_json::to_string(&env).unwrap_or_else(|_| "{}".to_string())
            })?,
        )?;
    }

    // __webcli_get_process_info()
    globals.set(
        "__webcli_get_process_info",
        Function::new(ctx.clone(), || -> String {
            let platform = match std::env::consts::OS {
                "macos" => "darwin",
                "windows" => "win32",
                other => other,
            };
            let arch = match std::env::consts::ARCH {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                other => other,
            };
            json!({
                "platform": platform,
                "arch": arch,
                "pid": 0,
            })
            .to_string()
        })?,
    )?;

    // __webcli_cwd()
    globals.set(
        "__webcli_cwd",
        Function::new(ctx.clone(), || -> String {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "/".to_string())
        })?,
    )?;

    // __webcli_os_info() -> { homedir, tmpdir, platform }
    globals.set(
        "__webcli_os_info",
        Function::new(ctx.clone(), || -> String {
            let homedir = dirs::home_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".to_string());
            let tmpdir = std::env::temp_dir().to_string_lossy().into_owned();
            let platform = match std::env::consts::OS {
                "macos" => "darwin",
                "windows" => "win32",
                other => other,
            };
            json!({ "homedir": homedir, "tmpdir": tmpdir, "platform": platform }).to_string()
        })?,
    )?;

    // __webcli_log(level, msg)
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_log",
            Function::new(ctx.clone(), move |level: String, msg: String| {
                let inv_opt = st.active_invocation.lock().unwrap().clone();
                match level.as_str() {
                    "warn" => {
                        tracing::warn!(target: "webcli::js", "{msg}");
                        if let Some(inv) = inv_opt {
                            inv.push_warning(msg);
                        }
                    }
                    "error" => {
                        tracing::error!(target: "webcli::js", "{msg}");
                        if let Some(inv) = inv_opt {
                            inv.push_warning(msg);
                        }
                    }
                    "info" => tracing::debug!(target: "webcli::js", "{msg}"),
                    _ => tracing::trace!(target: "webcli::js", "{msg}"),
                }
            })?,
        )?;
    }

    // __webcli_capture_article(json_str) -> stores in active invocation capture slot
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_capture_article",
            Function::new(ctx.clone(), move |json_str: String| {
                if let Some(inv) = st.active_invocation.lock().unwrap().as_ref() {
                    if let Ok(val) = serde_json::from_str::<JsonValue>(&json_str) {
                        inv.set_captured_article(val);
                    }
                }
            })?,
        )?;
    }

    // __webcli_should_capture_article_in_memory() -> bool
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_should_capture_article_in_memory",
            Function::new(ctx.clone(), move || -> bool {
                let inv = st.current_invocation();
                matches!(inv.fs_policy, FsPolicy::NoDiskIo) || inv.capture_article_in_memory
            })?,
        )?;
    }

    // __webcli_parse_url(input, base) -> JSON
    globals.set(
        "__webcli_parse_url",
        Function::new(ctx.clone(), |input: String, base: String| -> String {
            let parsed = if base.is_empty() {
                Url::parse(&input)
            } else {
                Url::parse(&base).and_then(|b| b.join(&input))
            };
            match parsed {
                Ok(u) => {
                    let protocol = format!("{}:", u.scheme());
                    let hostname = u.host_str().unwrap_or("").to_string();
                    let port = u.port().map(|p| p.to_string()).unwrap_or_default();
                    let pathname = u.path().to_string();
                    let search = u.query().map(|q| format!("?{q}")).unwrap_or_default();
                    let hash = u.fragment().map(|f| format!("#{f}")).unwrap_or_default();
                    let origin = u.origin().ascii_serialization();
                    json!({
                        "ok": true,
                        "protocol": protocol,
                        "username": u.username(),
                        "password": u.password().unwrap_or(""),
                        "hostname": hostname,
                        "port": port,
                        "pathname": pathname,
                        "search": search,
                        "hash": hash,
                        "origin": origin,
                    })
                    .to_string()
                }
                Err(e) => json!({ "ok": false, "error": e.to_string() }).to_string(),
            }
        })?,
    )?;

    // __webcli_decode_bytes(b64, label, fatal, ignore_bom) -> JSON
    globals.set(
        "__webcli_decode_bytes",
        Function::new(
            ctx.clone(),
            |b64: String, label: String, fatal: bool, ignore_bom: bool| -> String {
                let bytes = match B64_STD.decode(&b64) {
                    Ok(b) => b,
                    Err(e) => {
                        return json!({ "ok": false, "error": format!("base64 decode: {e}") })
                            .to_string();
                    }
                };
                let Some(enc) = encoding_rs::Encoding::for_label(label.trim().as_bytes()) else {
                    return json!({ "ok": false, "error": format!("Unsupported encoding: {label}") })
                        .to_string();
                };
                let mut decoder = if ignore_bom {
                    enc.new_decoder_without_bom_handling()
                } else {
                    enc.new_decoder_with_bom_removal()
                };
                let mut out = String::with_capacity(
                    decoder
                        .max_utf8_buffer_length(bytes.len())
                        .unwrap_or(bytes.len() * 3),
                );
                if fatal {
                    let (res, _read) = decoder.decode_to_string_without_replacement(&bytes, &mut out, true);
                    match res {
                        encoding_rs::DecoderResult::InputEmpty => {
                            json!({ "ok": true, "text": out }).to_string()
                        }
                        encoding_rs::DecoderResult::Malformed(_, _) => {
                            json!({ "ok": false, "error": "The encoded data was not valid for encoding" }).to_string()
                        }
                        encoding_rs::DecoderResult::OutputFull => {
                            json!({ "ok": false, "error": "Decoder output buffer full" }).to_string()
                        }
                    }
                } else {
                    let cow = if ignore_bom {
                        enc.decode_without_bom_handling(&bytes).0
                    } else {
                        enc.decode(&bytes).0
                    };
                    json!({ "ok": true, "text": cow.as_ref() }).to_string()
                }
            },
        )?,
    )?;

    // __webcli_sleep(ms) -> Promise<void>
    globals.set(
        "__webcli_sleep",
        Function::new(
            ctx.clone(),
            Async(|ms: f64| async move {
                let clamped = if ms.is_finite() && ms > 0.0 {
                    ms.min(86_400_000.0) as u64
                } else {
                    0
                };
                tokio::time::sleep(Duration::from_millis(clamped)).await;
            }),
        )?,
    )?;

    // __webcli_fetch(payload_json) -> Promise<string>
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_fetch",
            Function::new(
                ctx.clone(),
                Async(move |payload_json: String| {
                    let rewrite = st.config.http_rewrite_base.clone();
                    async move {
                        let mut req: FetchRequestPayload = match serde_json::from_str(&payload_json) {
                            Ok(r) => r,
                            Err(e) => {
                                return json!({ "ok": false, "errorName": "TypeError", "error": e.to_string() }).to_string();
                            }
                        };
                        if let Some(ref base) = rewrite {
                            req.url = rewrite_url_for_mock(base, &req.url);
                        }
                        let resp = node_net::execute_fetch(req).await;
                        serde_json::to_string(&resp).unwrap_or_else(|_| r#"{"ok":false}"#.to_string())
                    }
                }),
            )?,
        )?;
    }

    // __webcli_https_get(payload_json) -> Promise<string>
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_https_get",
            Function::new(
                ctx.clone(),
                Async(move |payload_json: String| {
                    let rewrite = st.config.http_rewrite_base.clone();
                    async move {
                        let mut req: HttpsGetRequest = match serde_json::from_str(&payload_json) {
                            Ok(r) => r,
                            Err(e) => {
                                return json!({ "ok": false, "error": e.to_string() }).to_string();
                            }
                        };
                        if let Some(ref base) = rewrite {
                            req.url = rewrite_url_for_mock(base, &req.url);
                        }
                        let resp = node_net::execute_https_get(req).await;
                        serde_json::to_string(&resp).unwrap_or_else(|_| r#"{"ok":false}"#.to_string())
                    }
                }),
            )?,
        )?;
    }

    // __webcli_http_download(payload_json) -> Promise<string>
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_http_download",
            Function::new(
                ctx.clone(),
                Async(move |payload_json: String| {
                    let st = Arc::clone(&st);
                    async move {
                        let req: HttpDownloadRequest = match serde_json::from_str(&payload_json) {
                            Ok(r) => r,
                            Err(e) => {
                                return json!({ "success": false, "size": 0, "error": e.to_string() }).to_string();
                            }
                        };
                        let inv = st.current_invocation();
                        let res = node_net::execute_http_download(&inv, req).await;
                        serde_json::to_string(&res)
                            .unwrap_or_else(|_| r#"{"success":false,"size":0}"#.to_string())
                    }
                }),
            )?,
        )?;
    }

    // __webcli_fs_op(payload_json) -> string
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_fs_op",
            Function::new(ctx.clone(), move |payload_json: String| -> String {
                let req: FsOpRequest = match serde_json::from_str(&payload_json) {
                    Ok(r) => r,
                    Err(e) => {
                        return json!({ "ok": false, "code": "EINVAL", "error": e.to_string() })
                            .to_string();
                    }
                };
                let inv = st.current_invocation();
                let resp = node_fs::execute_fs_op(&inv, &st.fds, req);
                serde_json::to_string(&resp).unwrap_or_else(|_| r#"{"ok":false}"#.to_string())
            })?,
        )?;
    }

    // Crypto host ops
    globals.set(
        "__webcli_crypto_uuid",
        Function::new(ctx.clone(), node_crypto::random_uuid)?,
    )?;
    globals.set(
        "__webcli_crypto_random_bytes",
        Function::new(ctx.clone(), |len: usize| -> String {
            match node_crypto::random_bytes(len) {
                Ok(b) => B64_STD.encode(&b),
                Err(_) => String::new(),
            }
        })?,
    )?;
    globals.set(
        "__webcli_crypto_hash",
        Function::new(ctx.clone(), |algo: String, data_b64: String| -> String {
            let data = match B64_STD.decode(&data_b64) {
                Ok(b) => b,
                Err(e) => return json!({ "ok": false, "error": e.to_string() }).to_string(),
            };
            match node_crypto::hash_bytes(&algo, &data) {
                Ok(out) => json!({ "ok": true, "base64": B64_STD.encode(&out) }).to_string(),
                Err(e) => json!({ "ok": false, "error": e }).to_string(),
            }
        })?,
    )?;
    globals.set(
        "__webcli_crypto_hmac",
        Function::new(
            ctx.clone(),
            |algo: String, key_b64: String, data_b64: String| -> String {
                let key = match B64_STD.decode(&key_b64) {
                    Ok(b) => b,
                    Err(e) => return json!({ "ok": false, "error": e.to_string() }).to_string(),
                };
                let data = match B64_STD.decode(&data_b64) {
                    Ok(b) => b,
                    Err(e) => return json!({ "ok": false, "error": e.to_string() }).to_string(),
                };
                match node_crypto::hmac_bytes(&algo, &key, &data) {
                    Ok(out) => json!({ "ok": true, "base64": B64_STD.encode(&out) }).to_string(),
                    Err(e) => json!({ "ok": false, "error": e }).to_string(),
                }
            },
        )?,
    )?;

    // Intl host ops
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_intl_default_tz",
            Function::new(ctx.clone(), move || -> String {
                let tz_override = st
                    .config
                    .env_overrides
                    .get("TZ")
                    .map(String::as_str);
                intl::system_timezone(tz_override)
            })?,
        )?;
    }
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_intl_format",
            Function::new(
                ctx.clone(),
                move |epoch_ms: f64, options_json: String| -> String {
                    let default_tz = intl::system_timezone(
                        st.config.env_overrides.get("TZ").map(String::as_str),
                    );
                    match intl::format_datetime(epoch_ms, &options_json, &default_tz) {
                        Ok(res) => json!({
                            "ok": true,
                            "formatted": res.formatted,
                            "parts": res.parts,
                            "resolvedTimeZone": res.resolved_time_zone,
                        })
                        .to_string(),
                        Err(e) => json!({ "ok": false, "error": e }).to_string(),
                    }
                },
            )?,
        )?;
    }
    globals.set(
        "__webcli_locale_compare",
        Function::new(
            ctx.clone(),
            |a: String, b: String, numeric: bool, case_insensitive: bool| -> i32 {
                intl::locale_compare(&a, &b, numeric, case_insensitive)
            },
        )?,
    )?;

    // __webcli_eval_expr(expr, bindings_json, fresh_realm) -> JSON { hasValue, json? }
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_eval_expr",
            Function::new(
                ctx.clone(),
                move |expr: String, bindings_json: String, fresh_realm: bool| -> String {
                    let mut guard = st.expr_sandbox.borrow_mut();
                    let Some(sb) = guard.as_mut() else {
                        return r#"{"hasValue":false}"#.to_string();
                    };
                    match sb.eval(&expr, &bindings_json, fresh_realm) {
                        Ok(Some(json_str)) => {
                            json!({ "hasValue": true, "json": json_str }).to_string()
                        }
                        _ => r#"{"hasValue":false}"#.to_string(),
                    }
                },
            )?,
        )?;
    }

    // __webcli_send_command(action, params_json) -> Promise<string>
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_send_command",
            Function::new(
                ctx.clone(),
                Async(move |action: String, params_json: String| {
                    let st = Arc::clone(&st);
                    async move {
                        let payload: JsonValue = serde_json::from_str(&params_json)
                            .unwrap_or_else(|_| json!({}));

                        // Enforce FsPolicy on browser file-input actions before hitting bridge
                        let inv = st.current_invocation();
                        if action == "set-file-input"
                            || (action == "cdp"
                                && payload.get("cdpMethod").and_then(|v| v.as_str())
                                    == Some("DOM.setFileInputFiles"))
                        {
                            let files = if action == "set-file-input" {
                                payload.get("files").and_then(|v| v.as_array())
                            } else {
                                payload
                                    .get("cdpParams")
                                    .and_then(|p| p.get("files"))
                                    .and_then(|v| v.as_array())
                            };
                            if let Some(arr) = files {
                                for f in arr {
                                    if let Some(path_str) = f.as_str() {
                                        if let Err(WebCliError::DiskAccessDenied { path, op }) =
                                            node_fs::resolve_and_check_path(&inv, path_str, false)
                                        {
                                            return json!({
                                                "ok": false,
                                                "errorKind": "DiskAccessDenied",
                                                "path": path,
                                                "op": op,
                                                "error": format!("Disk access denied for {op} on '{path}'"),
                                            })
                                            .to_string();
                                        }
                                    }
                                }
                            }
                        }

                        const EXTENSION_OP_TIMEOUT_MARGIN_MS: u64 = 15_000;
                        let base_ms = payload
                            .get("timeout")
                            .and_then(|v| {
                                v.as_u64().or_else(|| {
                                    v.as_f64()
                                        .filter(|f| f.is_finite() && *f > 0.0)
                                        .map(|f| f.ceil() as u64)
                                })
                            })
                            .filter(|&s| s > 0)
                            .map(|s| s.saturating_mul(1_000))
                            .unwrap_or_else(|| st.config.command_timeout.as_millis() as u64);
                        let op_timeout_ms = payload
                            .get("timeoutMs")
                            .and_then(|v| {
                                v.as_u64().or_else(|| {
                                    v.as_f64()
                                        .filter(|f| f.is_finite() && *f > 0.0)
                                        .map(|f| f.ceil() as u64)
                                })
                            })
                            .filter(|&ms| ms > 0);
                        let timeout_ms = Some(match op_timeout_ms {
                            Some(op_ms) if action == "slot-acquire" => op_ms,
                            Some(op_ms) => {
                                base_ms.max(op_ms.saturating_add(EXTENSION_OP_TIMEOUT_MARGIN_MS))
                            }
                            None => base_ms,
                        });
                        let req = BridgeCommandRequest {
                            action,
                            payload,
                            timeout_ms,
                        };
                        let active_bridge = inv.bridge_override.as_ref().unwrap_or(&st.bridge);
                        match active_bridge.send_command(req).await {
                            Ok(resp) => json!({
                                "ok": true,
                                "data": resp.data,
                                "page": resp.page,
                            })
                            .to_string(),
                            Err(err) => serialize_bridge_error(err).to_string(),
                        }
                    }
                }),
            )?,
        )?;
    }

    // __webcli_unsupported_capability(reason) -> throws tagged error
    {
        let st = Arc::clone(&state);
        globals.set(
            "__webcli_unsupported_capability",
            Function::new(ctx.clone(), move |reason: String| -> String {
                let inv = st.current_invocation();
                let site = inv.site.lock().unwrap().clone();
                let command = inv.command.lock().unwrap().clone();
                json!({ "site": site, "command": command, "reason": reason }).to_string()
            })?,
        )?;
    }

    // Execute bootstrap.js
    let _: Value = ctx.eval(BOOTSTRAP_JS)?;
    Ok(())
}

fn serialize_bridge_error(err: WebCliError) -> JsonValue {
    match err {
        WebCliError::SessionBusy {
            session,
            holder_command,
            hint,
        } => json!({
            "ok": false,
            "errorKind": "SessionBusy",
            "code": "session_busy",
            "session": session,
            "holderCommand": holder_command,
            "hint": hint,
            "error": format!("Session '{session}' is busy"),
        }),
        WebCliError::BrowserConnect {
            kind,
            message,
            hint,
        } => json!({
            "ok": false,
            "errorKind": "BrowserConnect",
            "code": "BROWSER_CONNECT",
            "connectKind": kind,
            "hint": hint,
            "error": message,
        }),
        WebCliError::UnknownOutcome { code, message } => json!({
            "ok": false,
            "errorKind": "UnknownOutcome",
            "code": code,
            "error": message,
        }),
        WebCliError::Timeout {
            label,
            seconds,
            outcome_unknown,
        } => json!({
            "ok": false,
            "errorKind": "Timeout",
            "code": if outcome_unknown { "command_result_unknown" } else { "TIMEOUT" },
            "label": label,
            "seconds": seconds,
            "outcomeUnknown": outcome_unknown,
            "error": format!("{label} timed out after {seconds}s"),
        }),
        WebCliError::DiskAccessDenied { path, op } => json!({
            "ok": false,
            "errorKind": "DiskAccessDenied",
            "path": path,
            "op": op,
            "error": format!("Disk access denied for {op} on '{path}'"),
        }),
        WebCliError::UnsupportedCapability {
            site,
            command,
            reason,
        } => json!({
            "ok": false,
            "errorKind": "CommandExecution",
            "code": "unsupported_capability",
            "site": site,
            "command": command,
            "error": format!("unsupported capability for '{site}/{command}': {reason}"),
        }),
        WebCliError::CommandExecution {
            code,
            message,
            hint,
        } => json!({
            "ok": false,
            "errorKind": "CommandExecution",
            "code": code,
            "hint": hint,
            "error": message,
        }),
        other => json!({
            "ok": false,
            "errorKind": "Other",
            "code": "COMMAND_EXEC",
            "error": other.to_string(),
        }),
    }
}

/// Returns ESM source for any `node:*` builtin or the 5 bare builtins
/// (`fs`, `path`, `os`, `http`, `child_process`).
/// EVERY builtin module exports BOTH named exports AND `export default` aggregate object.
pub fn builtin_node_module_source(specifier: &str) -> Option<&'static str> {
    let canonical = match specifier {
        "fs" => "node:fs",
        "path" => "node:path",
        "os" => "node:os",
        "http" => "node:http",
        "child_process" => "node:child_process",
        other => other,
    };

    match canonical {
        "node:fs" => Some(NODE_FS_JS),
        "node:fs/promises" => Some(NODE_FS_PROMISES_JS),
        "node:path" => Some(NODE_PATH_JS),
        "node:os" => Some(NODE_OS_JS),
        "node:crypto" => Some(NODE_CRYPTO_JS),
        "node:https" => Some(NODE_HTTPS_JS),
        "node:http" => Some(NODE_HTTP_JS),
        "node:child_process" => Some(NODE_CHILD_PROCESS_JS),
        "node:url" => Some(NODE_URL_JS),
        "node:module" => Some(NODE_MODULE_JS),
        "node:async_hooks" => Some(NODE_ASYNC_HOOKS_JS),
        "node:stream" => Some(NODE_STREAM_JS),
        "node:stream/promises" => Some(NODE_STREAM_PROMISES_JS),
        "node:buffer" => Some(NODE_BUFFER_JS),
        "node:events" => Some(NODE_EVENTS_JS),
        "node:util" => Some(NODE_UTIL_JS),
        _ => None,
    }
}

const NODE_FS_JS: &str = r#"
export const constants = {
  F_OK: 0,
  R_OK: 4,
  W_OK: 2,
  X_OK: 1,
  O_RDONLY: 0,
  O_WRONLY: 1,
  O_RDWR: 2,
  O_CREAT: 64,
  O_EXCL: 128,
  O_TRUNC: 512,
  O_APPEND: 1024,
  COPYFILE_EXCL: 1,
};

function makeFsError(res) {
  const err = new Error(res.error || 'FS error');
  if (res.code) err.code = res.code;
  if (res.diskDenied) {
    err.__webcliDiskDenied = true;
    err.deniedPath = res.deniedPath;
    err.deniedOp = res.deniedOp;
  }
  return err;
}

function callFs(payload) {
  const res = JSON.parse(globalThis.__webcli_fs_op(JSON.stringify(payload)));
  if (!res.ok) throw makeFsError(res);
  return res.value;
}

function wrapStat(raw) {
  if (!raw) return undefined;
  return {
    size: raw.size,
    mode: raw.mode,
    mtimeMs: raw.mtimeMs,
    atimeMs: raw.atimeMs,
    ctimeMs: raw.ctimeMs,
    birthtimeMs: raw.birthtimeMs,
    mtime: new Date(raw.mtimeMs),
    atime: new Date(raw.atimeMs),
    ctime: new Date(raw.ctimeMs),
    birthtime: new Date(raw.birthtimeMs),
    isFile() { return !!raw.isFile; },
    isDirectory() { return !!raw.isDirectory; },
    isSymbolicLink() { return !!raw.isSymbolicLink; },
    isBlockDevice() { return false; },
    isCharacterDevice() { return false; },
    isFIFO() { return false; },
    isSocket() { return false; },
  };
}

function parseFlags(flags) {
  if (typeof flags === 'number') return flags;
  switch (String(flags || 'r')) {
    case 'r': return constants.O_RDONLY;
    case 'r+': return constants.O_RDWR;
    case 'w': return constants.O_WRONLY | constants.O_CREAT | constants.O_TRUNC;
    case 'wx': return constants.O_WRONLY | constants.O_CREAT | constants.O_TRUNC | constants.O_EXCL;
    case 'w+': return constants.O_RDWR | constants.O_CREAT | constants.O_TRUNC;
    case 'a': return constants.O_WRONLY | constants.O_CREAT | constants.O_APPEND;
    case 'ax': return constants.O_WRONLY | constants.O_CREAT | constants.O_APPEND | constants.O_EXCL;
    case 'a+': return constants.O_RDWR | constants.O_CREAT | constants.O_APPEND;
    default: return constants.O_RDONLY;
  }
}

function encodeWritePayload(data, options) {
  const enc = typeof options === 'string' ? options : options?.encoding;
  const mode = typeof options === 'object' && options ? options.mode : undefined;
  if (data instanceof Uint8Array) {
    return { dataBase64: globalThis.__webcli_bytes_to_b64(data, false), mode };
  }
  if (ArrayBuffer.isView(data)) {
    return { dataBase64: globalThis.__webcli_bytes_to_b64(new Uint8Array(data.buffer, data.byteOffset, data.byteLength), false), mode };
  }
  const str = String(data);
  if (enc && enc !== 'utf8' && enc !== 'utf-8') {
    const buf = Buffer.from(str, enc);
    return { dataBase64: globalThis.__webcli_bytes_to_b64(buf, false), mode };
  }
  return { dataUtf8: str, mode };
}

export function existsSync(p) {
  return !!callFs({ op: 'exists', path: String(p) });
}
export function accessSync(p, mode) {
  callFs({ op: 'access', path: String(p), mode });
}
export function statSync(p, options) {
  const val = callFs({ op: 'stat', path: String(p), throwIfNoEntry: options?.throwIfNoEntry });
  return wrapStat(val);
}
export function lstatSync(p, options) {
  const val = callFs({ op: 'lstat', path: String(p), throwIfNoEntry: options?.throwIfNoEntry });
  return wrapStat(val);
}
export function realpathSync(p) {
  return callFs({ op: 'realpath', path: String(p) });
}
export function readdirSync(p) {
  return callFs({ op: 'readdir', path: String(p) });
}
export function readFileSync(p, options) {
  const encoding = typeof options === 'string' ? options : options?.encoding;
  const val = callFs({ op: 'readFile', path: String(p), encoding: encoding || undefined });
  if (encoding) return val.text;
  return Buffer.from(globalThis.__webcli_b64_to_bytes(val.base64));
}
export function writeFileSync(target, data, options) {
  const extra = encodeWritePayload(data, options);
  if (typeof target === 'number') {
    callFs({ op: 'writeFile', fd: target, ...extra });
  } else {
    callFs({ op: 'writeFile', path: String(target), ...extra });
  }
}
export function appendFileSync(target, data, options) {
  const extra = encodeWritePayload(data, options);
  if (typeof target === 'number') {
    callFs({ op: 'appendFile', fd: target, ...extra });
  } else {
    callFs({ op: 'appendFile', path: String(target), ...extra });
  }
}
export function mkdirSync(p, options) {
  const recursive = typeof options === 'object' && options ? !!options.recursive : false;
  return callFs({ op: 'mkdir', path: String(p), recursive });
}
export function mkdtempSync(prefix) {
  return callFs({ op: 'mkdtemp', path: String(prefix) });
}
export function copyFileSync(src, dest) {
  callFs({ op: 'copyFile', path: String(src), dest: String(dest) });
}
export function renameSync(src, dest) {
  callFs({ op: 'rename', path: String(src), dest: String(dest) });
}
export function linkSync(src, dest) {
  callFs({ op: 'link', path: String(src), dest: String(dest) });
}
export function unlinkSync(p) {
  callFs({ op: 'unlink', path: String(p) });
}
export function rmdirSync(p, options) {
  callFs({ op: 'rmdir', path: String(p), recursive: !!options?.recursive });
}
export function rmSync(p, options) {
  callFs({ op: 'rm', path: String(p), recursive: !!options?.recursive, force: !!options?.force });
}
export function chmodSync(p, mode) {
  callFs({ op: 'chmod', path: String(p), mode: Number(mode) });
}
export function fchmodSync(fd, mode) {
  callFs({ op: 'fchmod', fd: Number(fd), mode: Number(mode) });
}
export function openSync(p, flags = 'r', mode) {
  return callFs({ op: 'open', path: String(p), flags: parseFlags(flags), mode });
}
export function readSync(fd, buffer, offset = 0, length = buffer.length, position = null) {
  const val = callFs({
    op: 'read',
    fd: Number(fd),
    length: Number(length),
    position: position === null || position === undefined ? undefined : Number(position),
  });
  const bytes = globalThis.__webcli_b64_to_bytes(val.base64);
  buffer.set(bytes, offset);
  return val.bytesRead;
}
export function closeSync(fd) {
  callFs({ op: 'close', fd: Number(fd) });
}
export function createWriteStream(p) {
  const chunks = [];
  return {
    path: String(p),
    write(chunk) { chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)); return true; },
    end(chunk) {
      if (chunk !== undefined) this.write(chunk);
      writeFileSync(p, Buffer.concat(chunks));
    },
  };
}

export const promises = {
  constants,
  async access(p, mode) { return accessSync(p, mode); },
  async stat(p, options) { return statSync(p, options); },
  async lstat(p, options) { return lstatSync(p, options); },
  async realpath(p) { return realpathSync(p); },
  async readdir(p) { return readdirSync(p); },
  async readFile(p, options) { return readFileSync(p, options); },
  async writeFile(p, data, options) { return writeFileSync(p, data, options); },
  async appendFile(p, data, options) { return appendFileSync(p, data, options); },
  async mkdir(p, options) { return mkdirSync(p, options); },
  async mkdtemp(prefix) { return mkdtempSync(prefix); },
  async copyFile(src, dest) { return copyFileSync(src, dest); },
  async rename(src, dest) { return renameSync(src, dest); },
  async link(src, dest) { return linkSync(src, dest); },
  async unlink(p) { return unlinkSync(p); },
  async rmdir(p, options) { return rmdirSync(p, options); },
  async rm(p, options) { return rmSync(p, options); },
  async chmod(p, mode) { return chmodSync(p, mode); },
  async open(p, flags = 'r', mode) {
    const fd = openSync(p, flags, mode);
    return {
      fd,
      async read(buffer, offset, length, position) {
        const bytesRead = readSync(fd, buffer, offset, length, position);
        return { bytesRead, buffer };
      },
      async writeFile(data, options) { return writeFileSync(fd, data, options); },
      async chmod(m) { return fchmodSync(fd, m); },
      async close() { return closeSync(fd); },
    };
  },
};

const fsDefault = {
  constants,
  existsSync,
  accessSync,
  statSync,
  lstatSync,
  realpathSync,
  readdirSync,
  readFileSync,
  writeFileSync,
  appendFileSync,
  mkdirSync,
  mkdtempSync,
  copyFileSync,
  renameSync,
  linkSync,
  unlinkSync,
  rmdirSync,
  rmSync,
  chmodSync,
  fchmodSync,
  openSync,
  readSync,
  closeSync,
  createWriteStream,
  promises,
};
export default fsDefault;
"#;

const NODE_FS_PROMISES_JS: &str = r#"
import { promises as p, constants } from 'node:fs';
export { constants };
export const access = p.access;
export const stat = p.stat;
export const lstat = p.lstat;
export const realpath = p.realpath;
export const readdir = p.readdir;
export const readFile = p.readFile;
export const writeFile = p.writeFile;
export const appendFile = p.appendFile;
export const mkdir = p.mkdir;
export const mkdtemp = p.mkdtemp;
export const copyFile = p.copyFile;
export const rename = p.rename;
export const link = p.link;
export const unlink = p.unlink;
export const rmdir = p.rmdir;
export const rm = p.rm;
export const chmod = p.chmod;
export const open = p.open;
export default p;
"#;

const NODE_PATH_JS: &str = r#"
export const sep = '/';
export const delimiter = ':';

function normalizeParts(parts, allowAboveRoot) {
  const res = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (res.length > 0 && res[res.length - 1] !== '..') res.pop();
      else if (allowAboveRoot) res.push('..');
    } else {
      res.push(part);
    }
  }
  return res;
}

export function isAbsolute(p) {
  return typeof p === 'string' && p.startsWith('/');
}

export function normalize(p) {
  if (!p) return '.';
  const s = String(p);
  const abs = s.startsWith('/');
  const trailing = s.endsWith('/');
  const parts = normalizeParts(s.split('/'), !abs);
  let out = (abs ? '/' : '') + parts.join('/');
  if (!out) out = abs ? '/' : '.';
  if (trailing && out !== '/' && !out.endsWith('/')) out += '/';
  return out;
}

export function join(...segments) {
  const nonEmpty = segments.filter((s) => typeof s === 'string' && s.length > 0);
  if (nonEmpty.length === 0) return '.';
  return normalize(nonEmpty.join('/'));
}

export function resolve(...segments) {
  let resolved = '';
  let isAbs = false;
  for (let i = segments.length - 1; i >= 0 && !isAbs; i--) {
    const seg = segments[i];
    if (!seg) continue;
    resolved = resolved ? `${seg}/${resolved}` : seg;
    if (seg.startsWith('/')) isAbs = true;
  }
  if (!isAbs) {
    const cwd = globalThis.__webcli_cwd();
    resolved = resolved ? `${cwd}/${resolved}` : cwd;
  }
  const parts = normalizeParts(resolved.split('/'), false);
  return '/' + parts.join('/');
}

export function relative(from, to) {
  const fromAbs = resolve(from);
  const toAbs = resolve(to);
  if (fromAbs === toAbs) return '';
  const fromParts = fromAbs.split('/').filter(Boolean);
  const toParts = toAbs.split('/').filter(Boolean);
  let common = 0;
  while (common < fromParts.length && common < toParts.length && fromParts[common] === toParts[common]) {
    common++;
  }
  const up = new Array(fromParts.length - common).fill('..');
  const down = toParts.slice(common);
  return [...up, ...down].join('/');
}

export function dirname(p) {
  const s = String(p);
  if (!s) return '.';
  const trimmed = s.length > 1 ? s.replace(/\/+$/, '') : s;
  const idx = trimmed.lastIndexOf('/');
  if (idx === -1) return '.';
  if (idx === 0) return '/';
  return trimmed.slice(0, idx);
}

export function basename(p, ext) {
  const s = String(p).replace(/\/+$/, '');
  const idx = s.lastIndexOf('/');
  let base = idx === -1 ? s : s.slice(idx + 1);
  if (ext && base.endsWith(ext)) {
    base = base.slice(0, base.length - ext.length);
  }
  return base;
}

export function extname(p) {
  const base = basename(p);
  const dot = base.lastIndexOf('.');
  if (dot <= 0) return '';
  return base.slice(dot);
}

export function parse(p) {
  const s = String(p);
  const root = s.startsWith('/') ? '/' : '';
  const dir = dirname(s) === '.' && !s.startsWith('.') && !s.includes('/') ? '' : dirname(s);
  const base = basename(s);
  const ext = extname(base);
  const name = ext ? base.slice(0, -ext.length) : base;
  return { root, dir, base, ext, name };
}

export function format(obj) {
  if (!obj) return '';
  const dir = obj.dir || obj.root || '';
  const base = obj.base || `${obj.name || ''}${obj.ext || ''}`;
  if (!dir) return base;
  return dir === obj.root ? `${dir}${base}` : `${dir}/${base}`;
}

export const posix = {
  sep,
  delimiter,
  isAbsolute,
  normalize,
  join,
  resolve,
  relative,
  dirname,
  basename,
  extname,
  parse,
  format,
};

export const win32 = {
  sep: '\\',
  delimiter: ';',
  isAbsolute(p) { return /^(?:[a-zA-Z]:[\\/]|\\\\|\/)/.test(String(p)); },
  normalize(p) { return normalize(String(p).replace(/\\/g, '/')).replace(/\//g, '\\'); },
  join(...args) { return join(...args.map((s) => String(s).replace(/\\/g, '/'))).replace(/\//g, '\\'); },
  resolve(...args) { return resolve(...args.map((s) => String(s).replace(/\\/g, '/'))); },
  relative(a, b) { return relative(String(a).replace(/\\/g, '/'), String(b).replace(/\\/g, '/')); },
  dirname(p) { return dirname(String(p).replace(/\\/g, '/')); },
  basename(p, ext) { return basename(String(p).replace(/\\/g, '/'), ext); },
  extname(p) { return extname(String(p).replace(/\\/g, '/')); },
  parse(p) { return parse(String(p).replace(/\\/g, '/')); },
  format,
};

const pathDefault = { ...posix, posix, win32 };
export default pathDefault;
"#;

const NODE_OS_JS: &str = r#"
function info() {
  return JSON.parse(globalThis.__webcli_os_info());
}
export function homedir() { return info().homedir; }
export function tmpdir() { return info().tmpdir; }
export function platform() { return info().platform; }
export function arch() { return process.arch; }
export function type() {
  const p = platform();
  if (p === 'darwin') return 'Darwin';
  if (p === 'win32') return 'Windows_NT';
  return 'Linux';
}
export const EOL = '\n';

const osDefault = { homedir, tmpdir, platform, arch, type, EOL };
export default osDefault;
"#;

const NODE_CRYPTO_JS: &str = r#"
function toBytes(data, encoding) {
  if (data instanceof Uint8Array) return data;
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  return Buffer.from(String(data), encoding || 'utf8');
}

export function createHash(algorithm) {
  const chunks = [];
  const obj = {
    update(data, inputEncoding) {
      chunks.push(toBytes(data, inputEncoding));
      return obj;
    },
    digest(encoding) {
      const merged = Buffer.concat(chunks);
      const b64 = globalThis.__webcli_bytes_to_b64(merged, false);
      const res = JSON.parse(globalThis.__webcli_crypto_hash(String(algorithm), b64));
      if (!res.ok) throw new Error(res.error || 'Hash failed');
      const out = Buffer.from(globalThis.__webcli_b64_to_bytes(res.base64));
      if (!encoding) return out;
      return out.toString(encoding);
    },
  };
  return obj;
}

export function createHmac(algorithm, key) {
  const keyBytes = toBytes(key, 'utf8');
  const keyB64 = globalThis.__webcli_bytes_to_b64(keyBytes, false);
  const chunks = [];
  const obj = {
    update(data, inputEncoding) {
      chunks.push(toBytes(data, inputEncoding));
      return obj;
    },
    digest(encoding) {
      const merged = Buffer.concat(chunks);
      const dataB64 = globalThis.__webcli_bytes_to_b64(merged, false);
      const res = JSON.parse(globalThis.__webcli_crypto_hmac(String(algorithm), keyB64, dataB64));
      if (!res.ok) throw new Error(res.error || 'HMAC failed');
      const out = Buffer.from(globalThis.__webcli_b64_to_bytes(res.base64));
      if (!encoding) return out;
      return out.toString(encoding);
    },
  };
  return obj;
}

export function randomUUID() {
  return globalThis.__webcli_crypto_uuid();
}

export function randomBytes(size) {
  const b64 = globalThis.__webcli_crypto_random_bytes(size >>> 0);
  return Buffer.from(globalThis.__webcli_b64_to_bytes(b64));
}

export function getRandomValues(typedArray) {
  return globalThis.crypto.getRandomValues(typedArray);
}

export const subtle = globalThis.crypto.subtle;
export const webcrypto = globalThis.crypto;

const cryptoDefault = {
  createHash,
  createHmac,
  randomUUID,
  randomBytes,
  getRandomValues,
  subtle,
  webcrypto,
};
export default cryptoDefault;
"#;

const NODE_HTTPS_JS: &str = r#"
export function get(urlOrOptions, optionsOrCallback, maybeCallback) {
  let url = '';
  let opts = {};
  let cb = null;

  if (typeof urlOrOptions === 'string' || urlOrOptions instanceof URL) {
    url = String(urlOrOptions);
    if (typeof optionsOrCallback === 'function') cb = optionsOrCallback;
    else { opts = optionsOrCallback || {}; cb = maybeCallback || null; }
  } else if (urlOrOptions && typeof urlOrOptions === 'object') {
    opts = urlOrOptions;
    cb = typeof optionsOrCallback === 'function' ? optionsOrCallback : null;
    const proto = opts.protocol || 'https:';
    const host = opts.hostname || opts.host || 'localhost';
    const port = opts.port ? `:${opts.port}` : '';
    const path = opts.path || '/';
    url = `${proto}//${host}${port}${path}`;
  }

  const listeners = new Map();
  let destroyed = false;
  let timeoutMs = opts.timeout;
  let timeoutTimer = null;

  const emit = (event, arg) => {
    const fns = listeners.get(event) || [];
    for (const fn of fns.slice()) {
      try { fn(arg); } catch (_) {}
    }
  };

  const req = {
    on(event, fn) {
      if (!listeners.has(event)) listeners.set(event, []);
      listeners.get(event).push(fn);
      return req;
    },
    once(event, fn) {
      const wrapped = (arg) => {
        req.off(event, wrapped);
        fn(arg);
      };
      return req.on(event, wrapped);
    },
    off(event, fn) {
      if (!listeners.has(event)) return req;
      listeners.set(event, listeners.get(event).filter((f) => f !== fn));
      return req;
    },
    setTimeout(ms, callback) {
      timeoutMs = ms;
      if (callback) req.once('timeout', callback);
      if (timeoutTimer) clearTimeout(timeoutTimer);
      if (ms > 0) {
        timeoutTimer = setTimeout(() => {
          if (!destroyed) emit('timeout');
        }, ms);
      }
      return req;
    },
    destroy(err) {
      destroyed = true;
      if (timeoutTimer) { clearTimeout(timeoutTimer); timeoutTimer = null; }
      if (err) emit('error', err);
      return req;
    },
    abort() { return req.destroy(); },
    end() { return req; },
  };

  const headers = [];
  if (opts.headers && typeof opts.headers === 'object') {
    for (const [k, v] of Object.entries(opts.headers)) {
      if (v !== undefined) headers.push([k, String(v)]);
    }
  }

  Promise.resolve().then(() => {
    if (destroyed) return;
    return globalThis.__webcli_https_get(JSON.stringify({ url, headers, timeoutMs })).then((raw) => {
      if (timeoutTimer) { clearTimeout(timeoutTimer); timeoutTimer = null; }
      if (destroyed) return;
      const parsed = JSON.parse(raw);
      if (!parsed.ok) {
        emit('error', new Error(parsed.error || 'https.get failed'));
        return;
      }
      const hdrMap = {};
      for (const [k, v] of parsed.headers || []) {
        const lk = k.toLowerCase();
        if (lk === 'set-cookie') {
          hdrMap[lk] = Array.isArray(hdrMap[lk]) ? [...hdrMap[lk], v] : [v];
        } else if (hdrMap[lk] !== undefined) {
          hdrMap[lk] = `${hdrMap[lk]}, ${v}`;
        } else {
          hdrMap[lk] = v;
        }
      }
      const bodyBytes = parsed.bodyBase64 ? Buffer.from(globalThis.__webcli_b64_to_bytes(parsed.bodyBase64)) : Buffer.alloc(0);
      const resListeners = new Map();
      let resumed = false;
      const emitRes = (ev, arg) => {
        for (const fn of (resListeners.get(ev) || []).slice()) fn(arg);
      };
      const flushBody = () => {
        if (resumed) return;
        resumed = true;
        Promise.resolve().then(() => {
          if (bodyBytes.length > 0) emitRes('data', bodyBytes);
          emitRes('end');
        });
      };
      const res = {
        statusCode: parsed.status,
        statusMessage: parsed.statusText || '',
        headers: hdrMap,
        resume() { resumed = true; return res; },
        on(ev, fn) {
          if (!resListeners.has(ev)) resListeners.set(ev, []);
          resListeners.get(ev).push(fn);
          if (ev === 'data' || ev === 'end') flushBody();
          return res;
        },
        once(ev, fn) {
          const w = (a) => { res.off(ev, w); fn(a); };
          return res.on(ev, w);
        },
        off(ev, fn) {
          if (resListeners.has(ev)) resListeners.set(ev, resListeners.get(ev).filter((f) => f !== fn));
          return res;
        },
        setEncoding() { return res; },
        destroy() { resumed = true; return res; },
      };
      if (cb) cb(res);
      emit('response', res);
    });
  }).catch((err) => {
    if (!destroyed) emit('error', err);
  });

  return req;
}

export const request = get;
const httpsDefault = { get, request };
export default httpsDefault;
"#;

const NODE_HTTP_JS: &str = r#"
import { get, request } from 'node:https';
function unsupported(op) {
  const info = JSON.parse(globalThis.__webcli_unsupported_capability(`node:http ${op} is not supported in embedded runtime`));
  const err = new Error(info.reason);
  err.__webcliUnsupportedCapability = true;
  err.site = info.site;
  err.command = info.command;
  err.reason = info.reason;
  throw err;
}
export { get, request };
export function createServer() { unsupported('createServer'); }
const httpDefault = { get, request, createServer };
export default httpDefault;
"#;

const NODE_CHILD_PROCESS_JS: &str = r#"
function unsupported(op) {
  const info = JSON.parse(globalThis.__webcli_unsupported_capability(`node:child_process ${op} is not supported in embedded runtime`));
  const err = new Error(info.reason);
  err.__webcliUnsupportedCapability = true;
  err.site = info.site;
  err.command = info.command;
  err.reason = info.reason;
  throw err;
}
export function execFile() { unsupported('execFile'); }
export function execFileSync() { unsupported('execFileSync'); }
export function spawn() { unsupported('spawn'); }
export function spawnSync() { unsupported('spawnSync'); }
export function exec() { unsupported('exec'); }
export function execSync() { unsupported('execSync'); }
const cpDefault = { execFile, execFileSync, spawn, spawnSync, exec, execSync };
export default cpDefault;
"#;

const NODE_URL_JS: &str = r#"
export const URL = globalThis.URL;
export const URLSearchParams = globalThis.URLSearchParams;
export function fileURLToPath(u) {
  const s = typeof u === 'string' ? u : u.href;
  return decodeURIComponent(s.replace(/^file:\/\//, ''));
}
export function pathToFileURL(p) {
  return new URL('file://' + encodeURI(String(p)));
}
const urlDefault = { URL, URLSearchParams, fileURLToPath, pathToFileURL };
export default urlDefault;
"#;

const NODE_MODULE_JS: &str = r#"
export function createRequire() {
  const fn = () => { throw new Error('createRequire is not supported in embedded runtime'); };
  fn.resolve = () => { throw new Error('createRequire.resolve is not supported in embedded runtime'); };
  return fn;
}
const modDefault = { createRequire };
export default modDefault;
"#;

const NODE_ASYNC_HOOKS_JS: &str = r#"
// Single-fiber AsyncLocalStorage for embedded single-invocation JS worker contexts.
export class AsyncLocalStorage {
  constructor() {
    this._store = undefined;
  }
  getStore() {
    return this._store;
  }
  run(store, callback, ...args) {
    const prev = this._store;
    this._store = store;
    let res;
    try {
      res = callback(...args);
    } catch (err) {
      this._store = prev;
      throw err;
    }
    if (res && typeof res.then === 'function') {
      return res.finally(() => {
        this._store = prev;
      });
    }
    this._store = prev;
    return res;
  }
  enterWith(store) {
    this._store = store;
  }
  disable() {
    this._store = undefined;
  }
}
const ahDefault = { AsyncLocalStorage };
export default ahDefault;
"#;

const NODE_STREAM_JS: &str = r#"
export class Readable {
  static fromWeb(stream) { return stream; }
}
export class Transform {
  constructor(opts = {}) { this._transform = opts.transform; }
}
export class Writable {}
export class PassThrough extends Transform {}
const streamDefault = { Readable, Transform, Writable, PassThrough };
export default streamDefault;
"#;

const NODE_STREAM_PROMISES_JS: &str = r#"
export async function pipeline() {
  throw new Error('node:stream/promises pipeline is handled via __webcli_http_download');
}
const spDefault = { pipeline };
export default spDefault;
"#;

const NODE_BUFFER_JS: &str = r#"
export const Buffer = globalThis.Buffer;
const bufDefault = { Buffer };
export default bufDefault;
"#;

const NODE_EVENTS_JS: &str = r#"
export class EventEmitter {
  constructor() { this._ev = new Map(); }
  on(event, fn) {
    if (!this._ev.has(event)) this._ev.set(event, []);
    this._ev.get(event).push(fn);
    return this;
  }
  once(event, fn) {
    const w = (...a) => { this.off(event, w); fn(...a); };
    return this.on(event, w);
  }
  off(event, fn) {
    if (this._ev.has(event)) this._ev.set(event, this._ev.get(event).filter((f) => f !== fn));
    return this;
  }
  removeListener(event, fn) { return this.off(event, fn); }
  emit(event, ...args) {
    const list = this._ev.get(event);
    if (!list || !list.length) return false;
    for (const fn of list.slice()) fn(...args);
    return true;
  }
}
const evDefault = { EventEmitter };
export default evDefault;
"#;

const NODE_UTIL_JS: &str = r#"
export function promisify(fn) {
  return (...args) => new Promise((resolve, reject) => {
    fn(...args, (err, res) => (err ? reject(err) : resolve(res)));
  });
}
export const TextDecoder = globalThis.TextDecoder;
export const TextEncoder = globalThis.TextEncoder;
const utilDefault = { promisify, TextDecoder, TextEncoder };
export default utilDefault;
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BridgeCommandResponse, WebCliBuilder};
    use axum::http::{header, StatusCode};
    use axum::response::{AppendHeaders, IntoResponse};
    use axum::routing::{get, post};
    use axum::Router;
    use rquickjs::loader::{ImportAttributes, Loader, Resolver};
    use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Module};
    use std::future::Future;
    use std::pin::Pin;
    use tokio::net::TcpListener;

    struct DummyBridge;
    impl BrowserCommandBridge for DummyBridge {
        fn send_command(
            &self,
            _req: BridgeCommandRequest,
        ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>>
        {
            Box::pin(async {
                Ok(BridgeCommandResponse {
                    data: json!(null),
                    page: None,
                })
            })
        }
    }

    struct BuiltinOnlyResolver;
    impl Resolver for BuiltinOnlyResolver {
        fn resolve<'js>(
            &mut self,
            _ctx: &Ctx<'js>,
            _base: &str,
            name: &str,
            _attributes: Option<ImportAttributes<'js>>,
        ) -> QResult<String> {
            Ok(name.to_string())
        }
    }

    struct BuiltinOnlyLoader;
    impl Loader for BuiltinOnlyLoader {
        fn load<'js>(
            &mut self,
            ctx: &Ctx<'js>,
            name: &str,
            _attributes: Option<ImportAttributes<'js>>,
        ) -> QResult<Module<'js, rquickjs::module::Declared>> {
            if let Some(src) = builtin_node_module_source(name) {
                Module::declare(ctx.clone(), name, src)
            } else {
                Err(rquickjs::Error::new_loading(name))
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn host_ops_and_polyfills_pass_all_task3_checks() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                // Inject a secret into host env to prove process.env NEVER leaks it
                std::env::set_var("TEST_HOST_LLM_SECRET", "sk-super-secret-do-not-leak");

                // Local mock HTTP server for fetch & node:https tests
                let app = Router::new()
                    .route(
                        "/redirect",
                        get(|| async {
                            (
                                StatusCode::FOUND,
                                [(header::LOCATION, "/target")],
                                "moved",
                            )
                        }),
                    )
                    .route(
                        "/target",
                        get(|| async {
                            (
                                StatusCode::OK,
                                AppendHeaders([
                                    (header::SET_COOKIE, "a=1; Path=/"),
                                    (header::SET_COOKIE, "b=2; HttpOnly"),
                                ]),
                                "reached",
                            )
                        }),
                    )
                    .route(
                        "/echo",
                        post(|body: axum::body::Bytes| async move { body.into_response() }),
                    );
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let server_handle = tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                });

                let cfg = Arc::new(
                    WebCliBuilder::new()
                        .env_override("CUSTOM_FLAG", "yes-override")
                        .into_config(),
                );
                let state = Arc::new(WorkerHostState::new(cfg, Arc::new(DummyBridge)).unwrap());

                let rt = AsyncRuntime::new().unwrap();
                rt.set_loader(BuiltinOnlyResolver, BuiltinOnlyLoader).await;
                let ctx = AsyncContext::full(&rt).await.unwrap();

                let base_url = format!("http://{addr}");
                #[allow(deprecated)]
                let result: String = rquickjs::async_with!(ctx => |ctx| {
                    let st = Arc::clone(&state);
                    let base = base_url.clone();
                    install_globals(&ctx, st).unwrap();
                    ctx.globals().set("BASE_URL", base).unwrap();

                            let script = r#"
                                import fs from 'node:fs';
                                import crypto from 'node:crypto';
                                import https from 'node:https';
                                import pathMod from 'node:path';

                                export async function runTests() {
                                  // 1. node:fs default & promises + dynamic import default
                                  if (typeof fs.promises?.readFile !== 'function') throw new Error('missing fs.promises');
                                  const dynPath = await import('node:path');
                                  if (dynPath.default.resolve('/a', 'b') !== '/a/b') throw new Error('dynPath resolve failed');
                                  if (pathMod.relative('/a/b', '/a/c') !== '../c') throw new Error('path.relative failed');

                                  // 2. URL.canParse
                                  if (URL.canParse('https://x.com') !== true) throw new Error('URL.canParse valid failed');
                                  if (URL.canParse('not url') !== false) throw new Error('URL.canParse invalid failed');

                                  // 3. TextDecoder gbk + fatal utf-8
                                  const gbk = new TextDecoder('gbk').decode(new Uint8Array([0xC4, 0xE3, 0xBA, 0xC3]));
                                  if (gbk !== '你好') throw new Error('gbk decode got: ' + gbk);
                                  let threwTypeError = false;
                                  try {
                                    new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xFF]));
                                  } catch (e) {
                                    threwTypeError = e instanceof TypeError;
                                  }
                                  if (!threwTypeError) throw new Error('fatal utf-8 did not throw TypeError');

                                  // 4. Buffer subarray -> Buffer with .toString('ascii') & .equals
                                  const sub = Buffer.from('hello world').subarray(0, 5);
                                  if (!(sub instanceof Buffer)) throw new Error('subarray not instanceof Buffer');
                                  if (sub.toString('ascii') !== 'hello') throw new Error('subarray ascii mismatch');
                                  if (!sub.equals(Buffer.from('hello'))) throw new Error('subarray equals mismatch');

                                  // 5. crypto binary-key chained HMAC + getRandomValues
                                  const k1 = crypto.createHmac('sha256', 'key').update('a').digest();
                                  if (!(k1 instanceof Buffer)) throw new Error('no-arg hmac digest must return Buffer');
                                  const k2 = crypto.createHmac('sha256', k1).update('b').digest('hex');
                                  if (k2 !== '377abb69b9e5def3a5b2325143171e1cb9b3cecba08ac76cbe9311c0089554e0') {
                                    throw new Error('invalid hmac hex: ' + k2);
                                  }
                                  const rnd = globalThis.crypto.getRandomValues(new Uint8Array(16));
                                  if (!rnd.some((b) => b !== 0)) throw new Error('getRandomValues all zero');

                                  // 6. Intl.DateTimeFormat midnight=00, localeCompare numeric, toLocaleDateString
                                  const midnight = new Intl.DateTimeFormat('en-US', {
                                    timeZone: 'Asia/Tokyo',
                                    hour: '2-digit',
                                    hour12: false,
                                  }).format(new Date('2026-01-01T15:00:00Z'));
                                  if (midnight !== '00') throw new Error('tokyo midnight expected 00 got: ' + midnight);
                                  if (!('10'.localeCompare('2', undefined, { numeric: true }) > 0)) {
                                    throw new Error('numeric localeCompare failed');
                                  }
                                  const tokyoDate = new Date('2026-01-01T15:00:00Z').toLocaleDateString('en-CA', { timeZone: 'Asia/Tokyo' });
                                  if (tokyoDate !== '2026-01-02') throw new Error('toLocaleDateString tz got: ' + tokyoDate);

                                  // 7. process.env isolation
                                  if (process.env.CUSTOM_FLAG !== 'yes-override') throw new Error('missing env_override');
                                  if (process.env.TEST_HOST_LLM_SECRET !== undefined) throw new Error('leaked host secret!');

                                  // 8. node:https does not follow redirect, exposes statusCode, headers.location, res.resume()
                                  const httpsRes = await new Promise((resolve, reject) => {
                                    const req = https.get(BASE_URL + '/redirect', (res) => {
                                      res.resume();
                                      resolve({ statusCode: res.statusCode, location: res.headers.location });
                                    });
                                    req.on('error', reject);
                                  });
                                  if (httpsRes.statusCode !== 302 || httpsRes.location !== '/target') {
                                    throw new Error('https.get redirect check failed: ' + JSON.stringify(httpsRes));
                                  }

                                  // 9. fetch redirect: manual, error, getSetCookie, body.cancel, arrayBuffer, Buffer body
                                  const rManual = await fetch(BASE_URL + '/redirect', { redirect: 'manual' });
                                  if (rManual.status !== 302) throw new Error('fetch manual expected 302');
                                  await rManual.body.cancel();

                                  let redirectErrThrown = false;
                                  try {
                                    await fetch(BASE_URL + '/redirect', { redirect: 'error' });
                                  } catch (_) {
                                    redirectErrThrown = true;
                                  }
                                  if (!redirectErrThrown) throw new Error('fetch redirect:error did not throw');

                                  const rTarget = await fetch(BASE_URL + '/target');
                                  const cookies = rTarget.headers.getSetCookie();
                                  if (cookies.length !== 2 || !cookies[0].includes('a=1') || !cookies[1].includes('b=2')) {
                                    throw new Error('getSetCookie mismatch: ' + JSON.stringify(cookies));
                                  }
                                  const ab = await rTarget.arrayBuffer();
                                  if (new TextDecoder().decode(ab) !== 'reached') throw new Error('arrayBuffer mismatch');

                                  const rEcho = await fetch(BASE_URL + '/echo', {
                                    method: 'POST',
                                    body: Buffer.from('binary-payload'),
                                  });
                                  if ((await rEcho.text()) !== 'binary-payload') throw new Error('Buffer body echo failed');

                                  return 'OK';
                                }
                            "#;

                            let (module, promise) =
                                Module::declare(ctx.clone(), "test_task3.mjs", script)
                                    .catch(&ctx)
                                    .unwrap()
                                    .eval()
                                    .catch(&ctx)
                                    .unwrap();
                            promise.into_future::<Value>().await.catch(&ctx).unwrap();
                            let run_fn: Function = module.get("runTests").unwrap();
                            let p: rquickjs::Promise = run_fn.call(()).catch(&ctx).unwrap();
                    let out: String = p.into_future().await.catch(&ctx).unwrap();
                    out
                })
                .await;

                server_handle.abort();
                assert_eq!(result, "OK");
            })
            .await;
    }
}
