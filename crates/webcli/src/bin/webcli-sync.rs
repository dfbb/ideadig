use clap::Parser;
use flate2::read::GzDecoder;
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use tar::Archive;

#[derive(Parser, Debug)]
#[command(name = "webcli-sync", about = "Build-time upstream asset sync tool for webcli")]
struct Args {
    /// Sync from a local OpenCLI checkout directory
    #[arg(long, conflicts_with_all = ["from_npm", "from_github"])]
    from_local: Option<PathBuf>,

    /// Sync from npm package (e.g. @jackwener/opencli or @jackwener/opencli@2.1.0)
    #[arg(long, conflicts_with_all = ["from_local", "from_github"])]
    from_npm: Option<String>,

    /// Sync from GitHub repo (default: jackwener/OpenCLI when no --from-* flag is given)
    #[arg(long, conflicts_with_all = ["from_local", "from_npm"])]
    from_github: Option<String>,

    /// Git ref for --from-github (tag, branch, or commit)
    #[arg(long = "ref", default_value = "main")]
    git_ref: String,

    /// Output assets directory
    #[arg(long, default_value = "crates/webcli/assets")]
    out: PathBuf,
}

#[derive(Serialize)]
struct UpstreamMeta {
    version: String,
    source: String,
    commit: String,
    bundle_sha256: String,
    file_count: usize,
}

const SDK_ROOTS: &[&str] = &[
    "registry-api.ts",
    "registry.ts",
    "errors.ts",
    "types.ts",
    "utils.ts",
    "logger.ts",
    "constants.ts",
    "snapshotFormatter.ts",
    "observation/redaction.ts",
    "browser/page.ts",
    "browser/base-page.ts",
    "browser/utils.ts",
    "browser/article-extract.ts",
    "download/index.ts",
    "download/article-download.ts",
    "download/media-download.ts",
    "download/progress.ts",
    "pipeline/index.ts",
];

const SDK_EXCLUDED: &[&str] = &[
    "browser/cdp.ts",
    "browser/daemon-lifecycle.ts",
    "node-network.ts",
    "daemon.ts",
    "main.ts",
    "cli.ts",
];

pub fn filter_runtime_cli_file(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    if norm.is_empty() || norm.starts_with('/') {
        return false;
    }
    let parts: Vec<&str> = norm.split('/').collect();
    if parts.iter().any(|p| *p == "__fixtures__" || *p == "..") {
        return false;
    }
    let filename = *parts.last().unwrap_or(&"");
    if filename.contains(".test.") {
        return false;
    }
    if filename == "test-utils.js" {
        return false;
    }
    if norm == "twitter/test-dom-utils.js" || norm == "linkedin-learning/test-helpers.js" {
        return false;
    }
    norm.ends_with(".js") || norm == "douyin/detail.LICENSE"
}

pub fn extract_allowlisted_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return false;
    }
    let p = Path::new(path);
    for comp in p.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return false,
        }
    }
    if path == "cli-manifest.json" || path == "package.json" {
        return true;
    }
    if let Some(rest) = path.strip_prefix("clis/") {
        return filter_runtime_cli_file(rest);
    }
    false
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn copy_filtered_clis(src_clis: &Path, dst_clis: &Path) -> Result<usize, String> {
    let mut count = 0usize;
    let mut stack = vec![src_clis.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .map_err(|e| format!("read_dir {}: {e}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("dir entry: {e}"))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|s| s.to_str()) == Some("__fixtures__") {
                    continue;
                }
                stack.push(path);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(src_clis)
                    .map_err(|e| format!("strip prefix: {e}"))?
                    .to_string_lossy()
                    .replace('\\', "/");
                if filter_runtime_cli_file(&rel) {
                    let target = dst_clis.join(&rel);
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
                    }
                    fs::copy(&path, &target)
                        .map_err(|e| format!("copy {} -> {}: {e}", path.display(), target.display()))?;
                    count += 1;
                }
            }
        }
    }
    Ok(count)
}

