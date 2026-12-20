use crate::catalog::{is_synced_fresh, parse_manifest, CatalogSnapshot, ManifestEntry};
use crate::config::UpstreamSource;
use crate::error::WebCliError;
use base64::Engine;
use flate2::read::GzDecoder;
use fs2::FileExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tar::Archive;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncMeta {
    pub upstream_version: String,
    pub base_embedded_sha256: String,
    pub synced_at_epoch_ms: u64,
    pub source: String,
    #[serde(default)]
    pub skipped_sites: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    pub version: String,
    pub updated_sites: Vec<String>,
    pub skipped_sites: Vec<String>,
    pub added_commands: Vec<String>,
    pub changed_access_commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CurrentPointer {
    rev_dir: String,
    upstream_version: String,
    base_embedded_sha256: String,
    synced_at_epoch_ms: u64,
}

/// Decoupled per-site JS module validation hook (wired to `JsRuntimePool` in Task 9).
pub trait SyncValidator: Send + Sync {
    fn validate_site_modules(
        &self,
        clis_dir: &Path,
        site: &str,
        rel_paths: &[String],
    ) -> Result<Vec<ManifestEntry>, String>;
}

struct SyncLockGuard(File);

impl Drop for SyncLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn acquire_sync_lock(cache_dir: &Path) -> Result<SyncLockGuard, WebCliError> {
    fs::create_dir_all(cache_dir)?;
    let lock_path = cache_dir.join(".sync.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    file.lock_exclusive()
        .map_err(|e| WebCliError::SyncFailed(format!("failed to acquire .sync.lock: {e}")))?;
    Ok(SyncLockGuard(file))
}

fn relative_import_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:from\s+|import\s*\(\s*|import\s+)['"](\.[^'"]+)['"]"#)
            .expect("valid regex")
    })
}

