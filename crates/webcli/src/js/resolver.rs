use crate::catalog::bundle::EmbeddedBundle;
use crate::catalog::overlay::{CatalogSnapshot, Layer};
use crate::js::host_ops::builtin_node_module_source;
use crate::js::sdk_glue::{
    load_sdk_module_source, resolve_opencli_subpath, resolve_vendor_specifier,
};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{Ctx, Error as QError, Module, Result as QResult};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Shared state read by both `WebCliResolver` and `WebCliLoader` inside a QuickJS runtime.
#[derive(Clone)]
pub struct ModuleStore {
    pub snapshot: Arc<RwLock<Arc<CatalogSnapshot>>>,
    /// Optional staging directories keyed by staging ID, used by `validate_staged_module`.
    pub staged_dirs: Arc<RwLock<HashMap<u64, PathBuf>>>,
}

impl ModuleStore {
    pub fn new(snapshot: Arc<CatalogSnapshot>) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(snapshot)),
            staged_dirs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn update_snapshot(&self, snapshot: Arc<CatalogSnapshot>) {
        *self.snapshot.write().unwrap() = snapshot;
    }

    pub fn current_snapshot(&self) -> Arc<CatalogSnapshot> {
        Arc::clone(&self.snapshot.read().unwrap())
    }

    pub fn register_staged_dir(&self, id: u64, dir: PathBuf) {
        self.staged_dirs.write().unwrap().insert(id, dir);
    }

    pub fn unregister_staged_dir(&self, id: u64) {
        self.staged_dirs.write().unwrap().remove(&id);
    }
}

pub fn layer_tag(layer: Layer) -> &'static str {
    match layer {
        Layer::External => "external",
        Layer::Synced => "synced",
        Layer::Embedded => "embedded",
    }
}

pub fn parse_layer_tag(tag: &str) -> Option<Layer> {
    match tag {
        "external" => Some(Layer::External),
        "synced" => Some(Layer::Synced),
        "embedded" => Some(Layer::Embedded),
        _ => None,
    }
}

pub fn format_snapshot_module_key(snapshot_id: u64, layer: Layer, clean_rel_path: &str) -> String {
    format!("{}:{}:{}", snapshot_id, layer_tag(layer), clean_rel_path)
}

pub fn format_staged_module_key(stage_id: u64, clean_rel_path: &str) -> String {
    format!("stage:{stage_id}:{clean_rel_path}")
}

/// Resolves a relative specifier (`./...` or `../...`) against a POSIX base path,
/// returning `None` if `..` escapes above the layer root.
pub fn resolve_relative_clean(base_rel_path: &str, specifier: &str) -> Option<String> {
    if specifier.contains('\0') || specifier.contains('\\') {
        return None;
    }
    let parent = match base_rel_path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    };
    let mut parts: Vec<&str> = if parent.is_empty() {
        Vec::new()
    } else {
        parent.split('/').filter(|s| !s.is_empty()).collect()
    };

    for comp in Path::new(specifier).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                // Block escaping above layer root!
                parts.pop()?;
            }
            Component::Normal(s) => {
                parts.push(s.to_str()?);
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

pub struct WebCliResolver {
    store: ModuleStore,
}

impl WebCliResolver {
    pub fn new(store: ModuleStore) -> Self {
        Self { store }
    }
}

impl Resolver for WebCliResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> QResult<String> {
        // 1. Builtin Node modules (node:* and 5 bare builtins)
        if builtin_node_module_source(name).is_some() {
            return Ok(match name {
                "fs" => "node:fs".to_string(),
                "path" => "node:path".to_string(),
                "os" => "node:os".to_string(),
                "http" => "node:http".to_string(),
                "child_process" => "node:child_process".to_string(),
                other => other.to_string(),
            });
        }

        // 2. @jackwener/opencli/* SDK subpaths
        if let Some(sdk_key) = resolve_opencli_subpath(name) {
            return Ok(sdk_key.to_string());
        }

        // 3. Vendor modules
        if let Some(vendor_key) = resolve_vendor_specifier(name) {
            return Ok(vendor_key.to_string());
        }

        // 4. Direct canonical keys (from Rust `Module::import` calls)
        if name.starts_with("sdk:") || name.starts_with("vendor:") || name.starts_with("stage:") {
            return Ok(name.to_string());
        }
        if parse_snapshot_key(name).is_some() {
            return Ok(name.to_string());
        }

        // 5. Relative imports
        if name.starts_with("./") || name.starts_with("../") {
            // Relative inside sdk:*
            if let Some(sdk_base) = base.strip_prefix("sdk:") {
                let clean = resolve_relative_clean(sdk_base, name)
                    .ok_or_else(|| QError::new_resolving(base, name))?;
                return Ok(format!("sdk:{clean}"));
            }

            // Relative inside stage:<id>:<rel>
            if let Some((stage_id, base_rel)) = parse_staged_key(base) {
                let clean = resolve_relative_clean(base_rel, name)
                    .ok_or_else(|| QError::new_resolving(base, name))?;
                return Ok(format_staged_module_key(stage_id, &clean));
            }

            // Relative inside <snapshot_id>:<layer>:<rel>
            if let Some((snap_id, layer, base_rel)) = parse_snapshot_key(base) {
                let clean = resolve_relative_clean(base_rel, name)
                    .ok_or_else(|| QError::new_resolving(base, name))?;
                // Check which layer actually satisfies this file under closed-snapshot rules
                let snap = self.store.current_snapshot();
                if snap.snapshot_id == snap_id {
                    if let Some((resolved_layer, _)) = snap.resolve_file(layer, &clean) {
                        return Ok(format_snapshot_module_key(snap_id, resolved_layer, &clean));
                    }
                }
                return Ok(format_snapshot_module_key(snap_id, layer, &clean));
            }
        }

        Err(QError::new_resolving(base, name))
    }
}

