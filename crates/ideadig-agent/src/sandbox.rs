use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::AgentError;

/// Result of running a Python script inside the StudioPptx sandbox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxExecResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub artifacts: Vec<PathBuf>,
}

#[cfg(not(target_os = "windows"))]
#[derive(Debug, Default)]
struct PythonRuntimeProbe {
    executable: PathBuf,
    read_roots: Vec<PathBuf>,
    pythonpath_entries: Vec<PathBuf>,
}

/// Runs a `.py` script inside `studio_dir` with cleared environment, strict path containment,
/// timeout enforcement, and OS sandboxing (`sandbox-exec` on macOS, fail-closed on Windows).
pub fn run_sandboxed_pptx_python(
    studio_dir: &Path,
    script_rel_path: &str,
    python_bin: Option<&Path>,
    timeout: Duration,
) -> Result<SandboxExecResult, AgentError> {
    let canonical_studio_dir = canonicalize_studio_dir(studio_dir)?;
    let canonical_script = resolve_and_validate_script(&canonical_studio_dir, script_rel_path)?;

    #[cfg(target_os = "windows")]
    {
        let _ = (canonical_studio_dir, canonical_script, python_bin, timeout);
        return Err(AgentError::SandboxUnavailableOnPlatform);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let python_exe = resolve_python_binary(python_bin)?;
        let probe = probe_python_runtime(&python_exe);

        let mut cmd = build_sandboxed_command(&canonical_studio_dir, &canonical_script, &probe)?;
        cmd.current_dir(&canonical_studio_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
            .env("TMPDIR", &canonical_studio_dir)
            .env("LC_ALL", "en_US.UTF-8")
            .env("PYTHONUTF8", "1")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("MPLCONFIGDIR", canonical_studio_dir.join(".mplconfig"));

        if !probe.pythonpath_entries.is_empty()
            && let Ok(joined) = std::env::join_paths(&probe.pythonpath_entries)
        {
            cmd.env("PYTHONPATH", joined);
        }

        let mut child = cmd.spawn().map_err(|err| {
            AgentError::SandboxRejected(format!("Failed to spawn sandboxed Python process: {err}"))
        })?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdout_handle = thread::spawn(move || read_pipe_bounded(stdout_pipe));
        let stderr_handle = thread::spawn(move || read_pipe_bounded(stderr_pipe));

        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if started.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(AgentError::SandboxTimeout {
                    timeout_secs: timeout.as_secs(),
                });
            }
            thread::sleep(Duration::from_millis(20));
        };

        let stdout = stdout_handle.join().unwrap_or_default();
        let stderr = stderr_handle.join().unwrap_or_default();
        let exit_code = status.code().unwrap_or(-1);
        let artifacts = scan_studio_artifacts(&canonical_studio_dir);

        Ok(SandboxExecResult {
            stdout,
            stderr,
            exit_code,
            artifacts,
        })
    }
}

fn canonicalize_studio_dir(studio_dir: &Path) -> Result<PathBuf, AgentError> {
    if !studio_dir.exists() {
        return Err(AgentError::InvalidPath(format!(
            "Studio directory does not exist: {}",
            studio_dir.display()
        )));
    }
    let canonical = fs::canonicalize(studio_dir)?;
    if !canonical.is_dir() {
        return Err(AgentError::InvalidPath(format!(
            "Studio path is not a directory: {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn resolve_and_validate_script(
    canonical_studio_dir: &Path,
    script_rel_path: &str,
) -> Result<PathBuf, AgentError> {
    let trimmed = script_rel_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(AgentError::SandboxRejected(
            "Script path must be non-empty and contain no NUL bytes".to_string(),
        ));
    }

    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(AgentError::SandboxRejected(format!(
            "Absolute script paths are not allowed: {trimmed}"
        )));
    }
    for component in rel.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(AgentError::SandboxRejected(format!(
                "Path traversal is not allowed in script path: {trimmed}"
            )));
        }
    }

    if rel.extension().and_then(|ext| ext.to_str()) != Some("py") {
        return Err(AgentError::SandboxRejected(format!(
            "Only .py scripts may be executed in StudioPptx sandbox: {trimmed}"
        )));
    }

    let candidate = canonical_studio_dir.join(rel);
    let canonical_script = fs::canonicalize(&candidate).map_err(|err| {
        AgentError::SandboxRejected(format!(
            "Cannot resolve script '{}' inside studio directory: {err}",
            trimmed
        ))
    })?;

    if !canonical_script.starts_with(canonical_studio_dir) {
        return Err(AgentError::SandboxRejected(format!(
            "Script path escapes studio directory: {}",
            canonical_script.display()
        )));
    }
    if !canonical_script.is_file() {
        return Err(AgentError::SandboxRejected(format!(
            "Script path is not a regular file: {}",
            canonical_script.display()
        )));
    }

    Ok(canonical_script)
}