/// Scans `clis_dir/<site>/**/*.js` for relative cross-site imports and returns
/// the transitive dependency map: `site -> { all direct & transitive dependency sites }`.
///
/// For example, `rednote -> xiaohongshu`, `powerchina -> jianyu`,
/// `{confluence, jira} -> _atlassian`.
pub fn compute_dependency_closure(clis_dir: &Path) -> HashMap<String, HashSet<String>> {
    let mut direct: HashMap<String, HashSet<String>> = HashMap::new();
    let mut js_files: Vec<PathBuf> = Vec::new();
    collect_js_files_recursive(clis_dir, &mut js_files);

    let re = relative_import_regex();
    for file_path in js_files {
        let Ok(rel) = file_path.strip_prefix(clis_dir) else {
            continue;
        };
        let mut comps = rel.components();
        let Some(Component::Normal(site_os)) = comps.next() else {
            continue;
        };
        let Some(site) = site_os.to_str() else {
            continue;
        };
        let site = site.to_string();
        direct.entry(site.clone()).or_default();

        let Ok(src) = fs::read_to_string(&file_path) else {
            continue;
        };
        let parent_rel = rel.parent().unwrap_or_else(|| Path::new(""));

        for cap in re.captures_iter(&src) {
            let Some(spec) = cap.get(1).map(|m| m.as_str()) else {
                continue;
            };
            if let Some(target_site) = resolve_target_site(parent_rel, spec) {
                if target_site != site {
                    direct.entry(site.clone()).or_default().insert(target_site);
                }
            }
        }
    }

    // Compute transitive closure via fixed-point iteration
    let mut closure = direct;
    let keys: Vec<String> = closure.keys().cloned().collect();
    loop {
        let mut changed = false;
        for site in &keys {
            let current_deps: Vec<String> = closure
                .get(site)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            let mut to_add = Vec::new();
            for dep in &current_deps {
                if let Some(trans) = closure.get(dep) {
                    for t in trans {
                        if t != site && !closure[site].contains(t) {
                            to_add.push(t.clone());
                        }
                    }
                }
            }
            if !to_add.is_empty() {
                if let Some(set) = closure.get_mut(site) {
                    for t in to_add {
                        if set.insert(t) {
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    closure
}

fn collect_js_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_js_files_recursive(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("js") {
            out.push(path);
        }
    }
}

fn resolve_target_site(parent_rel: &Path, specifier: &str) -> Option<String> {
    let joined = parent_rel.join(specifier);
    let mut stack: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(s) => stack.push(s.to_str()?.to_string()),
            Component::ParentDir => {
                stack.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    stack.into_iter().next()
}

fn expand_skipped_sites(
    failed: &HashSet<String>,
    deps: &HashMap<String, HashSet<String>>,
) -> BTreeSet<String> {
    let mut skipped: BTreeSet<String> = failed.iter().cloned().collect();
    loop {
        let mut added = false;
        for (site, site_deps) in deps {
            if skipped.contains(site) {
                continue;
            }
            if site_deps.iter().any(|d| skipped.contains(d)) {
                skipped.insert(site.clone());
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    skipped
}

/// Resolves the active Tier 2 synced snapshot directory from `<cache_dir>/current.json`,
/// returning `None` if missing, corrupted, or stale relative to `(embedded_ver, embedded_sha)`.
pub fn load_active_synced_dir(
    cache_dir: &Path,
    embedded_ver: &str,
    embedded_sha: &str,
) -> Option<PathBuf> {
    let ptr_bytes = fs::read(cache_dir.join("current.json")).ok()?;
    let ptr: CurrentPointer = serde_json::from_slice(&ptr_bytes).ok()?;
    if !is_safe_single_dir_name(&ptr.rev_dir) {
        return None;
    }

    let rev_path = cache_dir.join(&ptr.rev_dir);
    if !rev_path.join("cli-manifest.json").is_file() {
        return None;
    }

    let meta_bytes = fs::read(rev_path.join("sync-meta.json")).ok()?;
    let meta: SyncMeta = serde_json::from_slice(&meta_bytes).ok()?;
    if !is_synced_fresh(
        &meta.upstream_version,
        &meta.base_embedded_sha256,
        embedded_ver,
        embedded_sha,
    ) {
        return None;
    }

    Some(rev_path)
}

fn is_safe_single_dir_name(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

fn read_current_rev_dir(cache_dir: &Path) -> Option<String> {
    let ptr_bytes = fs::read(cache_dir.join("current.json")).ok()?;
    let ptr: CurrentPointer = serde_json::from_slice(&ptr_bytes).ok()?;
    if is_safe_single_dir_name(&ptr.rev_dir) {
        Some(ptr.rev_dir)
    } else {
        None
    }
}

pub async fn sync_upstream(
    cache_dir: &Path,
    source: &UpstreamSource,
    embedded_ver: &str,
    embedded_sha: &str,
    current_catalog: Arc<CatalogSnapshot>,
    validator: Arc<dyn SyncValidator>,
) -> Result<SyncReport, WebCliError> {
    let _lock = acquire_sync_lock(cache_dir)?;

    let fetched = fetch_tarball(source).await?;
    if let Some(ref expected) = fetched.expected_integrity {
        verify_integrity(&fetched.bytes, expected)?;
    }

    let prev_rev_dir = read_current_rev_dir(cache_dir);
    let staging_name = format!("staging-{}", uuid::Uuid::new_v4());
    let staging_dir = cache_dir.join(&staging_name);
    fs::create_dir_all(&staging_dir)?;

    let cache_dir_owned = cache_dir.to_path_buf();
    let staging_dir_owned = staging_dir.clone();
    let embedded_ver_owned = embedded_ver.to_string();
    let embedded_sha_owned = embedded_sha.to_string();

    let outcome = tokio::task::spawn_blocking(move || {
        process_staging(
            &cache_dir_owned,
            &staging_dir_owned,
            &fetched,
            &embedded_ver_owned,
            &embedded_sha_owned,
            &current_catalog,
            validator.as_ref(),
        )
    })
    .await
    .map_err(|e| WebCliError::SyncFailed(format!("sync staging task failed: {e}")))?;

    match outcome {
        Ok((rev_name, report)) => {
            // Retain previously-active rev-* across swap so in-flight snapshots and
            // reload_adapters() never hit ENOENT; older revisions are GC'd on next sync.
            gc_old_revisions(cache_dir, &rev_name, prev_rev_dir.as_deref());
            Ok(report)
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_dir);
            Err(err)
        }
    }
}

struct FetchedArchive {
    bytes: Vec<u8>,
    expected_integrity: Option<String>,
    version_hint: Option<String>,
    source_label: String,
}

async fn fetch_tarball(source: &UpstreamSource) -> Result<FetchedArchive, WebCliError> {
    let client = reqwest::Client::builder()
        .user_agent("webcli-sync/0.1")
        .build()
        .map_err(|e| WebCliError::SyncFailed(format!("build http client: {e}")))?;

    match source {
        UpstreamSource::TarballUrl { url, sha256 } => {
            if sha256.trim().is_empty() {
                return Err(WebCliError::SyncFailed(
                    "TarballUrl requires a non-empty sha256 or SRI integrity digest".to_string(),
                ));
            }
            let bytes = http_get_bytes(&client, url).await?;
            Ok(FetchedArchive {
                bytes,
                expected_integrity: Some(sha256.trim().to_string()),
                version_hint: None,
                source_label: format!("tarball:{url}"),
            })
        }
        UpstreamSource::Npm {
            package,
            version,
            integrity,
        } => {
            let ver = version.as_deref().unwrap_or("latest");
            let meta_url = format!("https://registry.npmjs.org/{package}/{ver}");
            let meta_bytes = http_get_bytes(&client, &meta_url).await?;
            let meta: serde_json::Value = serde_json::from_slice(&meta_bytes).map_err(|e| {
                WebCliError::SyncFailed(format!("invalid npm registry response: {e}"))
            })?;
            let dist = meta.get("dist").ok_or_else(|| {
                WebCliError::SyncFailed("npm registry response missing 'dist' object".to_string())
            })?;
            let tarball_url = dist
                .get("tarball")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    WebCliError::SyncFailed("npm registry response missing dist.tarball".to_string())
                })?;
            let dist_integrity = dist
                .get("integrity")
                .and_then(|v| v.as_str())
                .map(String::from);

            if let Some(ref pinned) = integrity {
                if let Some(ref reported) = dist_integrity {
                    if pinned.trim() != reported.trim() {
                        return Err(WebCliError::SyncFailed(format!(
                            "npm integrity mismatch: pinned '{pinned}' != registry '{reported}'"
                        )));
                    }
                }
            }

            let expected_integrity = integrity.clone().or(dist_integrity);
            let version_hint = meta
                .get("version")
                .and_then(|v| v.as_str())
                .map(String::from);
            let bytes = http_get_bytes(&client, tarball_url).await?;

            let source_label = format!("npm:{package}@{}", version_hint.as_deref().unwrap_or(ver));
            Ok(FetchedArchive {
                bytes,
                expected_integrity,
                version_hint,
                source_label,
            })
        }
        UpstreamSource::GitHub { repo, git_ref } => {
            let url = format!("https://codeload.github.com/{repo}/tar.gz/{git_ref}");
            let bytes = http_get_bytes(&client, &url).await?;
            Ok(FetchedArchive {
                bytes,
                expected_integrity: None,
                version_hint: None,
                source_label: format!("github:{repo}@{git_ref}"),
            })
        }
    }
}

async fn http_get_bytes(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, WebCliError> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| WebCliError::SyncFailed(format!("GET {url} failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(WebCliError::SyncFailed(format!(
            "GET {url} returned HTTP {}",
            resp.status()
        )));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| WebCliError::SyncFailed(format!("read response body from {url}: {e}")))
}

/// Verifies either hex SHA-256 (`<64-hex>` or `sha256:<64-hex>`) or SRI (`sha512-<b64>` / `sha256-<b64>`).
pub fn verify_integrity(bytes: &[u8], expected: &str) -> Result<(), WebCliError> {
    let trimmed = expected.trim();
    if let Some(b64) = trimmed.strip_prefix("sha512-") {
        let digest = Sha512::digest(bytes);
        let actual = base64::engine::general_purpose::STANDARD.encode(digest);
        if actual != b64 {
            return Err(WebCliError::SyncFailed(format!(
                "SHA-512 SRI mismatch: expected sha512-{b64}, got sha512-{actual}"
            )));
        }
        return Ok(());
    }
    if let Some(b64) = trimmed.strip_prefix("sha256-") {
        let digest = Sha256::digest(bytes);
        let actual = base64::engine::general_purpose::STANDARD.encode(digest);
        if actual != b64 {
            return Err(WebCliError::SyncFailed(format!(
                "SHA-256 SRI mismatch: expected sha256-{b64}, got sha256-{actual}"
            )));
        }
        return Ok(());
    }
    let expected_hex = trimmed
        .strip_prefix("sha256:")
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let actual_hex = hex::encode(Sha256::digest(bytes));
    if actual_hex != expected_hex {
        return Err(WebCliError::SyncFailed(format!(
            "SHA-256 mismatch: expected {expected_hex}, got {actual_hex}"
        )));
    }
    Ok(())
}

fn process_staging(
    cache_dir: &Path,
    staging_dir: &Path,
    fetched: &FetchedArchive,
    embedded_ver: &str,
    embedded_sha: &str,
    current_catalog: &CatalogSnapshot,
    validator: &dyn SyncValidator,
) -> Result<(String, SyncReport), WebCliError> {
    extract_allowlisted_tarball(&fetched.bytes, staging_dir)?;

    let manifest_path = staging_dir.join("cli-manifest.json");
    let clis_dir = staging_dir.join("clis");
    if !manifest_path.is_file() || !clis_dir.is_dir() {
        return Err(WebCliError::SyncFailed(
            "archive missing required cli-manifest.json or clis/ directory".to_string(),
        ));
    }

    let upstream_version = read_package_version(&staging_dir.join("package.json"))
        .or_else(|| fetched.version_hint.clone())
        .unwrap_or_else(|| "0.0.0".to_string());

    if !is_synced_fresh(&upstream_version, embedded_sha, embedded_ver, embedded_sha) {
        return Err(WebCliError::SyncFailed(format!(
            "upstream version '{upstream_version}' is stale or invalid relative to embedded version '{embedded_ver}'"
        )));
    }

    let raw_manifest_bytes = fs::read(&manifest_path)?;
    let manifest_entries = parse_manifest(&raw_manifest_bytes)?;

    // Group JS module rel_paths per site from extracted clis/
    let mut site_js_files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut all_js = Vec::new();
    collect_js_files_recursive(&clis_dir, &mut all_js);
    for path in all_js {
        if let Ok(rel) = path.strip_prefix(&clis_dir) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if let Some(site) = rel_str.split('/').next() {
                site_js_files
                    .entry(site.to_string())
                    .or_default()
                    .push(rel_str);
            }
        }
    }
    for paths in site_js_files.values_mut() {
        paths.sort();
    }

    let manifest_sites: BTreeSet<String> = manifest_entries
        .iter()
        .map(|e| e.site.clone())
        .collect();

    let deps = compute_dependency_closure(&clis_dir);

    let mut failed_sites: HashSet<String> = HashSet::new();
    for site in &manifest_sites {
        let rel_paths = site_js_files.get(site).cloned().unwrap_or_default();
        if rel_paths.is_empty() {
            failed_sites.insert(site.clone());
            continue;
        }
        if validator
            .validate_site_modules(&clis_dir, site, &rel_paths)
            .is_err()
        {
            failed_sites.insert(site.clone());
        }
    }

    let skipped_set = expand_skipped_sites(&failed_sites, &deps);

    // Prune skipped sites from staging/clis (never deleting _shared) and from cli-manifest.json
    for skipped in &skipped_set {
        if skipped == "_shared" {
            continue;
        }
        let dir = clis_dir.join(skipped);
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
    }

    let kept_entries: Vec<ManifestEntry> = manifest_entries
        .into_iter()
        .filter(|e| !skipped_set.contains(&e.site))
        .collect();

    if kept_entries.is_empty() {
        return Err(WebCliError::SyncFailed(
            "all upstream sites failed validation; refusing to publish empty snapshot".to_string(),
        ));
    }

    let pruned_manifest_bytes = serde_json::to_vec_pretty(&kept_entries)
        .map_err(|e| WebCliError::SyncFailed(format!("serialize pruned cli-manifest.json: {e}")))?;
    fs::write(&manifest_path, &pruned_manifest_bytes)?;

    let updated_sites: Vec<String> = kept_entries
        .iter()
        .map(|e| e.site.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let skipped_sites: Vec<String> = skipped_set.into_iter().collect();

    // Compute diff against current_catalog
    let mut added_commands = BTreeSet::new();
    let mut changed_access_commands = BTreeSet::new();
    for entry in &kept_entries {
        let key = format!("{}/{}", entry.site, entry.name);
        match current_catalog.commands.get(&key) {
            None => {
                added_commands.insert(key);
            }
            Some(existing) => {
                if existing.access != entry.access {
                    changed_access_commands.insert(key);
                }
            }
        }
    }

    let synced_at_epoch_ms = now_epoch_ms();
    let meta = SyncMeta {
        upstream_version: upstream_version.clone(),
        base_embedded_sha256: embedded_sha.to_string(),
        synced_at_epoch_ms,
        source: fetched.source_label.clone(),
        skipped_sites: skipped_sites.clone(),
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| WebCliError::SyncFailed(format!("serialize sync-meta.json: {e}")))?;
    fs::write(staging_dir.join("sync-meta.json"), &meta_bytes)?;

    // Publish immutable rev-<id>/ and atomically swap current.json
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..12];
    let rev_name = format!("rev-{synced_at_epoch_ms}-{short_id}");
    let rev_path = cache_dir.join(&rev_name);
    fs::rename(staging_dir, &rev_path)?;

    let ptr = CurrentPointer {
        rev_dir: rev_name.clone(),
        upstream_version: upstream_version.clone(),
        base_embedded_sha256: embedded_sha.to_string(),
        synced_at_epoch_ms,
    };
    atomic_write_json(&cache_dir.join("current.json"), &ptr)?;

    Ok((
        rev_name,
        SyncReport {
            version: upstream_version,
            updated_sites,
            skipped_sites,
            added_commands: added_commands.into_iter().collect(),
            changed_access_commands: changed_access_commands.into_iter().collect(),
        },
    ))
}

fn extract_allowlisted_tarball(tgz_bytes: &[u8], dest_dir: &Path) -> Result<(), WebCliError> {
    let decoder = GzDecoder::new(Cursor::new(tgz_bytes));
    let mut archive = Archive::new(decoder);

    let entries = archive
        .entries()
        .map_err(|e| WebCliError::SyncFailed(format!("failed to read tar archive: {e}")))?;

    for entry_res in entries {
        let mut entry = entry_res
            .map_err(|e| WebCliError::SyncFailed(format!("corrupt tar entry: {e}")))?;

        let entry_type = entry.header().entry_type();
        // Reject symlinks, hardlinks, devices, fifos; only extract regular files
        if !entry_type.is_file() {
            continue;
        }

        let raw_path = entry
            .path()
            .map_err(|e| WebCliError::SyncFailed(format!("invalid tar entry path: {e}")))?
            .into_owned();

        let Some(clean_rel) = normalize_tar_entry_path(&raw_path) else {
            continue;
        };

        if !is_allowlisted_rel_path(&clean_rel) {
            continue;
        }

        let target_path = dest_dir.join(&clean_rel);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| WebCliError::SyncFailed(format!("read tar entry '{clean_rel}': {e}")))?;
        fs::write(&target_path, &buf)?;
    }

    Ok(())
}

/// Strips the leading archive directory component (e.g. `package/` or `OpenCLI-2.1.0/`)
/// if present, while strictly rejecting any `..`, root, prefix, backslash, or NUL byte.
fn normalize_tar_entry_path(raw: &Path) -> Option<String> {
    let raw_str = raw.to_str()?;
    if raw_str.contains('\\') || raw_str.contains('\0') {
        return None;
    }

    let mut parts: Vec<&str> = Vec::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }

    // If archive wraps everything under a single root folder (e.g. `package/clis/...`),
    // strip that wrapper unless the first segment is already an allowlisted root.
    if parts.len() >= 2
        && !matches!(parts[0], "clis" | "cli-manifest.json" | "package.json")
    {
        parts.remove(0);
    }

    Some(parts.join("/"))
}

fn is_allowlisted_rel_path(rel: &str) -> bool {
    if rel == "cli-manifest.json" || rel == "package.json" {
        return true;
    }
    if let Some(rest) = rel.strip_prefix("clis/") {
        if rest.is_empty() {
            return false;
        }
        // Exclude test files and test fixtures
        if rest.contains("__fixtures__/")
            || rest.contains(".test.")
            || rest.ends_with("/test-utils.js")
            || rest == "test-utils.js"
            || rest == "twitter/test-dom-utils.js"
            || rest == "linkedin-learning/test-helpers.js"
        {
            return false;
        }
        return true;
    }
    false
}

fn read_package_version(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    val.get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn atomic_write_json<T: Serialize>(path: &Path, val: &T) -> Result<(), WebCliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let mut bytes = serde_json::to_vec_pretty(val)
        .map_err(|e| WebCliError::SyncFailed(format!("serialize json: {e}")))?;
    bytes.push(b'\n');

    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn gc_old_revisions(cache_dir: &Path, keep_rev_name: &str, prev_rev_name: Option<&str>) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        let is_kept = name == keep_rev_name || prev_rev_name == Some(name.as_str());
        if (name.starts_with("rev-") && !is_kept) || name.starts_with("staging-") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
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
    use crate::catalog::{CommandAccess, EmbeddedBundle};
    use crate::config::WebCliConfig;
    use axum::{routing::get, Router};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::sync::Arc;
    use tar::Builder;
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    fn sample_entry(site: &str, name: &str, access: CommandAccess) -> ManifestEntry {
        ManifestEntry {
            site: site.to_string(),
            name: name.to_string(),
            aliases: vec![],
            description: format!("{site} {name}"),
            access,
            example: None,
            domain: Some(format!("{site}.example")),
            strategy: "public".to_string(),
            browser: false,
            args: vec![],
            columns: None,
            pipeline: None,
            default_format: None,
            entry_type: Some("js".to_string()),
            module_path: Some(format!("{site}/{name}.js")),
            source_file: Some(format!("{site}/{name}.js")),
            navigate_before: None,
            site_session: None,
            default_window_mode: None,
        }
    }

    fn build_tgz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut tar = Builder::new(&mut encoder);
            for (path, data) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                // Use raw bytes for path so we can even test traversal paths
                tar.append_data(&mut header, *path, *data).unwrap();
            }
            tar.finish().unwrap();
        }
        encoder.finish().unwrap()
    }

    struct FailingSiteValidator {
        fail_sites: HashSet<String>,
    }

    impl SyncValidator for FailingSiteValidator {
        fn validate_site_modules(
            &self,
            _clis_dir: &Path,
            site: &str,
            _rel_paths: &[String],
        ) -> Result<Vec<ManifestEntry>, String> {
            if self.fail_sites.contains(site) {
                Err(format!("site '{site}' uses unsupported SDK export"))
            } else {
                Ok(vec![])
            }
        }
    }

    #[test]
    fn dependency_closure_detects_real_opencli_cross_site_edges() {
        let clis_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/clis");
        let closure = compute_dependency_closure(&clis_dir);

        assert!(
            closure
                .get("rednote")
                .is_some_and(|s| s.contains("xiaohongshu")),
            "expected rednote -> xiaohongshu"
        );
        assert!(
            closure
                .get("powerchina")
                .is_some_and(|s| s.contains("jianyu")),
            "expected powerchina -> jianyu"
        );
        assert!(
            closure
                .get("confluence")
                .is_some_and(|s| s.contains("_atlassian")),
            "expected confluence -> _atlassian"
        );
        assert!(
            closure
                .get("jira")
                .is_some_and(|s| s.contains("_atlassian")),
            "expected jira -> _atlassian"
        );
    }

    #[tokio::test]
    async fn sync_upstream_enforces_allowlist_integrity_dep_closure_and_atomic_swap() {
        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("upstream");

        let manifest = vec![
            sample_entry("xiaohongshu", "search", CommandAccess::Read),
            sample_entry("rednote", "search", CommandAccess::Read),
            sample_entry("hackernews", "top", CommandAccess::Write), // changed access vs embedded (Read)
            sample_entry("hackernews", "brand-new", CommandAccess::Read), // added command
        ];
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let pkg_bytes = br#"{"name":"@jackwener/opencli","version":"2.2.0"}"#;

        let tgz = build_tgz(&[
            ("package/package.json", pkg_bytes),
            ("package/cli-manifest.json", &manifest_bytes),
            ("package/clis/_shared/helper.js", b"export const ok = 1;"),
            ("package/clis/xiaohongshu/search.js", b"export const x = 1;"),
            (
                "package/clis/rednote/search.js",
                b"import '../xiaohongshu/search.js'; export const r = 1;",
            ),
            ("package/clis/hackernews/top.js", b"export const t = 1;"),
            ("package/clis/hackernews/brand-new.js", b"export const b = 1;"),
            // Disallowed files that MUST NOT be extracted:
            ("package/docs/README.md", b"docs"),
            ("package/scripts/postinstall.sh", b"echo pwn"),
            ("package/clis/hackernews/top.test.js", b"test"),
        ]);

        let tgz_sha256 = hex::encode(Sha256::digest(&tgz));
        let payload = Arc::new(tgz);

        let app = Router::new().route(
            "/opencli.tgz",
            get({
                let payload = Arc::clone(&payload);
                move || async move { (*payload).clone() }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("http://{addr}/opencli.tgz");
        let cfg = WebCliConfig::default();
        let embedded = EmbeddedBundle::load();
        let catalog = Arc::new(CatalogSnapshot::build(&cfg, embedded, None, vec![]).unwrap());

        let validator: Arc<dyn SyncValidator> = Arc::new(FailingSiteValidator {
            fail_sites: ["xiaohongshu".to_string()].into_iter().collect(),
        });

        // 1. Wrong SHA-256 must fail cleanly without creating current.json
        let bad_src = UpstreamSource::TarballUrl {
            url: url.clone(),
            sha256: "0".repeat(64),
        };
        let err = sync_upstream(
            &cache_dir,
            &bad_src,
            &embedded.meta().version,
            embedded.bundle_sha256(),
            Arc::clone(&catalog),
            Arc::clone(&validator),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, WebCliError::SyncFailed(_)));
        assert!(!cache_dir.join("current.json").exists());

        // 2. Valid SHA-256 succeeds with dependency-closure skip (xiaohongshu + rednote)
        let good_src = UpstreamSource::TarballUrl {
            url,
            sha256: tgz_sha256,
        };
        let report = sync_upstream(
            &cache_dir,
            &good_src,
            &embedded.meta().version,
            embedded.bundle_sha256(),
            Arc::clone(&catalog),
            Arc::clone(&validator),
        )
        .await
        .unwrap();

        assert_eq!(report.version, "2.2.0");
        assert_eq!(report.updated_sites, vec!["hackernews".to_string()]);
        assert_eq!(
            report.skipped_sites,
            vec!["rednote".to_string(), "xiaohongshu".to_string()]
        );
        assert_eq!(
            report.added_commands,
            vec!["hackernews/brand-new".to_string()]
        );
        assert_eq!(
            report.changed_access_commands,
            vec!["hackernews/top".to_string()]
        );

        // Verify active synced dir loads and enforces allowlist + pruning + _shared retention
        let active_dir = load_active_synced_dir(
            &cache_dir,
            &embedded.meta().version,
            embedded.bundle_sha256(),
        )
        .expect("synced dir should be active");
        assert!(active_dir.join("clis/_shared/helper.js").is_file());
        assert!(active_dir.join("clis/hackernews/top.js").is_file());
        assert!(!active_dir.join("clis/xiaohongshu").exists());
        assert!(!active_dir.join("clis/rednote").exists());
        assert!(!active_dir.join("docs/README.md").exists());
        assert!(!active_dir.join("scripts/postinstall.sh").exists());
        assert!(!active_dir.join("clis/hackernews/top.test.js").exists());

        let pruned_manifest =
            parse_manifest(&fs::read(active_dir.join("cli-manifest.json")).unwrap()).unwrap();
        assert!(pruned_manifest.iter().all(|e| e.site == "hackernews"));

        // 3. Same semver (2.2.0) with mismatched embedded sha returns None (Review Focus #4)
        assert!(load_active_synced_dir(&cache_dir, "2.2.0", "different-embedded-sha").is_none());
        assert!(
            load_active_synced_dir(&cache_dir, "2.2.0", embedded.bundle_sha256()).is_some()
        );

        server_task.abort();
    }

    #[test]
    fn normalize_tar_entry_path_rejects_traversal_and_backslashes() {
        assert!(normalize_tar_entry_path(Path::new("../evil.js")).is_none());
        assert!(normalize_tar_entry_path(Path::new("package/../../evil.js")).is_none());
        assert!(normalize_tar_entry_path(Path::new("/etc/passwd")).is_none());
        assert!(normalize_tar_entry_path(Path::new("package\\clis\\a.js")).is_none());
        assert_eq!(
            normalize_tar_entry_path(Path::new("package/clis/weibo/post.js")).as_deref(),
            Some("clis/weibo/post.js")
        );
        assert_eq!(
            normalize_tar_entry_path(Path::new("cli-manifest.json")).as_deref(),
            Some("cli-manifest.json")
        );
    }

    #[tokio::test]
    async fn bug10_stale_upstream_rejected_without_clobbering_existing_cache() {
        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("upstream");

        let manifest = vec![sample_entry("hackernews", "top", CommandAccess::Read)];
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

        let make_archive = |pkg_json: Option<&[u8]>| -> (Vec<u8>, String) {
            let mut files: Vec<(&str, &[u8])> = vec![
                ("package/cli-manifest.json", &manifest_bytes),
                ("package/clis/hackernews/top.js", b"export const t = 1;"),
            ];
            if let Some(pkg) = pkg_json {
                files.push(("package/package.json", pkg));
            }
            let bytes = build_tgz(&files);
            let sha = hex::encode(Sha256::digest(&bytes));
            (bytes, sha)
        };

        let (v220_bytes, v220_sha) =
            make_archive(Some(br#"{"name":"@jackwener/opencli","version":"2.2.0"}"#));
        let (stale_bytes, stale_sha) =
            make_archive(Some(br#"{"name":"@jackwener/opencli","version":"1.0.0"}"#));
        let (missing_ver_bytes, missing_ver_sha) = make_archive(None);
        let (v230_bytes, v230_sha) =
            make_archive(Some(br#"{"name":"@jackwener/opencli","version":"2.3.0"}"#));

        let app = Router::new()
            .route(
                "/v220.tgz",
                get({
                    let p = Arc::new(v220_bytes);
                    move || {
                        let p = Arc::clone(&p);
                        async move { (*p).clone() }
                    }
                }),
            )
            .route(
                "/stale.tgz",
                get({
                    let p = Arc::new(stale_bytes);
                    move || {
                        let p = Arc::clone(&p);
                        async move { (*p).clone() }
                    }
                }),
            )
            .route(
                "/nover.tgz",
                get({
                    let p = Arc::new(missing_ver_bytes);
                    move || {
                        let p = Arc::clone(&p);
                        async move { (*p).clone() }
                    }
                }),
            )
            .route(
                "/v230.tgz",
                get({
                    let p = Arc::new(v230_bytes);
                    move || {
                        let p = Arc::clone(&p);
                        async move { (*p).clone() }
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = WebCliConfig::default();
        let embedded = EmbeddedBundle::load();
        let catalog = Arc::new(CatalogSnapshot::build(&cfg, embedded, None, vec![]).unwrap());
        let validator: Arc<dyn SyncValidator> = Arc::new(FailingSiteValidator {
            fail_sites: HashSet::new(),
        });

        // 1. Publish fresh v2.2.0
        let rep1 = sync_upstream(
            &cache_dir,
            &UpstreamSource::TarballUrl {
                url: format!("http://{addr}/v220.tgz"),
                sha256: v220_sha,
            },
            &embedded.meta().version,
            embedded.bundle_sha256(),
            Arc::clone(&catalog),
            Arc::clone(&validator),
        )
        .await
        .unwrap();
        assert_eq!(rep1.version, "2.2.0");
        let rev1_dir = load_active_synced_dir(
            &cache_dir,
            &embedded.meta().version,
            embedded.bundle_sha256(),
        )
        .unwrap();

        // 2. Stale 1.0.0 archive MUST fail without touching current.json or rev1
        let err_stale = sync_upstream(
            &cache_dir,
            &UpstreamSource::TarballUrl {
                url: format!("http://{addr}/stale.tgz"),
                sha256: stale_sha,
            },
            &embedded.meta().version,
            embedded.bundle_sha256(),
            Arc::clone(&catalog),
            Arc::clone(&validator),
        )
        .await
        .unwrap_err();
        assert!(matches!(err_stale, WebCliError::SyncFailed(_)));
        assert_eq!(
            load_active_synced_dir(
                &cache_dir,
                &embedded.meta().version,
                embedded.bundle_sha256(),
            )
            .unwrap(),
            rev1_dir
        );

        // 3. Missing version ("0.0.0") MUST also fail without touching current.json or rev1
        let err_nover = sync_upstream(
            &cache_dir,
            &UpstreamSource::TarballUrl {
                url: format!("http://{addr}/nover.tgz"),
                sha256: missing_ver_sha,
            },
            &embedded.meta().version,
            embedded.bundle_sha256(),
            Arc::clone(&catalog),
            Arc::clone(&validator),
        )
        .await
        .unwrap_err();
        assert!(matches!(err_nover, WebCliError::SyncFailed(_)));
        assert_eq!(
            load_active_synced_dir(
                &cache_dir,
                &embedded.meta().version,
                embedded.bundle_sha256(),
            )
            .unwrap(),
            rev1_dir
        );

        // 4. Subsequent sync to v2.3.0 retains previous rev1_dir during swap
        let rep2 = sync_upstream(
            &cache_dir,
            &UpstreamSource::TarballUrl {
                url: format!("http://{addr}/v230.tgz"),
                sha256: v230_sha,
            },
            &embedded.meta().version,
            embedded.bundle_sha256(),
            Arc::clone(&catalog),
            Arc::clone(&validator),
        )
        .await
        .unwrap();
        assert_eq!(rep2.version, "2.3.0");
        assert!(
            rev1_dir.is_dir(),
            "previously active rev-* must be retained across swap for in-flight snapshots"
        );

        server_task.abort();
    }
}
