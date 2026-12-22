//! Debug-only LLM & JEV request/response logger.
//!
//! In debug builds (`cfg(debug_assertions)`), writes every outbound LLM/JEV request
//! (payload size in bytes/chars and full JSON body) together with responses and transport
//! errors to `<executable_dir>/llm-requests.log`, truncating/overwriting the file once on
//! each process startup. Compiles to zero-cost no-ops in release builds.

use std::path::PathBuf;

/// Filename created in the running executable's directory in debug builds.
pub const DEBUG_LLM_LOG_FILENAME: &str = "llm-requests.log";

/// Formats an elapsed duration in milliseconds for human-readable debug logs.
pub fn format_elapsed_ms(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.2}s ({ms} ms)", ms as f64 / 1000.0)
    }
}

#[cfg(debug_assertions)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    use chrono::Utc;

    use super::{DEBUG_LLM_LOG_FILENAME, format_elapsed_ms};

    struct LoggerState {
        path: PathBuf,
        file: File,
    }

    static LOGGER: OnceLock<Mutex<Option<LoggerState>>> = OnceLock::new();
    static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);

    pub fn default_log_path() -> PathBuf {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        dir.join(DEBUG_LLM_LOG_FILENAME)
    }

    pub fn init_in_exe_dir() -> Option<PathBuf> {
        let path = default_log_path();
        match init_at_path(path) {
            Ok(p) => Some(p),
            Err(err) => {
                eprintln!("[ideadig::llm_log] failed to initialize debug LLM log: {err}");
                None
            }
        }
    }

    fn open_log_state(path: PathBuf) -> std::io::Result<LoggerState> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        // Truncate/create fresh on startup, then reopen in append mode so concurrent
        // appenders (e.g. `ideadig-agent`) never collide via stale file offsets.
        {
            let _ = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;

        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "<unknown>".to_owned());
        let header = format!(
            "=== IdeaDig Debug LLM Request Log ===\nstarted_at: {}\npid: {}\nexe: {}\nlog: {}\n\n",
            Utc::now().to_rfc3339(),
            std::process::id(),
            exe,
            path.display()
        );
        file.write_all(header.as_bytes())?;
        file.flush()?;

        Ok(LoggerState { path, file })
    }

    pub fn init_at_path(path: PathBuf) -> std::io::Result<PathBuf> {
        let cell = LOGGER.get_or_init(|| Mutex::new(None));
        let mut guard = cell.lock().unwrap_or_else(|p| p.into_inner());
        let state = open_log_state(path.clone())?;
        *guard = Some(state);
        Ok(path)
    }

    pub fn current_log_path() -> Option<PathBuf> {
        let cell = LOGGER.get()?;
        let guard = cell.lock().unwrap_or_else(|p| p.into_inner());
        guard.as_ref().map(|s| s.path.clone())
    }

    pub fn next_request_id() -> u64 {
        NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed)
    }

    fn is_cargo_test_binary() -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let parent_name = exe.parent().and_then(|d| d.file_name());
        if parent_name == Some(std::ffi::OsStr::new("deps")) {
            return true;
        }
        parent_name == Some(std::ffi::OsStr::new("out"))
            && exe
                .components()
                .any(|c| c.as_os_str() == std::ffi::OsStr::new("build"))
    }

    fn write_entry(entry: &str) {
        let cell = LOGGER.get_or_init(|| Mutex::new(None));
        let mut guard = cell.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            if is_cargo_test_binary() {
                return;
            }
            match open_log_state(default_log_path()) {
                Ok(state) => *guard = Some(state),
                Err(err) => {
                    eprintln!("[ideadig::llm_log] failed to initialize debug LLM log: {err}");
                    return;
                }
            }
        }
        if let Some(state) = guard.as_mut() {
            let _ = state.file.write_all(entry.as_bytes());
            let _ = state.file.flush();
        }
    }

    pub fn sanitize_endpoint(endpoint: &str) -> String {
        let Ok(mut parsed) = url::Url::parse(endpoint) else {
            return endpoint.to_owned();
        };
        if parsed.password().is_some() {
            let _ = parsed.set_password(Some("***"));
        }
        if parsed.query().is_some() {
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(k, v)| {
                    let lower = k.to_ascii_lowercase();
                    if lower.contains("key") || lower.contains("token") || lower.contains("secret")
                    {
                        (k.into_owned(), "***".to_owned())
                    } else {
                        (k.into_owned(), v.into_owned())
                    }
                })
                .collect();
            parsed.query_pairs_mut().clear().extend_pairs(pairs);
        }
        parsed.to_string()
    }

    pub fn log_request(
        req_id: u64,
        kind: &str,
        attempt: usize,
        max_attempts: usize,
        endpoint: &str,
        model: &str,
        body_json: &str,
    ) {
        let ts = Utc::now().to_rfc3339();
        let bytes = body_json.len();
        let chars = body_json.chars().count();
        let safe_endpoint = sanitize_endpoint(endpoint);
        let entry = format!(
            "================================================================================\n\
             [{ts}] >>> REQUEST #{req_id} (attempt {attempt}/{max_attempts}) | kind={kind}\n\
             endpoint: {safe_endpoint}\n\
             model: {model}\n\
             payload_bytes: {bytes} | payload_chars: {chars}\n\
             --- REQUEST BODY ---\n\
             {body_json}\n\n"
        );
        write_entry(&entry);
    }

    pub fn log_response(
        req_id: u64,
        kind: &str,
        attempt: usize,
        status: u16,
        elapsed_ms: u128,
        body: &str,
    ) {
        let ts = Utc::now().to_rfc3339();
        let bytes = body.len();
        let chars = body.chars().count();
        let elapsed_str = format_elapsed_ms(elapsed_ms);
        let entry = format!(
            "[{ts}] <<< RESPONSE #{req_id} (attempt {attempt}) | kind={kind} | status={status} | elapsed_ms={elapsed_ms} | response_bytes={bytes} | response_chars={chars}\n\
             请求耗时: {elapsed_str} | status={status}\n\
             --- RESPONSE BODY ---\n\
             {body}\n\n"
        );
        write_entry(&entry);
    }

    pub fn log_stream_headers(
        req_id: u64,
        kind: &str,
        status: u16,
        elapsed_ms: u128,
    ) {
        let ts = Utc::now().to_rfc3339();
        let elapsed_str = format_elapsed_ms(elapsed_ms);
        let entry = format!(
            "[{ts}] <<< RESPONSE HEADERS #{req_id} | kind={kind} | status={status} | ttfb_ms={elapsed_ms}\n\
             首包耗时(TTFB): {elapsed_str}\n\n"
        );
        write_entry(&entry);
    }

    pub fn log_stream_done(req_id: u64, kind: &str, elapsed_ms: u128, assembled: &str) {
        let ts = Utc::now().to_rfc3339();
        let bytes = assembled.len();
        let chars = assembled.chars().count();
        let elapsed_str = format_elapsed_ms(elapsed_ms);
        let entry = format!(
            "[{ts}] <<< STREAM DONE #{req_id} | kind={kind} | elapsed_ms={elapsed_ms} | output_bytes={bytes} | output_chars={chars}\n\
             流式总耗时: {elapsed_str}\n\
             --- STREAM OUTPUT ---\n\
             {assembled}\n\n"
        );
        write_entry(&entry);
    }

    pub fn log_error(
        req_id: u64,
        kind: &str,
        attempt: usize,
        elapsed_ms: u128,
        error: &str,
    ) {
        let ts = Utc::now().to_rfc3339();
        let elapsed_str = format_elapsed_ms(elapsed_ms);
        let entry = format!(
            "[{ts}] !!! ERROR #{req_id} (attempt {attempt}) | kind={kind} | elapsed_ms={elapsed_ms}\n\
             请求耗时: {elapsed_str}\n\
             error: {error}\n\n"
        );
        write_entry(&entry);
    }
}

