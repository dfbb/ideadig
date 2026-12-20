use crate::config::FsPolicy;
use crate::error::WebCliError;
use crate::js::host_ops::InvocationContext;
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Open file descriptor table scoped per JS worker context.
#[derive(Default)]
pub struct FdTable {
    next_fd: i32,
    files: Mutex<HashMap<i32, File>>,
}

impl FdTable {
    pub fn new() -> Self {
        Self {
            next_fd: 100,
            files: Mutex::new(HashMap::new()),
        }
    }

    pub fn insert(&self, file: File) -> i32 {
        let mut guard = self.files.lock().unwrap();
        let mut fd = self.next_fd;
        while guard.contains_key(&fd) {
            fd += 1;
        }
        guard.insert(fd, file);
        fd
    }

    pub fn close(&self, fd: i32) -> Result<(), String> {
        let mut guard = self.files.lock().unwrap();
        guard
            .remove(&fd)
            .map(|_| ())
            .ok_or_else(|| format!("EBADF: bad file descriptor, close {fd}"))
    }

    pub fn read_at(
        &self,
        fd: i32,
        len: usize,
        position: Option<u64>,
    ) -> Result<Vec<u8>, String> {
        let mut guard = self.files.lock().unwrap();
        let file = guard
            .get_mut(&fd)
            .ok_or_else(|| format!("EBADF: bad file descriptor, read {fd}"))?;
        if let Some(pos) = position {
            file.seek(SeekFrom::Start(pos))
                .map_err(|e| format!("seek failed: {e}"))?;
        }
        let mut buf = vec![0u8; len];
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read failed: {e}"))?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn write_all(&self, fd: i32, data: &[u8]) -> Result<usize, String> {
        let mut guard = self.files.lock().unwrap();
        let file = guard
            .get_mut(&fd)
            .ok_or_else(|| format!("EBADF: bad file descriptor, write {fd}"))?;
        file.write_all(data)
            .map_err(|e| format!("write failed: {e}"))?;
        Ok(data.len())
    }

    pub fn fchmod(&self, fd: i32, mode: u32) -> Result<(), String> {
        let guard = self.files.lock().unwrap();
        let file = guard
            .get(&fd)
            .ok_or_else(|| format!("EBADF: bad file descriptor, fchmod {fd}"))?;
        #[cfg(unix)]
        {
            file.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(|e| format!("fchmod failed: {e}"))?;
        }
        #[cfg(not(unix))]
        let _ = (file, mode);
        Ok(())
    }
}

/// Lexically resolves a path against `cwd` without requiring the target to exist on disk.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

/// Canonicalizes the longest existing ancestor and appends the remaining non-existent tail,
/// also following dangling symlinks so symlink escapes cannot bypass `FsPolicy::Sandbox`.
pub(crate) fn best_effort_canonical(path: &Path) -> PathBuf {
    best_effort_canonical_inner(path, 0)
}

