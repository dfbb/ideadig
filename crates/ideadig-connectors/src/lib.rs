//! RSS/OPML, social media (webcli), and video connector interfaces for IdeaDig.

pub mod adapters;
pub mod error;
pub mod opml;
pub mod rss;
pub mod social;
pub mod video;

pub use adapters::{
    REDDIT_SAVED_JS, WEIBO_FAVORITES_JS, WEIBO_LIKES_JS, ZHIHU_COLLECTION_JS,
    materialize_tier1_adapters,
};
pub use error::ConnectorError;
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
