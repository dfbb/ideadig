use crate::error::ConnectorError;
use std::fs;
use std::path::{Path, PathBuf};

pub const WEIBO_FORMAT_JS: &str = include_str!("../adapters/weibo/format.js");
pub const WEIBO_FAVORITES_JS: &str = include_str!("../adapters/weibo/favorites.js");
pub const WEIBO_LIKES_JS: &str = include_str!("../adapters/weibo/likes.js");
pub const WEIBO_POST_JS: &str = include_str!("../adapters/weibo/post.js");
pub const WEIBO_SEARCH_JS: &str = include_str!("../adapters/weibo/search.js");
pub const REDDIT_SAVED_JS: &str = include_str!("../adapters/reddit/saved.js");
pub const ZHIHU_RICH_HTML_JS: &str = include_str!("../adapters/zhihu/rich-html.js");
pub const ZHIHU_COLLECTIONS_JS: &str = include_str!("../adapters/zhihu/collections.js");
pub const ZHIHU_COLLECTION_JS: &str = include_str!("../adapters/zhihu/collection.js");
pub const ZHIHU_ANSWER_DETAIL_JS: &str = include_str!("../adapters/zhihu/answer-detail.js");
pub const ZHIHU_QUESTION_JS: &str = include_str!("../adapters/zhihu/question.js");
pub const ZHIHU_SEARCH_JS: &str = include_str!("../adapters/zhihu/search.js");
pub const TWITTER_RICH_TWEET_JS: &str = include_str!("../adapters/twitter/rich-tweet.js");
pub const TWITTER_ARTICLE_JS: &str = include_str!("../adapters/twitter/article.js");
pub const TWITTER_BOOKMARKS_JS: &str = include_str!("../adapters/twitter/bookmarks.js");
pub const TWITTER_LIKES_JS: &str = include_str!("../adapters/twitter/likes.js");
pub const TWITTER_SEARCH_JS: &str = include_str!("../adapters/twitter/search.js");
pub const TWITTER_THREAD_JS: &str = include_str!("../adapters/twitter/thread.js");

const TIER1_ADAPTERS: &[(&str, &str)] = &[
    ("weibo/format.js", WEIBO_FORMAT_JS),
    ("weibo/favorites.js", WEIBO_FAVORITES_JS),
    ("weibo/likes.js", WEIBO_LIKES_JS),
    ("weibo/post.js", WEIBO_POST_JS),
    ("weibo/search.js", WEIBO_SEARCH_JS),
    ("reddit/saved.js", REDDIT_SAVED_JS),
    ("zhihu/rich-html.js", ZHIHU_RICH_HTML_JS),
    ("zhihu/collections.js", ZHIHU_COLLECTIONS_JS),
    ("zhihu/collection.js", ZHIHU_COLLECTION_JS),
    ("zhihu/answer-detail.js", ZHIHU_ANSWER_DETAIL_JS),
    ("zhihu/question.js", ZHIHU_QUESTION_JS),
    ("zhihu/search.js", ZHIHU_SEARCH_JS),
    ("twitter/rich-tweet.js", TWITTER_RICH_TWEET_JS),
    ("twitter/article.js", TWITTER_ARTICLE_JS),
    ("twitter/bookmarks.js", TWITTER_BOOKMARKS_JS),
    ("twitter/likes.js", TWITTER_LIKES_JS),
    ("twitter/search.js", TWITTER_SEARCH_JS),
    ("twitter/thread.js", TWITTER_THREAD_JS),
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