fn best_effort_canonical_inner(path: &Path, depth: usize) -> PathBuf {
    let lex = lexical_normalize(path);
    if let Ok(c) = fs::canonicalize(&lex) {
        return c;
    }
    let mut tail = Vec::new();
    let mut cur = lex.as_path();
    while let Some(name) = cur.file_name() {
        if depth < 16 {
            if let Ok(meta) = fs::symlink_metadata(cur) {
                if meta.file_type().is_symlink() {
                    if let Ok(target) = fs::read_link(cur) {
                        let resolved = if target.is_absolute() {
                            target
                        } else {
                            cur.parent().unwrap_or_else(|| Path::new("/")).join(target)
                        };
                        let mut full = resolved;
                        for part in tail.into_iter().rev() {
                            full.push(part);
                        }
                        return best_effort_canonical_inner(&full, depth + 1);
                    }
                }
            }
        }
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(c) = fs::canonicalize(parent) {
            let mut out = c;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cur = parent;
    }
    lex
}

fn path_is_within(candidate: &Path, root: &Path) -> bool {
    let cand_can = best_effort_canonical(candidate);
    let root_can = best_effort_canonical(root);
    cand_can.starts_with(&root_can)
}

/// Resolves a JS-supplied filesystem path, transparently rewriting `<homedir>/.opencli/**`
/// to `<state_dir>/adapter-data/**` (without mutating `os.homedir()`), blocking access to
/// `upstream_cache_dir` & `external_adapters_dir` when not `Unrestricted`, and enforcing `FsPolicy`.
pub fn resolve_and_check_path(
    ctx: &InvocationContext,
    raw_path: &str,
    write: bool,
) -> Result<PathBuf, WebCliError> {
    let op = if write { "write" } else { "read" }.to_string();
    let norm = lexical_normalize(Path::new(raw_path));

    // Rewrite <homedir>/.opencli/** -> <state_dir>/adapter-data/**
    let mut was_opencli_rewrite = false;
    let effective = if let Some(home) = dirs::home_dir() {
        let opencli_dir = lexical_normalize(&home.join(".opencli"));
        if let Ok(rel) = norm.strip_prefix(&opencli_dir) {
            was_opencli_rewrite = true;
            lexical_normalize(&ctx.state_dir.join("adapter-data").join(rel))
        } else {
            norm
        }
    } else {
        norm
    };

    match &ctx.fs_policy {
        FsPolicy::NoDiskIo => Err(WebCliError::DiskAccessDenied {
            path: raw_path.to_string(),
            op,
        }),
        FsPolicy::Unrestricted => Ok(effective),
        FsPolicy::Sandbox {
            root,
            read_allowlist,
        } => {
            // Never allow JS to touch executable adapter caches under Sandbox
            if path_is_within(&effective, &ctx.upstream_cache_dir) {
                return Err(WebCliError::DiskAccessDenied {
                    path: raw_path.to_string(),
                    op,
                });
            }
            if let Some(ref ext_dir) = ctx.external_adapters_dir {
                if path_is_within(&effective, ext_dir) {
                    return Err(WebCliError::DiskAccessDenied {
                        path: raw_path.to_string(),
                        op,
                    });
                }
            }

            // Allowed if inside sandbox root
            if path_is_within(&effective, root) {
                return Ok(effective);
            }

            // Allowed if mapped from ~/.opencli/** into <state_dir>/adapter-data/**
            if was_opencli_rewrite
                && path_is_within(&effective, &ctx.state_dir.join("adapter-data"))
            {
                return Ok(effective);
            }

            // Reads may also match read_allowlist
            if !write && read_allowlist.iter().any(|allowed| path_is_within(&effective, allowed)) {
                return Ok(effective);
            }

            Err(WebCliError::DiskAccessDenied {
                path: raw_path.to_string(),
                op,
            })
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsOpRequest {
    pub op: String,
    pub path: Option<String>,
    pub dest: Option<String>,
    pub fd: Option<i32>,
    pub encoding: Option<String>,
    pub data_base64: Option<String>,
    pub data_utf8: Option<String>,
    pub recursive: Option<bool>,
    pub force: Option<bool>,
    pub mode: Option<u32>,
    pub flags: Option<u32>,
    pub length: Option<usize>,
    pub position: Option<u64>,
    pub throw_if_no_entry: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FsOpResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_denied: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denied_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denied_op: Option<String>,
}

impl FsOpResponse {
    fn ok(value: Value) -> Self {
        Self {
            ok: true,
            value: Some(value),
            error: None,
            code: None,
            disk_denied: None,
            denied_path: None,
            denied_op: None,
        }
    }

    fn err(code: &str, msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            value: None,
            error: Some(msg.into()),
            code: Some(code.to_string()),
            disk_denied: None,
            denied_path: None,
            denied_op: None,
        }
    }

    fn from_webcli_err(err: WebCliError) -> Self {
        match err {
            WebCliError::DiskAccessDenied { path, op } => Self {
                ok: false,
                value: None,
                error: format!("Disk access denied for {op} on '{path}'").into(),
                code: Some("EACCES".to_string()),
                disk_denied: Some(true),
                denied_path: Some(path),
                denied_op: Some(op),
            },
            other => Self::err("EIO", other.to_string()),
        }
    }

    fn from_io(err: std::io::Error) -> Self {
        let code = match err.kind() {
            std::io::ErrorKind::NotFound => "ENOENT",
            std::io::ErrorKind::PermissionDenied => "EACCES",
            std::io::ErrorKind::AlreadyExists => "EEXIST",
            std::io::ErrorKind::NotADirectory => "ENOTDIR",
            std::io::ErrorKind::IsADirectory => "EISDIR",
            _ => "EIO",
        };
        Self::err(code, format!("{code}: {err}"))
    }
}

fn metadata_to_json(meta: &fs::Metadata) -> Value {
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let atime_ms = meta
        .accessed()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(mtime_ms);
    let ctime_ms = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(mtime_ms);
    #[cfg(unix)]
    let mode = meta.permissions().mode();
    #[cfg(not(unix))]
    let mode = if meta.is_dir() { 0o40755u32 } else { 0o100644u32 };

    json!({
        "size": meta.len(),
        "isFile": meta.is_file(),
        "isDirectory": meta.is_dir(),
        "isSymbolicLink": meta.file_type().is_symlink(),
        "mtimeMs": mtime_ms,
        "atimeMs": atime_ms,
        "ctimeMs": ctime_ms,
        "birthtimeMs": ctime_ms,
        "mode": mode,
    })
}

pub fn execute_fs_op(ctx: &InvocationContext, fds: &FdTable, req: FsOpRequest) -> FsOpResponse {
    #[allow(clippy::result_large_err)]
    let require_path = |raw: &Option<String>, write: bool| -> Result<PathBuf, FsOpResponse> {
        let p = raw
            .as_deref()
            .ok_or_else(|| FsOpResponse::err("EINVAL", "missing path"))?;
        resolve_and_check_path(ctx, p, write).map_err(FsOpResponse::from_webcli_err)
    };

    match req.op.as_str() {
        "exists" => match require_path(&req.path, false) {
            Ok(p) => FsOpResponse::ok(json!(p.exists())),
            Err(_) => FsOpResponse::ok(json!(false)),
        },
        "access" => match require_path(&req.path, false) {
            Ok(p) => {
                if p.exists() {
                    FsOpResponse::ok(Value::Null)
                } else {
                    FsOpResponse::err("ENOENT", format!("ENOENT: no such file or directory '{}'", p.display()))
                }
            }
            Err(e) => e,
        },
        "stat" | "lstat" => {
            let p = match require_path(&req.path, false) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let res = if req.op == "lstat" {
                fs::symlink_metadata(&p)
            } else {
                fs::metadata(&p)
            };
            match res {
                Ok(meta) => FsOpResponse::ok(metadata_to_json(&meta)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && req.throw_if_no_entry == Some(false) => {
                    FsOpResponse::ok(Value::Null)
                }
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "realpath" => {
            let p = match require_path(&req.path, false) {
                Ok(p) => p,
                Err(e) => return e,
            };
            match fs::canonicalize(&p) {
                Ok(real) => FsOpResponse::ok(json!(real.to_string_lossy())),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "readdir" => {
            let p = match require_path(&req.path, false) {
                Ok(p) => p,
                Err(e) => return e,
            };
            match fs::read_dir(&p) {
                Ok(rd) => {
                    let mut names = Vec::new();
                    for entry in rd.flatten() {
                        if let Some(name) = entry.file_name().to_str() {
                            names.push(name.to_string());
                        }
                    }
                    names.sort();
                    FsOpResponse::ok(json!(names))
                }
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "readFile" => {
            let p = match require_path(&req.path, false) {
                Ok(p) => p,
                Err(e) => return e,
            };
            match fs::read(&p) {
                Ok(bytes) => {
                    if let Some(enc) = req.encoding.as_deref() {
                        let text = match enc.to_ascii_lowercase().as_str() {
                            "utf8" | "utf-8" => String::from_utf8_lossy(&bytes).into_owned(),
                            "base64" => B64_STD.encode(&bytes),
                            "hex" => hex::encode(&bytes),
                            "latin1" | "binary" | "ascii" => {
                                bytes.iter().map(|&b| b as char).collect()
                            }
                            _ => String::from_utf8_lossy(&bytes).into_owned(),
                        };
                        FsOpResponse::ok(json!({ "text": text }))
                    } else {
                        FsOpResponse::ok(json!({ "base64": B64_STD.encode(&bytes) }))
                    }
                }
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "writeFile" | "appendFile" => {
            let bytes = if let Some(b64) = req.data_base64.as_deref() {
                match B64_STD.decode(b64) {
                    Ok(b) => b,
                    Err(e) => return FsOpResponse::err("EINVAL", format!("invalid base64: {e}")),
                }
            } else if let Some(s) = req.data_utf8.as_deref() {
                s.as_bytes().to_vec()
            } else {
                Vec::new()
            };

            if let Some(fd) = req.fd {
                return match fds.write_all(fd, &bytes) {
                    Ok(_) => FsOpResponse::ok(Value::Null),
                    Err(e) => FsOpResponse::err("EBADF", e),
                };
            }

            let p = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let res = if req.op == "appendFile" {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&p)
                    .and_then(|mut f| f.write_all(&bytes))
            } else {
                fs::write(&p, &bytes)
            };
            match res {
                Ok(()) => {
                    #[cfg(unix)]
                    if let Some(mode) = req.mode {
                        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(mode));
                    }
                    FsOpResponse::ok(Value::Null)
                }
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "mkdir" => {
            let p = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let res = if req.recursive.unwrap_or(false) {
                fs::create_dir_all(&p)
            } else {
                fs::create_dir(&p)
            };
            match res {
                Ok(()) => FsOpResponse::ok(json!(p.to_string_lossy())),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "mkdtemp" => {
            let prefix = match req.path.as_deref() {
                Some(s) => s,
                None => return FsOpResponse::err("EINVAL", "missing prefix"),
            };
            let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
            let candidate = format!("{prefix}{suffix}");
            let p = match resolve_and_check_path(ctx, &candidate, true) {
                Ok(p) => p,
                Err(e) => return FsOpResponse::from_webcli_err(e),
            };
            match fs::create_dir_all(&p) {
                Ok(()) => FsOpResponse::ok(json!(p.to_string_lossy())),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "copyFile" => {
            let src = match require_path(&req.path, false) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let dst = match require_path(&req.dest, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            match fs::copy(&src, &dst) {
                Ok(_) => FsOpResponse::ok(Value::Null),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "rename" => {
            let src = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let dst = match require_path(&req.dest, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            match fs::rename(&src, &dst) {
                Ok(()) => FsOpResponse::ok(Value::Null),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "link" => {
            let src = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let dst = match require_path(&req.dest, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            match fs::hard_link(&src, &dst) {
                Ok(()) => FsOpResponse::ok(Value::Null),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "unlink" => {
            let p = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            match fs::remove_file(&p) {
                Ok(()) => FsOpResponse::ok(Value::Null),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "rmdir" => {
            let p = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let res = if req.recursive.unwrap_or(false) {
                fs::remove_dir_all(&p)
            } else {
                fs::remove_dir(&p)
            };
            match res {
                Ok(()) => FsOpResponse::ok(Value::Null),
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "rm" => {
            let p = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            if !p.exists() {
                return if req.force.unwrap_or(false) {
                    FsOpResponse::ok(Value::Null)
                } else {
                    FsOpResponse::err("ENOENT", format!("ENOENT: '{}'", p.display()))
                };
            }
            let res = if p.is_dir() {
                if req.recursive.unwrap_or(false) {
                    fs::remove_dir_all(&p)
                } else {
                    fs::remove_dir(&p)
                }
            } else {
                fs::remove_file(&p)
            };
            match res {
                Ok(()) => FsOpResponse::ok(Value::Null),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && req.force.unwrap_or(false) => {
                    FsOpResponse::ok(Value::Null)
                }
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "chmod" => {
            let p = match require_path(&req.path, true) {
                Ok(p) => p,
                Err(e) => return e,
            };
            #[cfg(unix)]
            if let Some(mode) = req.mode {
                if let Err(e) = fs::set_permissions(&p, fs::Permissions::from_mode(mode)) {
                    return FsOpResponse::from_io(e);
                }
            }
            FsOpResponse::ok(Value::Null)
        }
        "open" => {
            let flags = req.flags.unwrap_or(0);
            // POSIX bit flags: O_RDONLY=0, O_WRONLY=1, O_RDWR=2, O_CREAT=64, O_EXCL=128, O_TRUNC=512, O_APPEND=1024
            let access_mode = flags & 0x3;
            let write = access_mode == 1 || access_mode == 2 || (flags & (64 | 512 | 1024)) != 0;
            let read = access_mode == 0 || access_mode == 2;
            let p = match require_path(&req.path, write) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let mut opts = OpenOptions::new();
            opts.read(read);
            if write {
                opts.write(true);
            }
            if (flags & 64) != 0 {
                opts.create(true);
            }
            if (flags & 128) != 0 {
                opts.create_new(true);
            }
            if (flags & 512) != 0 {
                opts.truncate(true);
            }
            if (flags & 1024) != 0 {
                opts.append(true);
            }
            match opts.open(&p) {
                Ok(file) => {
                    #[cfg(unix)]
                    if let Some(mode) = req.mode {
                        let _ = file.set_permissions(fs::Permissions::from_mode(mode));
                    }
                    let fd = fds.insert(file);
                    FsOpResponse::ok(json!(fd))
                }
                Err(e) => FsOpResponse::from_io(e),
            }
        }
        "read" => {
            let Some(fd) = req.fd else {
                return FsOpResponse::err("EINVAL", "missing fd");
            };
            let len = req.length.unwrap_or(0);
            match fds.read_at(fd, len, req.position) {
                Ok(bytes) => FsOpResponse::ok(json!({
                    "bytesRead": bytes.len(),
                    "base64": B64_STD.encode(&bytes),
                })),
                Err(e) => FsOpResponse::err("EBADF", e),
            }
        }
        "fchmod" => {
            let Some(fd) = req.fd else {
                return FsOpResponse::err("EINVAL", "missing fd");
            };
            match fds.fchmod(fd, req.mode.unwrap_or(0o600)) {
                Ok(()) => FsOpResponse::ok(Value::Null),
                Err(e) => FsOpResponse::err("EBADF", e),
            }
        }
        "close" => {
            let Some(fd) = req.fd else {
                return FsOpResponse::err("EINVAL", "missing fd");
            };
            match fds.close(fd) {
                Ok(()) => FsOpResponse::ok(Value::Null),
                Err(e) => FsOpResponse::err("EBADF", e),
            }
        }
        other => FsOpResponse::err("ENOSYS", format!("unsupported fs op: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn make_ctx(tmp: &TempDir, policy: FsPolicy) -> InvocationContext {
        let state_dir = tmp.path().join("state");
        let upstream_dir = state_dir.join("upstream");
        let ext_dir = tmp.path().join("external");
        fs::create_dir_all(&upstream_dir).unwrap();
        fs::create_dir_all(&ext_dir).unwrap();
        InvocationContext::new(
            1,
            "run_wtest".to_string(),
            policy,
            state_dir,
            Some(ext_dir),
            upstream_dir,
            HashMap::new(),
            false,
        )
    }

    #[test]
    fn rewrites_homedir_opencli_and_enforces_sandbox_boundaries() {
        let tmp = TempDir::new().unwrap();
        let home = dirs::home_dir().expect("home dir");
        let opencli_file = home.join(".opencli").join("foo.json");

        // NoDiskIo denies everything
        let ctx_none = make_ctx(&tmp, FsPolicy::NoDiskIo);
        assert!(matches!(
            resolve_and_check_path(&ctx_none, opencli_file.to_str().unwrap(), true),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
        assert!(matches!(
            resolve_and_check_path(&ctx_none, opencli_file.to_str().unwrap(), false),
            Err(WebCliError::DiskAccessDenied { .. })
        ));

        // Sandbox rewrites ~/.opencli/foo.json -> <state_dir>/adapter-data/foo.json
        let sandbox_root = tmp.path().join("work");
        fs::create_dir_all(&sandbox_root).unwrap();
        let ctx_sb = make_ctx(
            &tmp,
            FsPolicy::Sandbox {
                root: sandbox_root.clone(),
                read_allowlist: vec![],
            },
        );
        let mapped = resolve_and_check_path(&ctx_sb, opencli_file.to_str().unwrap(), true).unwrap();
        assert_eq!(
            mapped,
            lexical_normalize(&ctx_sb.state_dir.join("adapter-data/foo.json"))
        );

        // Sandbox forbids upstream_cache_dir and external_adapters_dir (both read and write)
        let upstream_file = ctx_sb.upstream_cache_dir.join("cli-manifest.json");
        assert!(matches!(
            resolve_and_check_path(&ctx_sb, upstream_file.to_str().unwrap(), false),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
        assert!(matches!(
            resolve_and_check_path(&ctx_sb, upstream_file.to_str().unwrap(), true),
            Err(WebCliError::DiskAccessDenied { .. })
        ));

        let ext_file = ctx_sb
            .external_adapters_dir
            .as_ref()
            .unwrap()
            .join("demo.js");
        assert!(matches!(
            resolve_and_check_path(&ctx_sb, ext_file.to_str().unwrap(), false),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
        assert!(matches!(
            resolve_and_check_path(&ctx_sb, ext_file.to_str().unwrap(), true),
            Err(WebCliError::DiskAccessDenied { .. })
        ));

        // Even if Sandbox root IS tmp.path(), upstream_cache_dir and external_adapters_dir remain forbidden!
        let ctx_wide = make_ctx(
            &tmp,
            FsPolicy::Sandbox {
                root: tmp.path().to_path_buf(),
                read_allowlist: vec![],
            },
        );
        assert!(matches!(
            resolve_and_check_path(&ctx_wide, upstream_file.to_str().unwrap(), false),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
        assert!(matches!(
            resolve_and_check_path(&ctx_wide, ext_file.to_str().unwrap(), true),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn bug4_sandbox_blocks_symlink_escape_for_existing_and_dangling_targets() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let sandbox_root = tmp.path().join("sandbox");
        let outside_dir = tmp.path().join("outside");
        fs::create_dir_all(&sandbox_root).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let secret = outside_dir.join("secret.txt");
        fs::write(&secret, b"top-secret").unwrap();

        // 1. Symlink to existing outside file
        let link_file = sandbox_root.join("escape.txt");
        symlink(&secret, &link_file).unwrap();

        // 2. Symlink to outside directory (for non-existent leaf write)
        let link_dir = sandbox_root.join("escape_dir");
        symlink(&outside_dir, &link_dir).unwrap();
        let non_existent_via_dir = link_dir.join("new_file.txt");

        // 3. Dangling symlink pointing directly to non-existent outside file
        let dangling = sandbox_root.join("dangling.txt");
        symlink(outside_dir.join("never_existed.txt"), &dangling).unwrap();

        let ctx = make_ctx(
            &tmp,
            FsPolicy::Sandbox {
                root: sandbox_root.clone(),
                read_allowlist: vec![],
            },
        );

        assert!(matches!(
            resolve_and_check_path(&ctx, link_file.to_str().unwrap(), false),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
        assert!(matches!(
            resolve_and_check_path(&ctx, non_existent_via_dir.to_str().unwrap(), true),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
        assert!(matches!(
            resolve_and_check_path(&ctx, dangling.to_str().unwrap(), true),
            Err(WebCliError::DiskAccessDenied { .. })
        ));

        // Legitimate file inside sandbox remains allowed
        let legit = sandbox_root.join("ok.txt");
        assert!(resolve_and_check_path(&ctx, legit.to_str().unwrap(), true).is_ok());
    }
}