pub struct WebCliLoader {
    store: ModuleStore,
}

impl WebCliLoader {
    pub fn new(store: ModuleStore) -> Self {
        Self { store }
    }
}

impl Loader for WebCliLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> QResult<Module<'js, Declared>> {
        // 1. Node builtins
        if let Some(src) = builtin_node_module_source(name) {
            return Module::declare(ctx.clone(), name, src);
        }

        // 2. SDK modules
        if let Some(sdk_rel) = name.strip_prefix("sdk:") {
            let bundle = EmbeddedBundle::load();
            if let Some(src) = load_sdk_module_source(sdk_rel, bundle) {
                return Module::declare(ctx.clone(), name, src);
            }
            return Err(QError::new_loading_message(
                name,
                format!("SDK module not found: {sdk_rel}"),
            ));
        }

        // 3. Vendor modules
        if let Some(vendor_file) = name.strip_prefix("vendor:") {
            let bundle = EmbeddedBundle::load();
            let key = format!("vendor/{vendor_file}");
            if let Some(bytes) = bundle.get(&key) {
                return Module::declare(ctx.clone(), name, bytes);
            }
            return Err(QError::new_loading_message(
                name,
                format!("Vendor module not found: {vendor_file}"),
            ));
        }

        // 4. Staged directory modules (for sync_upstream validation)
        if let Some((stage_id, rel_path)) = parse_staged_key(name) {
            let dir_opt = self.store.staged_dirs.read().unwrap().get(&stage_id).cloned();
            if let Some(dir) = dir_opt {
                let full = dir.join(rel_path);
                if let Ok(bytes) = std::fs::read(&full) {
                    return Module::declare(ctx.clone(), name, bytes);
                }
            }
            return Err(QError::new_loading_message(
                name,
                format!("Staged module not found: {rel_path}"),
            ));
        }

        // 5. Closed-snapshot adapter modules: <snapshot_id>:<layer>:<clean_rel_path>
        if let Some((snap_id, layer, rel_path)) = parse_snapshot_key(name) {
            let snap = self.store.current_snapshot();
            if snap.snapshot_id != snap_id {
                return Err(QError::new_loading_message(
                    name,
                    format!(
                        "Snapshot mismatch: requested {}, active {}",
                        snap_id, snap.snapshot_id
                    ),
                ));
            }
            if let Some((_, bytes)) = snap.resolve_file(layer, rel_path) {
                return Module::declare(ctx.clone(), name, bytes);
            }
            return Err(QError::new_loading_message(
                name,
                format!("Adapter module not found in layer {:?}: {rel_path}", layer),
            ));
        }

        Err(QError::new_loading(name))
    }
}

pub fn parse_snapshot_key(key: &str) -> Option<(u64, Layer, &str)> {
    let (id_str, rest) = key.split_once(':')?;
    let snap_id = id_str.parse::<u64>().ok()?;
    let (layer_str, rel_path) = rest.split_once(':')?;
    let layer = parse_layer_tag(layer_str)?;
    if rel_path.is_empty() {
        return None;
    }
    Some((snap_id, layer, rel_path))
}

pub fn parse_staged_key(key: &str) -> Option<(u64, &str)> {
    let rest = key.strip_prefix("stage:")?;
    let (id_str, rel_path) = rest.split_once(':')?;
    let stage_id = id_str.parse::<u64>().ok()?;
    if rel_path.is_empty() {
        return None;
    }
    Some((stage_id, rel_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_resolution_blocks_root_escape() {
        assert_eq!(
            resolve_relative_clean("rednote/search.js", "../xiaohongshu/search.js").as_deref(),
            Some("xiaohongshu/search.js")
        );
        assert_eq!(
            resolve_relative_clean("douyin/hashtag.js", "./_shared/browser-fetch.js").as_deref(),
            Some("douyin/_shared/browser-fetch.js")
        );
        // Escaping past root must fail
        assert_eq!(
            resolve_relative_clean("rednote/search.js", "../../cli-manifest.json"),
            None
        );
        assert_eq!(resolve_relative_clean("a.js", "../secret.js"), None);
    }
}
