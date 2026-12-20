use crate::error::WebCliError;
use crate::ARCHIVE_BYTES;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamMeta {
    pub version: String,
    pub source: String,
    pub commit: String,
    pub bundle_sha256: String,
    pub file_count: usize,
}

impl Default for UpstreamMeta {
    fn default() -> Self {
        Self {
            version: "0.0.0".to_string(),
            source: "empty".to_string(),
            commit: String::new(),
            bundle_sha256: String::new(),
            file_count: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EmbeddedEntry {
    pub offset: usize,
    pub len: usize,
    pub sha256: [u8; 32],
}

pub struct EmbeddedBundle {
    raw: Vec<u8>,
    entries: BTreeMap<String, EmbeddedEntry>,
    meta: UpstreamMeta,
}

static EMBEDDED_BUNDLE: OnceLock<EmbeddedBundle> = OnceLock::new();

impl EmbeddedBundle {
    pub fn load() -> &'static EmbeddedBundle {
        EMBEDDED_BUNDLE.get_or_init(|| {
            Self::from_compressed(ARCHIVE_BYTES)
                .expect("failed to decode embedded webcli zstd asset archive")
        })
    }

    pub fn from_compressed(compressed: &[u8]) -> Result<Self, WebCliError> {
        let raw = zstd::decode_all(compressed)
            .map_err(|e| WebCliError::Other(format!("zstd decode embedded archive: {e}")))?;
        Self::from_raw(raw)
    }

    pub fn from_raw(raw: Vec<u8>) -> Result<Self, WebCliError> {
        if raw.len() < 4 {
            return Err(WebCliError::Other(
                "corrupted embedded archive: missing entry count".to_string(),
            ));
        }
        let mut cursor = 0usize;
        let count = u32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;

        let mut entries = BTreeMap::new();
        for _ in 0..count {
            if cursor + 4 > raw.len() {
                return Err(WebCliError::Other(
                    "corrupted embedded archive: truncated path_len".to_string(),
                ));
            }
            let path_len =
                u32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap()) as usize;
            cursor += 4;

            if cursor + path_len + 4 + 32 > raw.len() {
                return Err(WebCliError::Other(
                    "corrupted embedded archive: truncated entry header".to_string(),
                ));
            }
            let path = std::str::from_utf8(&raw[cursor..cursor + path_len])
                .map_err(|e| WebCliError::Other(format!("invalid utf8 path in archive: {e}")))?
                .to_string();
            cursor += path_len;

            let data_len =
                u32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap()) as usize;
            cursor += 4;

            let mut sha256 = [0u8; 32];
            sha256.copy_from_slice(&raw[cursor..cursor + 32]);
            cursor += 32;

            if cursor + data_len > raw.len() {
                return Err(WebCliError::Other(
                    "corrupted embedded archive: truncated entry data".to_string(),
                ));
            }
            let offset = cursor;
            cursor += data_len;

            entries.insert(
                path,
                EmbeddedEntry {
                    offset,
                    len: data_len,
                    sha256,
                },
            );
        }

        let meta = match entries.get("upstream-meta.json") {
            Some(entry) => {
                let slice = &raw[entry.offset..entry.offset + entry.len];
                serde_json::from_slice::<UpstreamMeta>(slice).map_err(|e| {
                    WebCliError::Other(format!("invalid embedded upstream-meta.json: {e}"))
                })?
            }
            None => UpstreamMeta::default(),
        };

        Ok(Self { raw, entries, meta })
    }

    pub fn get(&self, rel_path: &str) -> Option<&[u8]> {
        let norm = rel_path.trim_start_matches("./");
        let entry = self.entries.get(norm)?;
        Some(&self.raw[entry.offset..entry.offset + entry.len])
    }

    pub fn entry_meta(&self, rel_path: &str) -> Option<&EmbeddedEntry> {
        let norm = rel_path.trim_start_matches("./");
        self.entries.get(norm)
    }

    pub fn meta(&self) -> &UpstreamMeta {
        &self.meta
    }

    pub fn bundle_sha256(&self) -> &str {
        &self.meta.bundle_sha256
    }

    pub fn cli_js_paths(&self) -> impl Iterator<Item = &str> {
        self.entries
            .keys()
            .map(String::as_str)
            .filter(|p| p.starts_with("clis/") && p.ends_with(".js"))
    }

    pub fn iter_paths(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::manifest::parse_manifest;
    use std::collections::HashSet;

    #[test]
    fn embedded_bundle_loads_all_1232_commands_and_172_sites() {
        let bundle = EmbeddedBundle::load();
        assert!(!bundle.bundle_sha256().is_empty());
        assert_eq!(bundle.meta().version, "2.1.0");
        assert!(bundle.get("vendor/acorn.mjs").is_some());
        assert!(bundle.get("vendor/domino.mjs").is_some());
        assert!(bundle.get("vendor/turndown.mjs").is_some());
        assert!(bundle.get("vendor/turndown-plugin-gfm.mjs").is_some());
        assert!(bundle.get("vendor/Readability.js").is_some());
        assert!(bundle.get("vendor/Readability-readerable.js").is_some());
        assert!(bundle.get("sdk/registry-api.js").is_some());
        assert!(bundle.get("clis/douyin/detail.LICENSE").is_some());

        let cli_js_count = bundle.cli_js_paths().count();
        assert_eq!(cli_js_count, 1347);

        let manifest_bytes = bundle
            .get("cli-manifest.json")
            .expect("cli-manifest.json must be embedded");
        let entries = parse_manifest(manifest_bytes).expect("parse cli-manifest.json");
        assert_eq!(entries.len(), 1232);

        let sites: HashSet<&str> = entries.iter().map(|e| e.site.as_str()).collect();
        assert_eq!(sites.len(), 172);
    }
}
