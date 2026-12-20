//! RSS/OPML, social media (webcli), and video connector interfaces for IdeaDig.

pub mod adapters;
pub mod error;
pub mod media;
pub mod opml;
pub mod rss;
pub mod social;
pub mod video;

pub use adapters::{
    REDDIT_SAVED_JS, TWITTER_BOOKMARKS_JS, TWITTER_LIKES_JS, WEIBO_FAVORITES_JS, WEIBO_FORMAT_JS,
    WEIBO_LIKES_JS, WEIBO_POST_JS, WEIBO_SEARCH_JS, ZHIHU_ANSWER_DETAIL_JS, ZHIHU_COLLECTION_JS,
    ZHIHU_QUESTION_JS, ZHIHU_RICH_HTML_JS, ZHIHU_SEARCH_JS, materialize_tier1_adapters,
};
pub use error::ConnectorError;
pub use media::{
    MAX_IMAGE_BYTES, MAX_IMAGE_CONCURRENCY, MEDIA_DOWNLOAD_TIMEOUT_SECS, MediaLocalizer,
    apply_twitter_richtext_tags, decode_html_entities, detect_image_extension,
    format_paragraphs_with_hard_breaks, format_twitter_tweet_markdown, infer_platform_from_url,
    md5_hex, referer_for_image, should_skip_image_url, unwrap_zhihu_redirect,
    zhihu_html_to_markdown,
};
pub use opml::{OpmlFeed, parse_opml};
pub use rss::{DEFAULT_RSS_TIMEOUT_SECS, FULL_TEXT_MIN_CHARS, RssConnector, RssFetchResult};
pub use social::{
    BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN, BookmarkSyncReport, MAX_BOOKMARKS_PER_PLATFORM,
    SocialConnector, apply_bookmark_early_stop, clamp_bookmark_limit, merge_bookmark_streams,
};
pub use video::{AudioTranscriber, NoopVideoConnector, VideoConnector, VideoMetadata};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RawFeedItem {
    pub external_id: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub content: String,
    pub is_bookmark: bool,
    pub needs_full_text: bool,
}