#[cfg(not(target_os = "windows"))]
fn resolve_python_binary(python_bin: Option<&Path>) -> Result<PathBuf, AgentError> {
    if let Some(explicit) = python_bin {
        if explicit.exists() {
            return Ok(explicit.to_path_buf());
        }
        return Err(AgentError::Config(format!(
            "Configured Python binary does not exist: {}",
            explicit.display()
        )));
    }

    if let Some(env_bin) = std::env::var_os("IDEADIG_PYTHON")
        && !env_bin.is_empty()
    {
        return Ok(PathBuf::from(env_bin));
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("python3");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    for fallback in [
        "/opt/homebrew/bin/python3",
        "/usr/local/bin/python3",
        "/usr/bin/python3",
    ] {
        let candidate = Path::new(fallback);
        if candidate.is_file() {
            return Ok(candidate.to_path_buf());
        }
    }

    Ok(PathBuf::from("python3"))
}

#[cfg(not(target_os = "windows"))]
fn probe_python_runtime(python_exe: &Path) -> PythonRuntimeProbe {
    let probe_script = r#"
import json, os, site, sys
paths = []
for attr in ("prefix", "base_prefix", "exec_prefix", "base_exec_prefix"):
    val = getattr(sys, attr, None)
    if val:
        paths.append(val)
if sys.executable:
    paths.append(os.path.dirname(sys.executable))
    paths.append(os.path.dirname(os.path.realpath(sys.executable)))
site_dirs = []
try:
    user_site = site.getusersitepackages()
    if isinstance(user_site, str) and os.path.isdir(user_site):
        site_dirs.append(user_site)
except Exception:
    pass
try:
    for d in site.getsitepackages():
        if isinstance(d, str) and os.path.isdir(d):
            site_dirs.append(d)
except Exception:
    pass
for p in sys.path:
    if isinstance(p, str) and p and os.path.isabs(p) and os.path.exists(p):
        paths.append(p)
        if "site-packages" in p or "dist-packages" in p:
            site_dirs.append(p)
print(json.dumps({
    "executable": sys.executable or "",
    "read_roots": paths + site_dirs,
    "site_dirs": site_dirs,
}))
"#;

    let mut result = PythonRuntimeProbe {
        executable: python_exe.to_path_buf(),
        read_roots: Vec::new(),
        pythonpath_entries: Vec::new(),
    };

    let Ok(output) = Command::new(python_exe)
        .args(["-c", probe_script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return result;
    };

    if !output.status.success() {
        return result;
    }

    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return result;
    };

    if let Some(exe) = parsed.get("executable").and_then(serde_json::Value::as_str)
        && !exe.is_empty()
    {
        result.executable = PathBuf::from(exe);
    }

    let mut read_set = BTreeSet::new();
    let mut site_set = BTreeSet::new();

    if let Some(arr) = parsed.get("read_roots").and_then(serde_json::Value::as_array) {
        for item in arr.iter().filter_map(serde_json::Value::as_str) {
            let path = Path::new(item);
            if path.is_absolute() && path.exists() {
                if path.components().count() > 1 {
                    read_set.insert(path.to_path_buf());
                }
                if let Ok(canonical) = fs::canonicalize(path)
                    && canonical.components().count() > 1
                {
                    read_set.insert(canonical);
                }
            }
        }
    }

    if let Some(arr) = parsed.get("site_dirs").and_then(serde_json::Value::as_array) {
        for item in arr.iter().filter_map(serde_json::Value::as_str) {
            let path = Path::new(item);
            if path.is_absolute() && path.is_dir() {
                let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                site_set.insert(canonical.clone());
                read_set.insert(canonical);
            }
        }
    }

    result.read_roots = read_set.into_iter().collect();
    result.pythonpath_entries = site_set.into_iter().collect();
    result
}

#[cfg(target_os = "macos")]
fn build_sandboxed_command(
    canonical_studio_dir: &Path,
    canonical_script: &Path,
    probe: &PythonRuntimeProbe,
) -> Result<Command, AgentError> {
    let sbpl = build_macos_sbpl(canonical_studio_dir, &probe.read_roots);
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-p")
        .arg(sbpl)
        .arg(&probe.executable)
        .arg(canonical_script);
    Ok(cmd)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn build_sandboxed_command(
    _canonical_studio_dir: &Path,
    canonical_script: &Path,
    probe: &PythonRuntimeProbe,
) -> Result<Command, AgentError> {
    let mut cmd = Command::new(&probe.executable);
    cmd.arg(canonical_script);
    Ok(cmd)
}

#[cfg(any(target_os = "macos", test))]
fn escape_sbpl_string(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_sbpl(canonical_studio_dir: &Path, extra_read_roots: &[PathBuf]) -> String {
    let mut read_subpaths: BTreeSet<String> = [
        canonical_studio_dir.display().to_string(),
        "/System".to_string(),
        "/usr".to_string(),
        "/Library".to_string(),
        "/opt/homebrew".to_string(),
        "/private/etc".to_string(),
        "/private/var/db/timezone".to_string(),
        "/dev".to_string(),
    ]
    .into_iter()
    .collect();

    for root in extra_read_roots {
        let s = root.display().to_string();
        if !s.is_empty() && s != "/" {
            read_subpaths.insert(s);
        }
    }

    let read_rules = read_subpaths
        .iter()
        .map(|p| format!("  (subpath \"{}\")", escape_sbpl_string(p)))
        .collect::<Vec<_>>()
        .join("\n");

    let studio_escaped = escape_sbpl_string(&canonical_studio_dir.display().to_string());

    format!(
        "(version 1)\n\
         (deny default)\n\
         (allow process*)\n\
         (allow signal (target self))\n\
         (allow mach-lookup)\n\
         (allow sysctl-read)\n\
         (allow file-read-metadata)\n\
         (allow file-map-executable)\n\
         (allow file-read*\n\
           (literal \"/\")\n\
         {read_rules}\n\
         )\n\
         (deny network*)\n\
         (allow file-write*\n\
           (subpath \"{studio_escaped}\")\n\
           (literal \"/dev/null\")\n\
         )\n"
    )
}

#[cfg(not(target_os = "windows"))]
fn read_pipe_bounded<R: Read>(pipe: Option<R>) -> String {
    const MAX_CAPTURE_BYTES: u64 = 512 * 1024;
    let Some(pipe) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = pipe.take(MAX_CAPTURE_BYTES).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(not(target_os = "windows"))]
fn scan_studio_artifacts(studio_dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    collect_artifacts_recursive(studio_dir, &mut found);
    found.sort();
    found
}

#[cfg(not(target_os = "windows"))]
fn collect_artifacts_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with('.')
        {
            continue;
        }
        if path.is_dir() {
            collect_artifacts_recursive(&path, out);
        } else if path.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && (ext.eq_ignore_ascii_case("pptx") || ext.eq_ignore_ascii_case("png"))
        {
            out.push(path);
        }
    }
}