#[cfg(not(debug_assertions))]
mod imp {
    use std::path::PathBuf;

    pub fn default_log_path() -> PathBuf {
        PathBuf::new()
    }

    pub fn init_in_exe_dir() -> Option<PathBuf> {
        None
    }

    pub fn init_at_path(path: PathBuf) -> std::io::Result<PathBuf> {
        Ok(path)
    }

    pub fn current_log_path() -> Option<PathBuf> {
        None
    }

    pub fn next_request_id() -> u64 {
        0
    }

    pub fn log_request(
        _req_id: u64,
        _kind: &str,
        _attempt: usize,
        _max_attempts: usize,
        _endpoint: &str,
        _model: &str,
        _body_json: &str,
    ) {
    }

    pub fn log_response(
        _req_id: u64,
        _kind: &str,
        _attempt: usize,
        _status: u16,
        _elapsed_ms: u128,
        _body: &str,
    ) {
    }

    pub fn log_stream_headers(_req_id: u64, _kind: &str, _status: u16, _elapsed_ms: u128) {}

    pub fn log_stream_done(_req_id: u64, _kind: &str, _elapsed_ms: u128, _assembled: &str) {}

    pub fn log_error(
        _req_id: u64,
        _kind: &str,
        _attempt: usize,
        _elapsed_ms: u128,
        _error: &str,
    ) {
    }
}

/// Returns the default `<executable_dir>/llm-requests.log` path in debug builds.
pub fn default_log_path() -> PathBuf {
    imp::default_log_path()
}

/// Initializes (creating/overwriting) `<executable_dir>/llm-requests.log` in debug builds.
/// No-op returning `None` in release builds.
pub fn init_in_exe_dir() -> Option<PathBuf> {
    imp::init_in_exe_dir()
}

/// Initializes (creating/overwriting) the debug LLM request log at an explicit file path.
pub fn init_at_path(path: PathBuf) -> std::io::Result<PathBuf> {
    imp::init_at_path(path)
}

/// Returns the active debug LLM log path if initialized in this process.
pub fn current_log_path() -> Option<PathBuf> {
    imp::current_log_path()
}

/// Allocates a monotonically increasing request ID for pairing request/response log blocks.
pub fn next_request_id() -> u64 {
    imp::next_request_id()
}

pub fn log_request(
    req_id: u64,
    kind: &str,
    attempt: usize,
    max_attempts: usize,
    endpoint: &str,
    model: &str,
    body_json: &str,
) {
    imp::log_request(
        req_id,
        kind,
        attempt,
        max_attempts,
        endpoint,
        model,
        body_json,
    );
}

pub fn log_response(
    req_id: u64,
    kind: &str,
    attempt: usize,
    status: u16,
    elapsed_ms: u128,
    body: &str,
) {
    imp::log_response(req_id, kind, attempt, status, elapsed_ms, body);
}

pub fn log_stream_headers(req_id: u64, kind: &str, status: u16, elapsed_ms: u128) {
    imp::log_stream_headers(req_id, kind, status, elapsed_ms);
}

pub fn log_stream_done(req_id: u64, kind: &str, elapsed_ms: u128, assembled: &str) {
    imp::log_stream_done(req_id, kind, elapsed_ms, assembled);
}

pub fn log_error(req_id: u64, kind: &str, attempt: usize, elapsed_ms: u128, error: &str) {
    imp::log_error(req_id, kind, attempt, elapsed_ms, error);
}
