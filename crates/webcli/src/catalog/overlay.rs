use crate::catalog::bundle::EmbeddedBundle;
use crate::catalog::manifest::{
    parse_manifest, CommandSpec, ManifestEntry, SiteCapabilities, SiteSummary,
    FACADE_COMMENTS_SITES, FACADE_READ_SITES, FACADE_SEARCH_SITES,
};
use crate::config::{AdapterOrigin, CatalogStats, WebCliConfig};
use crate::error::WebCliError;
use regex::Regex;
use semver::Version;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

static NEXT_SNAPSHOT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Layer {
    External,
    Synced,
    Embedded,
}

impl From<Layer> for AdapterOrigin {
    fn from(layer: Layer) -> Self {
        match layer {
            Layer::External => AdapterOrigin::External,
            Layer::Synced => AdapterOrigin::Synced,
            Layer::Embedded => AdapterOrigin::Embedded,
        }
    }
}

impl From<AdapterOrigin> for Layer {
    fn from(origin: AdapterOrigin) -> Self {
        match origin {
            AdapterOrigin::External => Layer::External,
            AdapterOrigin::Synced => Layer::Synced,
            AdapterOrigin::Embedded => Layer::Embedded,
        }
    }
}

/// Checks whether a Tier 2 synced upstream snapshot is fresh relative to the binary's
/// compiled-in Tier 3 embedded bundle.
///
/// Rules (spec §5.3 / Review Focus #4):
/// - `synced.semver > embedded.semver` => `true`
/// - `synced.semver == embedded.semver` => `true` ONLY when `base_embedded_sha == embedded_sha`
/// - `synced.semver < embedded.semver` or invalid semver => `false`
pub fn is_synced_fresh(
    synced_ver: &str,
    base_embedded_sha: &str,
    embedded_ver: &str,
    embedded_sha: &str,
) -> bool {
    let Ok(synced) = Version::parse(synced_ver.trim()) else {
        return false;
    };
    let Ok(embedded) = Version::parse(embedded_ver.trim()) else {
        return false;
    };
    if synced > embedded {
        true
    } else if synced == embedded {
        !embedded_sha.is_empty() && base_embedded_sha == embedded_sha
    } else {
        false
    }
}

fn sanitize_rel_path(rel: &str) -> Option<String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn login_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\bloginUrl\s*:\s*['"]([^'"]+)['"]"#).expect("valid regex"))
}

fn extract_login_url_literal(js_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(js_bytes).ok()?;
    let cap = login_url_regex().captures(text)?;
    Some(cap.get(1)?.as_str().to_string())
}

#[derive(Debug, serde::Deserialize)]
struct SyncMetaHeader {
    upstream_version: String,
    base_embedded_sha256: String,
}

pub struct CatalogSnapshot {
    pub snapshot_id: u64,
    pub commands: BTreeMap<String, CommandSpec>,
    pub aliases: BTreeMap<String, String>,
    pub sites: BTreeMap<String, SiteCapabilities>,
    pub site_login_urls: HashMap<String, String>,
    pub synced_active: bool,
    external_dir: Option<PathBuf>,
    synced_dir: Option<PathBuf>,
    embedded: &'static EmbeddedBundle,
}

impl std::fmt::Debug for CatalogSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogSnapshot")
            .field("snapshot_id", &self.snapshot_id)
            .field("commands", &self.commands.len())
            .field("sites", &self.sites.len())
            .field("synced_active", &self.synced_active)
            .finish()
    }
}

