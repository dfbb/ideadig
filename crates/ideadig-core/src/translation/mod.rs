//! Fidelity-preserving multi-language Markdown content translation engine backed by
//! `free-translate` (`FreeTranslator`) with one-way, per-slot/per-chunk fallback to a
//! primary-only `LlmClient` (`.without_free_fallback()`).

mod markdown_chunker;
mod script_detect;
mod template_mask;
mod title_batch;
mod translator;
#[cfg(test)]
mod tests;

pub use markdown_chunker::{chunk_markdown_for_translation, split_arxiv_references_tail};
pub use script_detect::{needs_title_zh_translation, needs_zh_translation};
pub use translator::{ContentTranslator, TranslatedContent, probe_free_translator};

use std::time::Duration;

use ideadig_connectors::{is_arxiv_url, is_youtube_url};
use url::Url;

use crate::db::FeedItemRow;

pub const TARGET_TRANSLATE_CHUNK_CHARS: usize = 5_000;
pub const MAX_TRANSLATE_CHUNK_CHARS: usize = 6_800;
pub const MAX_AUTO_TRANSLATE_CHARS: usize = 120_000;
pub const TITLE_TRANSLATE_BATCH_SIZE: usize = 25;
pub const QUEUE_CONSECUTIVE_FAILURE_LIMIT: usize = 3;
const FREE_BATCH_MAX_SLOTS: usize = 24;
const MAX_CHUNK_RETRIES: usize = 2;
const FREE_TRANSLATE_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

const LONG_DOC_TRUNCATION_NOTICE: &str = "> *注：原文篇幅超长，以上为核心正文译文；其余部分可切换顶栏「英文原文」或点击「阅读原文」查看。*";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslatableKind {
    Twitter,
    Youtube,
    Arxiv,
    General,
}

impl TranslatableKind {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Twitter => "twitter",
            Self::Youtube => "youtube",
            Self::Arxiv => "arxiv",
            Self::General => "general",
        }
    }
}

/// Identifies whether an item belongs to one of the three supported EN->ZH translation sources:
/// Twitter/X, YouTube, or arXiv (including `rss.arxiv.org` items whose `platform == "rss"`).
pub fn is_translatable_source(platform: &str, canonical_url: &str) -> Option<TranslatableKind> {
    match platform.trim().to_ascii_lowercase().as_str() {
        "twitter" | "x" => return Some(TranslatableKind::Twitter),
        "youtube" => return Some(TranslatableKind::Youtube),
        "arxiv" => return Some(TranslatableKind::Arxiv),
        _ => {}
    }

    if is_youtube_url(canonical_url) {
        return Some(TranslatableKind::Youtube);
    }
    if is_arxiv_url(canonical_url) {
        return Some(TranslatableKind::Arxiv);
    }
    if let Ok(parsed) = Url::parse(canonical_url)
        && let Some(host) = parsed.host_str()
    {
        let h = host.to_ascii_lowercase();
        if h == "twitter.com"
            || h.ends_with(".twitter.com")
            || h == "x.com"
            || h.ends_with(".x.com")
        {
            return Some(TranslatableKind::Twitter);
        }
    }

    None
}

/// Returns `true` when the prose (after stripping fenced/inline code, LaTeX, link targets, and URLs)
/// requires Chinese translation: Japanese/Korean (`kana_hangul >= 8`) or predominantly other foreign

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemTranslationNeed {
    pub needs_body: bool,
    pub needs_title: bool,
}

impl ItemTranslationNeed {
    pub fn any(self) -> bool {
        self.needs_body || self.needs_title
    }
}

/// Determines whether a `feed_items` row needs background Chinese translation for its body,
/// title, or both across all sources (active search, RSS, bookmarks). Already-Chinese rows,
/// already-translated rows, and untranscribed YouTube bodies are skipped.
pub fn item_translation_need(row: &FeedItemRow) -> ItemTranslationNeed {
    let has_translated_text = row
        .translated_text
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_translated_title = row
        .translated_title
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let kind = is_translatable_source(&row.platform, &row.canonical_url)
        .unwrap_or(TranslatableKind::General);

    let needs_body = !has_translated_text
        && !row.raw_text.trim().is_empty()
        && !(kind == TranslatableKind::Youtube && !row.full_text_fetched)
        && needs_zh_translation(&row.title, &row.raw_text);
    let needs_title = !has_translated_title && needs_title_zh_translation(&row.title);

    ItemTranslationNeed {
        needs_body,
        needs_title,
    }
}

/// Outcome of translating and persisting a single item via the background translation queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueItemOutcome {
    Translated,
    Failed(String),
    Skipped,
    Cancelled,
}


/// Determines whether the reader UI should offer on-demand translation (transcribe + translate
/// for unhydrated YouTube videos, or manual translation for any source needing Chinese text).
pub fn can_offer_item_translation(
    platform: &str,
    canonical_url: &str,
    title: &str,
    raw_text: &str,
    full_text_fetched: bool,
) -> bool {
    if matches!(
        is_translatable_source(platform, canonical_url),
        Some(TranslatableKind::Youtube)
    ) && !full_text_fetched
    {
        return true;
    }
    needs_zh_translation(title, raw_text)
}
