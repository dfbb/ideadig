use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
        Err(_) => return,
    };
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let rel = path
                .strip_prefix(root)
                .expect("strip assets prefix")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let assets_dir = manifest_dir.join("assets");
    let manifest_json = assets_dir.join("cli-manifest.json");
    let archive_path = out_dir.join("webcli_assets.bin");

    println!("cargo:rerun-if-changed=assets");

    let mut raw = Vec::new();
    if !manifest_json.exists() {
        // Bootstrap empty archive: entry_count = 0
        raw.extend_from_slice(&0u32.to_le_bytes());
    } else {
        let mut files = Vec::new();
        collect_files(&assets_dir, &assets_dir, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let count = u32::try_from(files.len()).expect("too many asset files");
        raw.extend_from_slice(&count.to_le_bytes());

        for (rel, path) in files {
            let data = fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            let path_bytes = rel.as_bytes();
            let path_len = u32::try_from(path_bytes.len()).expect("path too long");
            let data_len = u32::try_from(data.len()).expect("asset file too large");
            let hash = Sha256::digest(&data);

            raw.extend_from_slice(&path_len.to_le_bytes());
            raw.extend_from_slice(path_bytes);
            raw.extend_from_slice(&data_len.to_le_bytes());
            raw.extend_from_slice(&hash);
            raw.extend_from_slice(&data);
        }
    }

    let compressed = zstd::encode_all(raw.as_slice(), 9).expect("zstd compress assets");
    fs::write(&archive_path, compressed).expect("write webcli_assets.bin");
}
