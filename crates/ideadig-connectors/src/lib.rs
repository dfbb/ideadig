//! RSS/OPML, social media (webcli), and video connector interfaces for IdeaDig.

pub mod adapters;
pub mod arxiv;
pub mod error;
pub mod media;
pub mod opml;
pub mod rss;
pub mod social;
pub mod video;

pub use adapters::{
    REDDIT_SAVED_JS, TWITTER_ARTICLE_JS, TWITTER_BOOKMARKS_JS, TWITTER_LIKES_JS,
    TWITTER_RICH_TWEET_JS, TWITTER_SEARCH_JS, TWITTER_THREAD_JS, WEIBO_FAVORITES_JS,
    WEIBO_FORMAT_JS, WEIBO_LIKES_JS, WEIBO_POST_JS, WEIBO_SEARCH_JS, ZHIHU_ANSWER_DETAIL_JS,
    ZHIHU_COLLECTION_JS, ZHIHU_QUESTION_JS, ZHIHU_RICH_HTML_JS, ZHIHU_SEARCH_JS,
    materialize_tier1_adapters,
};
pub use arxiv::{
    ARXIV_HTML_CONCURRENCY, ARXIV_HTML_TIMEOUT_SECS, MAX_INLINE_RSS_ARXIV_HTML_ITEMS,
    arxiv_html_to_markdown, arxiv_html_url, enrich_arxiv_items_with_html,
    fetch_arxiv_html_markdown, is_arxiv_url,
};
pub use error::ConnectorError;
pub use media::{
    MAX_IMAGE_BYTES, MAX_IMAGE_CONCURRENCY, MEDIA_DOWNLOAD_TIMEOUT_SECS, MediaLocalizer,
    apply_twitter_richtext_tags, decode_html_entities, detect_image_extension,
    format_paragraphs_with_hard_breaks, format_twitter_tweet_markdown, infer_platform_from_url,
    md5_hex, referer_for_image, rss_html_to_markdown, should_skip_image_url,
    unwrap_zhihu_redirect, zhihu_html_to_markdown,
};
pub use opml::{OpmlFeed, parse_opml};
pub use rss::{
    DEFAULT_RSS_TIMEOUT_SECS, FULL_TEXT_MIN_CHARS, MAX_INLINE_RSS_YOUTUBE_SUBTITLE_ITEMS,
    MAX_RSS_ENTRY_AGE_DAYS, RssConnector, RssFetchResult, filter_recent_rss_items,
};
pub use social::{
    ACTIVE_SEARCH_MAX_AGE_DAYS, ACTIVE_SEARCH_SUBSEQUENT_MAX_AGE_DAYS, ActiveSearchFilter,
    BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN, BookmarkSyncReport, MAX_BOOKMARKS_PER_PLATFORM,
    SocialConnector, active_search_item_keys, apply_bookmark_early_stop,
    apply_twitter_since_operator, clamp_bookmark_limit, derive_non_url_title_from_markdown,
    is_bare_url_title, is_published_within_days, is_url_titled_twitter_item, is_youtube_url,
    merge_bookmark_streams, parse_published_timestamp,
};
pub use video::{
    AudioTranscriber, DEFAULT_OPENROUTER_ASR_MODEL, LocalAsrFallbackConfig, MAX_ASR_CHUNK_BYTES,
    MAX_ASR_CHUNKS, NoopVideoConnector, OpenRouterAsrConfig, OpenRouterTranscriber, VideoConnector,
    VideoMetadata, format_asr_transcript_markdown, format_subtitle_cues_markdown, is_loopback_url,
    split_mp3_on_frame_boundaries,
};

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