impl CatalogSnapshot {
    pub fn build(
        config: &WebCliConfig,
        embedded: &'static EmbeddedBundle,
        synced_dir: Option<PathBuf>,
        external_entries: Vec<ManifestEntry>,
    ) -> Result<Self, WebCliError> {
        let snapshot_id = NEXT_SNAPSHOT_ID.fetch_add(1, Ordering::Relaxed);
        let disabled: HashSet<String> = config
            .disabled_sites
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();

        // Validate synced_dir freshness if sync-meta.json is present
        let active_synced_dir = synced_dir.filter(|dir| {
            let meta_path = dir.join("sync-meta.json");
            if let Ok(raw) = fs::read(&meta_path) {
                if let Ok(meta) = serde_json::from_slice::<SyncMetaHeader>(&raw) {
                    return is_synced_fresh(
                        &meta.upstream_version,
                        &meta.base_embedded_sha256,
                        &embedded.meta().version,
                        embedded.bundle_sha256(),
                    );
                }
                return false;
            }
            dir.join("cli-manifest.json").is_file()
        });

        let synced_active = active_synced_dir.is_some();
        let mut commands: BTreeMap<String, CommandSpec> = BTreeMap::new();
        let mut aliases: BTreeMap<String, String> = BTreeMap::new();

        // 1. Load active base layer (Tier 2 Synced OR Tier 3 Embedded) unless builtins disabled
        if !config.disable_builtins {
            let (base_entries, base_origin) = if let Some(ref sdir) = active_synced_dir {
                let bytes = fs::read(sdir.join("cli-manifest.json")).map_err(|e| {
                    WebCliError::Other(format!(
                        "read synced cli-manifest.json in {}: {e}",
                        sdir.display()
                    ))
                })?;
                (parse_manifest(&bytes)?, AdapterOrigin::Synced)
            } else if let Some(bytes) = embedded.get("cli-manifest.json") {
                (parse_manifest(bytes)?, AdapterOrigin::Embedded)
            } else {
                (Vec::new(), AdapterOrigin::Embedded)
            };

            for entry in base_entries {
                if disabled.contains(&entry.site.to_ascii_lowercase()) {
                    continue;
                }
                let spec = CommandSpec::from_manifest(entry, base_origin)?;
                Self::insert_command(&mut commands, &mut aliases, spec);
            }
        }

        // 2. Apply Tier 1 External entries (exempt from disabled_sites & disable_builtins)
        for entry in external_entries {
            let spec = CommandSpec::from_manifest(entry, AdapterOrigin::External)?;
            Self::insert_command(&mut commands, &mut aliases, spec);
        }

        // 3. Build site_login_urls from <site>/auth.js in effective layers
        let mut site_login_urls: HashMap<String, String> = HashMap::new();
        let mut active_sites: BTreeMap<String, Vec<&CommandSpec>> = BTreeMap::new();
        for spec in commands.values() {
            active_sites.entry(spec.site.clone()).or_default().push(spec);
        }

        let mut snapshot = Self {
            snapshot_id,
            commands: BTreeMap::new(),
            aliases: BTreeMap::new(),
            sites: BTreeMap::new(),
            site_login_urls: HashMap::new(),
            synced_active,
            external_dir: config.external_adapters_dir.clone(),
            synced_dir: active_synced_dir,
            embedded,
        };

        for site in active_sites.keys() {
            let auth_rel = format!("{site}/auth.js");
            let preferred_layer = if snapshot.external_dir.is_some() {
                Layer::External
            } else if snapshot.synced_active {
                Layer::Synced
            } else {
                Layer::Embedded
            };
            if let Some((_, bytes)) = snapshot.resolve_file(preferred_layer, &auth_rel) {
                if let Some(url) = extract_login_url_literal(&bytes) {
                    site_login_urls.insert(site.clone(), url);
                }
            }
        }

        // 4. Build SiteCapabilities index
        let mut sites: BTreeMap<String, SiteCapabilities> = BTreeMap::new();
        for (site, specs) in &active_sites {
            let domain = specs.iter().find_map(|s| s.domain.clone());
            let mut cmd_names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
            cmd_names.sort();
            let has_auth_whoami = specs.iter().any(|s| s.name == "whoami");
            let has_auth_login = specs.iter().any(|s| s.name == "login");
            let site_lc = site.to_ascii_lowercase();
            let has_facade_search = FACADE_SEARCH_SITES.contains(&site_lc.as_str());
            let has_facade_read = FACADE_READ_SITES.contains(&site_lc.as_str());
            let has_facade_comments = FACADE_COMMENTS_SITES.contains(&site_lc.as_str());
            let login_url = site_login_urls.get(site).cloned();

            sites.insert(
                site.clone(),
                SiteCapabilities {
                    site: site.clone(),
                    domain,
                    commands: cmd_names,
                    has_facade_search,
                    has_facade_read,
                    has_facade_comments,
                    has_auth_whoami,
                    has_auth_login,
                    login_url,
                },
            );
        }

        snapshot.commands = commands;
        snapshot.aliases = aliases;
        snapshot.sites = sites;
        snapshot.site_login_urls = site_login_urls;
        Ok(snapshot)
    }

    fn insert_command(
        commands: &mut BTreeMap<String, CommandSpec>,
        aliases: &mut BTreeMap<String, String>,
        spec: CommandSpec,
    ) {
        let canonical = spec.canonical_key();
        // Reclaim any old aliases pointing to this canonical command when overriding
        aliases.retain(|_, target| target != &canonical);
        for alias in &spec.aliases {
            let alias_key = format!("{}/{}", spec.site, alias);
            if alias_key != canonical {
                aliases.insert(alias_key, canonical.clone());
            }
        }
        commands.insert(canonical, spec);
    }