fn collect_sdk_ts_closure(src_root: &Path) -> Result<Vec<String>, String> {
    let excluded: HashSet<&str> = SDK_EXCLUDED.iter().copied().collect();
    let import_re = Regex::new(
        r#"(?:import|export)\s+(?:type\s+)?(?:[\s\S]*?\s+from\s+)?["']([^"']+)["']|import\(\s*["']([^"']+)["']\s*\)"#,
    )
    .map_err(|e| e.to_string())?;

    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = SDK_ROOTS.iter().map(|s| s.to_string()).collect();

    while let Some(rel) = queue.pop_front() {
        if visited.contains(&rel) || excluded.contains(rel.as_str()) || rel.ends_with(".test.ts") {
            continue;
        }
        let full = src_root.join(&rel);
        if !full.is_file() {
            continue;
        }
        let content = fs::read_to_string(&full)
            .map_err(|e| format!("read {}: {e}", full.display()))?;
        visited.insert(rel.clone());

        let base_dir = Path::new(&rel).parent().unwrap_or(Path::new(""));
        for cap in import_re.captures_iter(&content) {
            let spec = cap
                .get(1)
                .or_else(|| cap.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            if !spec.starts_with('.') {
                continue;
            }
            let joined = base_dir.join(spec);
            let mut norm_parts: Vec<&str> = Vec::new();
            for comp in joined.components() {
                match comp {
                    Component::Normal(s) => {
                        if let Some(st) = s.to_str() {
                            norm_parts.push(st);
                        }
                    }
                    Component::ParentDir => {
                        norm_parts.pop();
                    }
                    Component::CurDir => {}
                    _ => {}
                }
            }
            let mut target = norm_parts.join("/");
            if let Some(stem) = target.strip_suffix(".js") {
                target = format!("{stem}.ts");
            } else if !target.ends_with(".ts") {
                target = format!("{target}.ts");
            }
            if !visited.contains(&target) && !excluded.contains(target.as_str()) {
                queue.push_back(target);
            }
        }
    }

    let mut out: Vec<String> = visited.into_iter().collect();
    out.sort();
    Ok(out)
}

fn strip_sdk_ts_to_esm(src_root: &Path, dst_sdk: &Path) -> Result<usize, String> {
    let files = collect_sdk_ts_closure(src_root)?;
    if files.is_empty() {
        return Err(format!("no SDK files found under {}", src_root.display()));
    }
    fs::create_dir_all(dst_sdk).map_err(|e| format!("mkdir sdk: {e}"))?;

    let manifest_json = serde_json::to_string(&files).map_err(|e| e.to_string())?;
    let script = r#"
const fs = require('node:fs');
const path = require('node:path');
const { stripTypeScriptTypes } = require('node:module');
const [srcRoot, dstRoot, filesJson] = process.argv.slice(1);
const files = JSON.parse(filesJson);
for (const rel of files) {
  const srcPath = path.join(srcRoot, rel);
  const outRel = rel.replace(/\.ts$/, '.js');
  const dstPath = path.join(dstRoot, outRel);
  const code = fs.readFileSync(srcPath, 'utf8');
  const stripped = stripTypeScriptTypes(code, { mode: 'transform', sourceUrl: rel });
  fs.mkdirSync(path.dirname(dstPath), { recursive: true });
  fs.writeFileSync(dstPath, stripped, 'utf8');
}
"#;

    let output = Command::new("node")
        .arg("--no-warnings")
        .arg("-e")
        .arg(script)
        .arg("--")
        .arg(src_root)
        .arg(dst_sdk)
        .arg(&manifest_json)
        .output()
        .map_err(|e| format!("failed to execute node for TS stripping: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "node stripTypeScriptTypes failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(files.len())
}

async fn fetch_npm_tarball_files(
    client: &reqwest::Client,
    pkg: &str,
    version: Option<&str>,
) -> Result<(String, BTreeMap<String, Vec<u8>>), String> {
    let encoded_pkg = pkg.replace('/', "%2F");
    let tag = version.unwrap_or("latest");
    let meta_url = format!("https://registry.npmjs.org/{encoded_pkg}/{tag}");
    let meta: serde_json::Value = client
        .get(&meta_url)
        .send()
        .await
        .map_err(|e| format!("fetch {meta_url}: {e}"))?
        .error_for_status()
        .map_err(|e| format!("http status {meta_url}: {e}"))?
        .json()
        .await
        .map_err(|e| format!("json {meta_url}: {e}"))?;

    let resolved_ver = meta["version"]
        .as_str()
        .ok_or_else(|| format!("missing version in {meta_url}"))?
        .to_string();
    let tarball_url = meta["dist"]["tarball"]
        .as_str()
        .ok_or_else(|| format!("missing dist.tarball in {meta_url}"))?;

    let tgz_bytes = client
        .get(tarball_url)
        .send()
        .await
        .map_err(|e| format!("download {tarball_url}: {e}"))?
        .error_for_status()
        .map_err(|e| format!("http status {tarball_url}: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("bytes {tarball_url}: {e}"))?;

    let files = unpack_tgz_to_map(&tgz_bytes)?;
    Ok((resolved_ver, files))
}

fn unpack_tgz_to_map(tgz_bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let gz = GzDecoder::new(tgz_bytes);
    let mut archive = Archive::new(gz);
    let mut map = BTreeMap::new();
    for entry in archive.entries().map_err(|e| format!("tar entries: {e}"))? {
        let mut entry = entry.map_err(|e| format!("tar entry: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|e| format!("tar path: {e}"))?
            .to_string_lossy()
            .replace('\\', "/");
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("tar read {path}: {e}"))?;
        map.insert(path, buf);
    }
    Ok(map)
}

fn pack_domino_esm(files: &BTreeMap<String, Vec<u8>>) -> Result<String, String> {
    let require_re = Regex::new(r"(^|[^.\w$])require\(").map_err(|e| e.to_string())?;
    let mut lib_entries: Vec<(String, String)> = Vec::new();

    for (path, bytes) in files {
        if let Some(name) = path.strip_prefix("package/lib/") {
            if name.ends_with(".js") && !name.contains('/') {
                let raw = String::from_utf8(bytes.clone())
                    .map_err(|e| format!("utf8 domino {path}: {e}"))?;
                let rewritten = require_re.replace_all(&raw, "${1}__cjs_require(").into_owned();
                lib_entries.push((format!("./{name}"), rewritten));
            }
        }
    }

    if lib_entries.is_empty() {
        return Err("no package/lib/*.js entries found in @mixmark-io/domino".to_string());
    }

    let mut out = String::with_capacity(512 * 1024);
    out.push_str("// Auto-packed single-file zero-require ESM bundle of @mixmark-io/domino/lib/*.js\n");
    out.push_str("const __cjs_modules = {\n");
    for (key, body) in &lib_entries {
        out.push_str(&format!(
            "  {}: function(module, exports, __cjs_require) {{\n{}\n  }},\n",
            serde_json::to_string(key).unwrap(),
            body
        ));
    }
    out.push_str("};\n");
    out.push_str(
        r#"const __cjs_cache = Object.create(null);
function __cjs_require(id) {
  let key = id === 'domino' ? './index.js' : id;
  if (!key.startsWith('./')) key = './' + key;
  if (!key.endsWith('.js')) key += '.js';
  if (__cjs_cache[key]) return __cjs_cache[key].exports;
  const factory = __cjs_modules[key];
  if (!factory) throw new Error('domino module not found: ' + id + ' (resolved: ' + key + ')');
  const mod = { exports: {} };
  __cjs_cache[key] = mod;
  factory(mod, mod.exports, __cjs_require);
  return mod.exports;
}
const __domino = __cjs_require('./index.js');
export default __domino;
export const createDocument = __domino.createDocument;
export const createHTMLDocument = __domino.createHTMLDocument;
export const createWindow = __domino.createWindow;
export const impl = __domino.impl;
"#,
    );
    Ok(out)
}

fn transform_turndown_esm(raw: &str) -> Result<String, String> {
    let target = "var domino = require('@mixmark-io/domino');";
    if !raw.contains(target) {
        return Err("turndown.es.js did not contain expected domino require line".to_string());
    }
    let replaced = raw.replace(target, "/* domino imported at module top level */");
    Ok(format!("import domino from '@mixmark-io/domino';\n{replaced}"))
}

fn transform_turndown_gfm_esm(raw: &str) -> Result<String, String> {
    let mut out = raw.to_string();
    if !out.contains("export default") {
        out.push_str("\nexport default { gfm, highlightedCodeBlock, strikethrough, tables, taskListItems };\n");
    }
    Ok(out)
}

fn verify_zero_require(name: &str, content: &str) -> Result<(), String> {
    let re = Regex::new(r"(^|[^.\w$])require\(").map_err(|e| e.to_string())?;
    if let Some(m) = re.find(content) {
        let start = m.start().saturating_sub(30);
        let end = (m.end() + 40).min(content.len());
        return Err(format!(
            "found forbidden require( in vendor/{name} near: {:?}",
            &content[start..end]
        ));
    }
    Ok(())
}

async fn sync_vendor(client: &reqwest::Client, dst_vendor: &Path) -> Result<usize, String> {
    fs::create_dir_all(dst_vendor).map_err(|e| format!("mkdir vendor: {e}"))?;

    // 1. @mozilla/readability
    let (_, readability) = fetch_npm_tarball_files(client, "@mozilla/readability", None).await?;
    for file in ["Readability.js", "Readability-readerable.js"] {
        let key = format!("package/{file}");
        let bytes = readability
            .get(&key)
            .ok_or_else(|| format!("missing {key} in @mozilla/readability"))?;
        fs::write(dst_vendor.join(file), bytes).map_err(|e| format!("write {file}: {e}"))?;
    }

    // 2. acorn
    let (_, acorn) = fetch_npm_tarball_files(client, "acorn", None).await?;
    let acorn_bytes = acorn
        .get("package/dist/acorn.mjs")
        .ok_or("missing package/dist/acorn.mjs in acorn")?;
    let acorn_str = String::from_utf8(acorn_bytes.clone()).map_err(|e| e.to_string())?;
    verify_zero_require("acorn.mjs", &acorn_str)?;
    fs::write(dst_vendor.join("acorn.mjs"), acorn_bytes).map_err(|e| format!("write acorn.mjs: {e}"))?;

    // 3. @mixmark-io/domino
    let (_, domino) = fetch_npm_tarball_files(client, "@mixmark-io/domino", None).await?;
    let domino_esm = pack_domino_esm(&domino)?;
    verify_zero_require("domino.mjs", &domino_esm)?;
    fs::write(dst_vendor.join("domino.mjs"), domino_esm.as_bytes())
        .map_err(|e| format!("write domino.mjs: {e}"))?;

    // 4. turndown
    let (_, turndown) = fetch_npm_tarball_files(client, "turndown", None).await?;
    let td_bytes = turndown
        .get("package/lib/turndown.es.js")
        .ok_or("missing package/lib/turndown.es.js in turndown")?;
    let td_raw = String::from_utf8(td_bytes.clone()).map_err(|e| e.to_string())?;
    let td_esm = transform_turndown_esm(&td_raw)?;
    verify_zero_require("turndown.mjs", &td_esm)?;
    fs::write(dst_vendor.join("turndown.mjs"), td_esm.as_bytes())
        .map_err(|e| format!("write turndown.mjs: {e}"))?;

    // 5. turndown-plugin-gfm
    let (_, gfm) = fetch_npm_tarball_files(client, "turndown-plugin-gfm", None).await?;
    let gfm_bytes = gfm
        .get("package/lib/turndown-plugin-gfm.es.js")
        .ok_or("missing package/lib/turndown-plugin-gfm.es.js in turndown-plugin-gfm")?;
    let gfm_raw = String::from_utf8(gfm_bytes.clone()).map_err(|e| e.to_string())?;
    let gfm_esm = transform_turndown_gfm_esm(&gfm_raw)?;
    verify_zero_require("turndown-plugin-gfm.mjs", &gfm_esm)?;
    fs::write(dst_vendor.join("turndown-plugin-gfm.mjs"), gfm_esm.as_bytes())
        .map_err(|e| format!("write turndown-plugin-gfm.mjs: {e}"))?;

    Ok(6)
}

fn compute_bundle_sha_and_count(out_dir: &Path) -> Result<(String, usize), String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut stack = vec![out_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(out_dir)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel == "upstream-meta.json" {
                    continue;
                }
                let data = fs::read(&path).map_err(|e| e.to_string())?;
                entries.push((rel, sha256_hex(&data)));
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (rel, hash) in &entries {
        hasher.update(rel.as_bytes());
        hasher.update(b":");
        hasher.update(hash.as_bytes());
        hasher.update(b"\n");
    }
    Ok((hex::encode(hasher.finalize()), entries.len()))
}

fn parse_npm_spec(spec: &str) -> (&str, Option<&str>) {
    if let Some(rest) = spec.strip_prefix('@') {
        if let Some(idx) = rest.find('@') {
            return (&spec[..idx + 1], Some(&rest[idx + 1..]));
        }
        return (spec, None);
    }
    if let Some((pkg, ver)) = spec.split_once('@') {
        (pkg, Some(ver))
    } else {
        (spec, None)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let out_dir = &args.out;

    // Recreate clean output subdirs
    for sub in ["clis", "sdk", "vendor"] {
        let p = out_dir.join(sub);
        if p.exists() {
            fs::remove_dir_all(&p)?;
        }
        fs::create_dir_all(&p)?;
    }

    let client = reqwest::Client::builder()
        .user_agent("webcli-sync/0.1.0")
        .build()?;

    let (version, source, commit, clis_count, sdk_count) = if let Some(local_dir) = &args.from_local {
        let pkg_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(local_dir.join("package.json"))?)?;
        let version = pkg_json["version"]
            .as_str()
            .unwrap_or("0.0.0")
            .to_string();

        let commit = Command::new("git")
            .arg("-C")
            .arg(local_dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|| "local".to_string());

        fs::copy(
            local_dir.join("cli-manifest.json"),
            out_dir.join("cli-manifest.json"),
        )?;
        let clis_count = copy_filtered_clis(&local_dir.join("clis"), &out_dir.join("clis"))?;
        let sdk_count = strip_sdk_ts_to_esm(&local_dir.join("src"), &out_dir.join("sdk"))?;
        (
            version,
            format!("local:{}", local_dir.display()),
            commit,
            clis_count,
            sdk_count,
        )
    } else if let Some(npm_spec) = &args.from_npm {
        let (pkg, ver) = parse_npm_spec(npm_spec);
        let (resolved_ver, files) = fetch_npm_tarball_files(&client, pkg, ver).await?;
        let mut clis_count = 0usize;
        let mut sdk_count = 0usize;
        let excluded_js: HashSet<String> = SDK_EXCLUDED
            .iter()
            .map(|s| s.replace(".ts", ".js"))
            .collect();

        for (path, bytes) in &files {
            let rel = path.strip_prefix("package/").unwrap_or(path);
            if extract_allowlisted_path(rel) {
                if rel == "cli-manifest.json" {
                    fs::write(out_dir.join("cli-manifest.json"), bytes)?;
                } else if let Some(cli_rel) = rel.strip_prefix("clis/") {
                    let target = out_dir.join("clis").join(cli_rel);
                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p)?;
                    }
                    fs::write(target, bytes)?;
                    clis_count += 1;
                }
            } else if let Some(sdk_rel) = rel.strip_prefix("dist/src/") {
                if sdk_rel.ends_with(".js")
                    && !sdk_rel.contains(".test.")
                    && !excluded_js.contains(sdk_rel)
                {
                    let target = out_dir.join("sdk").join(sdk_rel);
                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p)?;
                    }
                    fs::write(target, bytes)?;
                    sdk_count += 1;
                }
            }
        }
        (
            resolved_ver.clone(),
            format!("npm:{pkg}@{resolved_ver}"),
            format!("npm:{resolved_ver}"),
            clis_count,
            sdk_count,
        )
    } else {
        let repo = args
            .from_github
            .as_deref()
            .unwrap_or("jackwener/OpenCLI");
        let url = format!(
            "https://codeload.github.com/{repo}/tar.gz/{}",
            args.git_ref
        );
        let tgz_bytes = client
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        let files = unpack_tgz_to_map(&tgz_bytes)?;
        let tmp = std::env::temp_dir().join(format!("webcli-sync-gh-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp)?;
        let mut clis_count = 0usize;
        let mut version = "0.0.0".to_string();

        for (path, bytes) in &files {
            let rel = match path.split_once('/') {
                Some((_, rest)) => rest,
                None => continue,
            };
            if rel == "package.json" {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes) {
                    if let Some(ver) = v["version"].as_str() {
                        version = ver.to_string();
                    }
                }
            } else if extract_allowlisted_path(rel) {
                if rel == "cli-manifest.json" {
                    fs::write(out_dir.join("cli-manifest.json"), bytes)?;
                } else if let Some(cli_rel) = rel.strip_prefix("clis/") {
                    let target = out_dir.join("clis").join(cli_rel);
                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p)?;
                    }
                    fs::write(target, bytes)?;
                    clis_count += 1;
                }
            } else if let Some(src_rel) = rel.strip_prefix("src/") {
                if src_rel.ends_with(".ts") && !src_rel.contains(".test.") {
                    let target = tmp.join(src_rel);
                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p)?;
                    }
                    fs::write(target, bytes)?;
                }
            }
        }
        let sdk_count = strip_sdk_ts_to_esm(&tmp, &out_dir.join("sdk"))?;
        let _ = fs::remove_dir_all(&tmp);
        (
            version,
            format!("github:{repo}@{}", args.git_ref),
            args.git_ref.clone(),
            clis_count,
            sdk_count,
        )
    };

    let vendor_count = sync_vendor(&client, &out_dir.join("vendor")).await?;
    let (bundle_sha256, file_count) = compute_bundle_sha_and_count(out_dir)?;

    let meta = UpstreamMeta {
        version,
        source,
        commit,
        bundle_sha256,
        file_count,
    };
    fs::write(
        out_dir.join("upstream-meta.json"),
        serde_json::to_string_pretty(&meta)? + "\n",
    )?;

    println!(
        "Synced webcli assets to {}: clis={} sdk={} vendor={} total={} sha256={}",
        out_dir.display(),
        clis_count,
        sdk_count,
        vendor_count,
        meta.file_count,
        meta.bundle_sha256
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_runtime_cli_files_excludes_tests_and_keeps_license() {
        assert!(filter_runtime_cli_file("bilibili/search.js"));
        assert!(filter_runtime_cli_file("douyin/detail.LICENSE"));
        assert!(!filter_runtime_cli_file("bilibili/search.test.js"));
        assert!(!filter_runtime_cli_file("foo/bar.test.mjs"));
        assert!(!filter_runtime_cli_file("foo/__fixtures__/sample.json"));
        assert!(!filter_runtime_cli_file("test-utils.js"));
        assert!(!filter_runtime_cli_file("_shared/test-utils.js"));
        assert!(!filter_runtime_cli_file("twitter/test-dom-utils.js"));
        assert!(!filter_runtime_cli_file("linkedin-learning/test-helpers.js"));
    }

    #[test]
    fn extract_allowlisted_paths_strict() {
        assert!(extract_allowlisted_path("clis/bilibili/search.js"));
        assert!(extract_allowlisted_path("cli-manifest.json"));
        assert!(extract_allowlisted_path("package.json"));
        assert!(!extract_allowlisted_path("docs/guide.md"));
        assert!(!extract_allowlisted_path("scripts/postinstall.js"));
        assert!(!extract_allowlisted_path("../evil.js"));
        assert!(!extract_allowlisted_path("/etc/passwd"));
    }
}
