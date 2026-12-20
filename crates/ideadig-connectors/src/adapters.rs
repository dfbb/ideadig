use crate::error::ConnectorError;
use std::fs;
use std::path::{Path, PathBuf};

pub const WEIBO_FAVORITES_JS: &str = include_str!("../adapters/weibo/favorites.js");
pub const WEIBO_LIKES_JS: &str = include_str!("../adapters/weibo/likes.js");
pub const REDDIT_SAVED_JS: &str = include_str!("../adapters/reddit/saved.js");
pub const ZHIHU_COLLECTION_JS: &str = include_str!("../adapters/zhihu/collection.js");

const TIER1_ADAPTERS: &[(&str, &str)] = &[
    ("weibo/favorites.js", WEIBO_FAVORITES_JS),
    ("weibo/likes.js", WEIBO_LIKES_JS),
    ("reddit/saved.js", REDDIT_SAVED_JS),
    ("zhihu/collection.js", ZHIHU_COLLECTION_JS),
];

/// Materializes the IdeaDig Tier-1 override adapters into `<adapters_dir>`.
pub fn materialize_tier1_adapters(adapters_dir: &Path) -> Result<Vec<PathBuf>, ConnectorError> {
    let mut written = Vec::with_capacity(TIER1_ADAPTERS.len());
    for (rel_path, source) in TIER1_ADAPTERS {
        let dest = adapters_dir.join(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, source)?;
        written.push(dest);
    }
    Ok(written)
}