    pub fn resolve_command(&self, site: &str, name: &str) -> Option<&CommandSpec> {
        let key = format!("{site}/{name}");
        if let Some(spec) = self.commands.get(&key) {
            return Some(spec);
        }
        if let Some(canonical) = self.aliases.get(&key) {
            return self.commands.get(canonical);
        }
        // Fallback case-insensitive lookup
        let lc_site = site.to_ascii_lowercase();
        let lc_name = name.to_ascii_lowercase();
        let lc_key = format!("{lc_site}/{lc_name}");
        if let Some(spec) = self.commands.get(&lc_key) {
            return Some(spec);
        }
        self.aliases
            .get(&lc_key)
            .and_then(|canonical| self.commands.get(canonical))
    }

    /// Resolves a relative adapter file path inside the closed snapshot.
    ///
    /// Closed-snapshot invariant (spec §5.3):
    /// - `Layer::Embedded` reads ONLY from the embedded bundle.
    /// - `Layer::Synced` reads ONLY from `synced_dir/clis/...` and NEVER falls back to `Embedded`.
    /// - `Layer::External` reads from `external_dir` first, and if missing falls back ONLY to
    ///   the active base layer (`Synced` when `synced_active`, otherwise `Embedded`).
    pub fn resolve_file(&self, layer: Layer, clean_rel_path: &str) -> Option<(Layer, Vec<u8>)> {
        let rel = sanitize_rel_path(clean_rel_path)?;
        match layer {
            Layer::Embedded => {
                let key = format!("clis/{rel}");
                self.embedded
                    .get(&key)
                    .map(|bytes| (Layer::Embedded, bytes.to_vec()))
            }
            Layer::Synced => {
                let sdir = self.synced_dir.as_ref()?;
                let path = sdir.join("clis").join(&rel);
                fs::read(&path).ok().map(|bytes| (Layer::Synced, bytes))
            }
            Layer::External => {
                if let Some(ref edir) = self.external_dir {
                    let direct = edir.join(&rel);
                    if direct.is_file() {
                        if let Ok(bytes) = fs::read(&direct) {
                            return Some((Layer::External, bytes));
                        }
                    }
                    let nested = edir.join("clis").join(&rel);
                    if nested.is_file() {
                        if let Ok(bytes) = fs::read(&nested) {
                            return Some((Layer::External, bytes));
                        }
                    }
                }
                let base_layer = if self.synced_active {
                    Layer::Synced
                } else {
                    Layer::Embedded
                };
                self.resolve_file(base_layer, &rel)
            }
        }
    }

    pub fn active_base_layer(&self) -> Layer {
        if self.synced_active {
            Layer::Synced
        } else {
            Layer::Embedded
        }
    }

    pub fn embedded(&self) -> &'static EmbeddedBundle {
        self.embedded
    }

    pub fn sites_summary(&self) -> Vec<SiteSummary> {
        self.sites
            .values()
            .map(|cap| SiteSummary {
                site: cap.site.clone(),
                domain: cap.domain.clone(),
                command_count: cap.commands.len(),
                has_facade_search: cap.has_facade_search,
                has_facade_read: cap.has_facade_read,
                has_facade_comments: cap.has_facade_comments,
                has_auth_whoami: cap.has_auth_whoami,
                has_auth_login: cap.has_auth_login,
            })
            .collect()
    }

    pub fn site_capabilities(&self, site: &str) -> Option<SiteCapabilities> {
        self.sites
            .get(site)
            .or_else(|| self.sites.get(&site.to_ascii_lowercase()))
            .cloned()
    }

    pub fn search_commands(&self, query: &str) -> Vec<CommandSpec> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.commands.values().cloned().collect();
        }
        self.commands
            .values()
            .filter(|c| {
                c.site.to_ascii_lowercase().contains(&q)
                    || c.name.to_ascii_lowercase().contains(&q)
                    || c.description.to_ascii_lowercase().contains(&q)
                    || c.aliases
                        .iter()
                        .any(|a| a.to_ascii_lowercase().contains(&q))
            })
            .cloned()
            .collect()
    }

    pub fn stats(&self) -> CatalogStats {
        let external_count = self
            .commands
            .values()
            .filter(|c| c.origin == AdapterOrigin::External)
            .count();
        CatalogStats {
            snapshot_id: self.snapshot_id,
            site_count: self.sites.len(),
            command_count: self.commands.len(),
            external_count,
            synced_active: self.synced_active,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::manifest::CommandAccess;
    use tempfile::TempDir;

    fn dummy_entry(site: &str, name: &str, aliases: &[&str]) -> ManifestEntry {
        ManifestEntry {
            site: site.to_string(),
            name: name.to_string(),
            aliases: aliases.iter().map(|s| s.to_string()).collect(),
            description: format!("{site} {name}"),
            access: CommandAccess::Read,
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

    #[test]
    fn synced_freshness_rejects_same_semver_with_mismatched_embedded_sha() {
        // Review Focus #4: rebuilt binary with same semver invalidates stale Tier 2
        assert!(!is_synced_fresh("2.1.0", "old-sha", "2.1.0", "new-sha"));
        assert!(is_synced_fresh("2.1.0", "same-sha", "2.1.0", "same-sha"));
        assert!(is_synced_fresh("2.2.0", "old-sha", "2.1.0", "new-sha"));
        assert!(!is_synced_fresh("2.0.9", "same-sha", "2.1.0", "same-sha"));
        assert!(!is_synced_fresh("not-semver", "same-sha", "2.1.0", "same-sha"));
    }

    #[test]
    fn closed_snapshot_synced_never_falls_back_to_embedded() {
        let tmp = TempDir::new().unwrap();
        let synced_dir = tmp.path().join("rev-1");
        fs::create_dir_all(synced_dir.join("clis/demo")).unwrap();
        fs::write(
            synced_dir.join("clis/demo/hello.js"),
            "export const x = 'synced';",
        )
        .unwrap();
        let manifest = vec![dummy_entry("demo", "hello", &[])];
        fs::write(
            synced_dir.join("cli-manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        let ext_dir = tmp.path().join("external");
        fs::create_dir_all(ext_dir.join("custom")).unwrap();
        fs::write(ext_dir.join("custom/one.js"), "export const y = 1;").unwrap();

        let cfg = WebCliConfig {
            external_adapters_dir: Some(ext_dir),
            ..Default::default()
        };

        let snap = CatalogSnapshot::build(
            &cfg,
            EmbeddedBundle::load(),
            Some(synced_dir),
            vec![dummy_entry("custom", "one", &[])],
        )
        .unwrap();

        assert!(snap.synced_active);

        // Synced resolves its own file
        let (layer, data) = snap.resolve_file(Layer::Synced, "demo/hello.js").unwrap();
        assert_eq!(layer, Layer::Synced);
        assert_eq!(data, b"export const x = 'synced';");

        // Synced NEVER falls back to Embedded even though bilibili/search.js exists in Embedded
        assert!(snap.resolve_file(Layer::Synced, "bilibili/search.js").is_none());

        // External resolves its own file, and falls back to active base (Synced), NOT Embedded
        let (layer, _) = snap.resolve_file(Layer::External, "custom/one.js").unwrap();
        assert_eq!(layer, Layer::External);
        let (layer, _) = snap.resolve_file(Layer::External, "demo/hello.js").unwrap();
        assert_eq!(layer, Layer::Synced);
        assert!(snap
            .resolve_file(Layer::External, "bilibili/search.js")
            .is_none());

        // Path traversal is always rejected
        assert!(snap.resolve_file(Layer::Embedded, "../cli-manifest.json").is_none());
    }

    #[test]
    fn disabled_sites_filters_tier2_and_tier3_but_preserves_external() {
        let mut cfg = WebCliConfig::default();
        cfg.disabled_sites.insert("bilibili".to_string());
        cfg.disabled_sites.insert("myext".to_string());

        let snap = CatalogSnapshot::build(
            &cfg,
            EmbeddedBundle::load(),
            None,
            vec![dummy_entry("myext", "run", &["r"])],
        )
        .unwrap();

        assert!(snap.resolve_command("bilibili", "search").is_none());
        assert!(snap.site_capabilities("bilibili").is_none());
        assert!(snap.resolve_command("myext", "run").is_some());
        assert!(snap.resolve_command("myext", "r").is_some());
    }

    #[test]
    fn embedded_catalog_extracts_login_urls_and_capabilities() {
        let cfg = WebCliConfig::default();
        let snap = CatalogSnapshot::build(&cfg, EmbeddedBundle::load(), None, vec![]).unwrap();

        assert_eq!(snap.sites.len(), 172);
        assert_eq!(snap.commands.len(), 1232);
        assert!(snap.site_login_urls.len() >= 60);
        assert_eq!(
            snap.site_login_urls.get("bilibili").map(String::as_str),
            Some("https://passport.bilibili.com/login")
        );

        let xhs = snap.site_capabilities("xiaohongshu").unwrap();
        assert!(xhs.has_facade_search);
        assert!(xhs.has_facade_read);
        assert!(xhs.has_facade_comments);
        assert!(xhs.has_auth_whoami);
        assert!(xhs.has_auth_login);

        let douban = snap.site_capabilities("douban").unwrap();
        assert!(douban.has_facade_search);
        assert!(douban.has_facade_read);
        assert!(!douban.has_facade_comments);
    }
}
