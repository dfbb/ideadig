//! Fidelity-preserving multi-language Markdown content translation engine backed by
//! `free-translate` (`FreeTranslator`) with one-way, per-slot/per-chunk fallback to a
//! primary-only `LlmClient` (`.without_free_fallback()`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};

use std::time::Duration;

use free_translate::{
    BatchMode, CancellationToken, FreeTranslator, LangCode, PlaceholderCodec, Priority,
    TranslateBatchRequest, TranslateError, TranslateRequest,
};
use ideadig_connectors::{is_arxiv_url, is_youtube_url};
use regex::Regex;
use tokio::task::JoinSet;
use tracing::warn;
use url::Url;

use crate::db::{ActiveSearchTitleCandidate, Database, FeedItemRow};
use crate::dedupe::canonicalize_url;
use crate::error::{CoreError, Result};
use crate::llm::{ChatMessage, ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::prompts::{p19_translate_en_zh_system, p19_translate_en_zh_user};

pub const TARGET_TRANSLATE_CHUNK_CHARS: usize = 5_000;
pub const MAX_TRANSLATE_CHUNK_CHARS: usize = 6_800;
pub const MAX_AUTO_TRANSLATE_CHARS: usize = 120_000;
pub const TITLE_TRANSLATE_BATCH_SIZE: usize = 25;
const FREE_BATCH_MAX_SLOTS: usize = 24;
const MAX_CHUNK_RETRIES: usize = 2;
const MAX_CONCURRENT_BATCH_ITEMS: usize = 4;
const MAX_CONCURRENT_RSS_BACKFILL_ITEMS: usize = 2;
const RSS_BACKFILL_CONSECUTIVE_FAILURE_LIMIT: usize = 3;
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
/// scripts (`foreign_alpha >= 20 && cjk * 4 < foreign_alpha`).
pub fn needs_zh_translation(title: &str, text: &str) -> bool {
    let mut combined = String::with_capacity(title.len() + text.len() + 1);
    combined.push_str(title);
    combined.push('\n');
    combined.push_str(text);

    let without_fences = strip_fenced_code_blocks(&combined);
    let without_display_math = strip_display_math_blocks(&without_fences);
    let cleaned = strip_inline_non_prose(&without_display_math);
    let (cjk, kana_hangul, foreign_alpha) = classify_script_counts(&cleaned);

    kana_hangul >= 8 || (foreign_alpha >= 20 && cjk * 4 < foreign_alpha)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RssTranslationNeed {
    pub needs_body: bool,
    pub needs_title: bool,
}

impl RssTranslationNeed {
    pub fn any(self) -> bool {
        self.needs_body || self.needs_title
    }
}

/// Determines whether an RSS `feed_items` row needs automatic Chinese translation for its body,
/// title, or both. Already-Chinese rows and already-translated rows return `(false, false)`.
pub fn rss_row_translation_need(row: &FeedItemRow) -> RssTranslationNeed {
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

    RssTranslationNeed {
        needs_body,
        needs_title,
    }
}

/// Result summary for a single RSS background backfill batch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RssBackfillResult {
    pub translated: usize,
    pub failed: usize,
    pub failed_ids: Vec<String>,
    pub cancelled: bool,
    pub stopped_on_unavailable: bool,
}

/// Sends a minimal synthetic probe to verify that `FreeTranslator` is reachable and returning
/// valid Chinese output before starting a background RSS backfill pass.
pub async fn probe_free_translator(
    free_translator: &FreeTranslator,
    cancel: Option<CancellationToken>,
) -> std::result::Result<(), TranslateError> {
    free_translator
        .translate(TranslateRequest {
            text: "Hello".to_owned(),
            source_lang: LangCode::En,
            target_lang: LangCode::ZhHans,
            priority: Priority::Batch,
            timeout: Some(FREE_TRANSLATE_PROBE_TIMEOUT),
            accept_unchanged: false,
            protected_tokens: Vec::new(),
            cancel,
        })
        .await
        .map(|_| ())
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

/// Splits an arXiv paper's trailing `References` / `Bibliography` section (outside fenced code
/// blocks) so it is preserved verbatim without burning translation tokens.
pub fn split_arxiv_references_tail(markdown: &str) -> (&str, Option<&str>) {
    static RE_REFS: OnceLock<Regex> = OnceLock::new();
    let re_refs = RE_REFS.get_or_init(|| {
        Regex::new(r"(?i)^#{1,2}\s+(?:\d+\.?\s+)?(?:References|Bibliography)\s*$")
            .expect("references regex")
    });

    let mut fence: Option<(char, usize)> = None;
    let mut last_match_offset: Option<usize> = None;
    let mut offset = 0usize;

    for raw_line in markdown.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();
        if let Some((fc, flen)) = fence {
            if is_closing_fence(trimmed, fc, flen) {
                fence = None;
            }
        } else if let Some(opened) = parse_opening_fence(trimmed) {
            fence = Some(opened);
        } else if re_refs.is_match(trimmed) {
            last_match_offset = Some(offset);
        }
        offset += raw_line.len();
    }

    match last_match_offset {
        Some(pos) => {
            let body = markdown[..pos].trim_end();
            let tail = markdown[pos..].trim_start_matches(['\r', '\n']);
            (body, Some(tail))
        }
        None => (markdown, None),
    }
}

/// Splits Markdown into translation-safe chunks (`target_chars` soft target, `max_chars` ceiling)
/// without ever cutting inside fenced code blocks, `$$...$$` math blocks, or Markdown tables.
pub fn chunk_markdown_for_translation(
    markdown: &str,
    target_chars: usize,
    max_chars: usize,
) -> Vec<String> {
    if markdown.trim().is_empty() {
        return Vec::new();
    }
    let target = target_chars.max(1);
    let max_c = max_chars.max(target);

    let blocks = parse_markdown_blocks(markdown);
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_chars = 0usize;

    let flush = |chunks: &mut Vec<String>, current: &mut String, current_chars: &mut usize| {
        if !current.trim().is_empty() {
            chunks.push(std::mem::take(current));
        } else {
            current.clear();
        }
        *current_chars = 0;
    };

    for block in blocks {
        let b_chars = block.text.chars().count();

        // Only plain prose paragraphs exceeding `max_c` are sentence-split.
        if matches!(block.kind, BlockKind::Paragraph) && b_chars > max_c {
            flush(&mut chunks, &mut current, &mut current_chars);
            let pieces = split_long_paragraph(&block.text, target, max_c);
            for piece in pieces {
                let p_chars = piece.chars().count();
                if !current.is_empty() && current_chars + 2 + p_chars > max_c {
                    flush(&mut chunks, &mut current, &mut current_chars);
                }
                append_block(&mut current, &mut current_chars, &piece, p_chars);
                if current_chars >= target {
                    flush(&mut chunks, &mut current, &mut current_chars);
                }
            }
            continue;
        }

        // Prefer starting a new chunk at Markdown headings when current chunk is substantial.
        let heading_break = matches!(block.kind, BlockKind::Heading)
            && (current_chars >= target / 2 || current_chars + 2 + b_chars > target);
        let size_break = current_chars + 2 + b_chars > max_c || current_chars >= target;
        if !current.is_empty() && (heading_break || size_break) {
            flush(&mut chunks, &mut current, &mut current_chars);
        }

        append_block(&mut current, &mut current_chars, &block.text, b_chars);
    }

    flush(&mut chunks, &mut current, &mut current_chars);
    chunks
}

#[derive(Debug, Clone)]
pub struct TranslatedContent {
    pub translated_title: Option<String>,
    pub translated_text: String,
}

#[derive(Clone)]
pub struct ContentTranslator {
    free_translator: Arc<FreeTranslator>,
    primary_only_llm: LlmClient,
}

impl ContentTranslator {
    /// Primary constructor using a shared [`FreeTranslator`] and a primary-only fallback
    /// [`LlmClient`] (`.without_free_fallback()` is enforced internally to prevent cycles).
    pub fn with_free_translator(
        free_translator: Arc<FreeTranslator>,
        primary_llm: LlmClient,
    ) -> Self {
        Self {
            free_translator,
            primary_only_llm: primary_llm.without_free_fallback(),
        }
    }

    /// Free-translation-only constructor (never falls back to the user's primary LLM).
    /// Used by background RSS library backfill so bulk auto-translation never spends paid tokens.
    pub fn free_only(free_translator: Arc<FreeTranslator>) -> Self {
        let disabled_llm = LlmClient::new("", "", "")
            .expect("empty disabled LlmClient must always construct");
        Self {
            free_translator,
            primary_only_llm: disabled_llm,
        }
    }

    pub async fn translate_item(
        &self,
        kind: TranslatableKind,
        title: &str,
        markdown: &str,
    ) -> Result<TranslatedContent> {
        self.translate_item_with_cap(kind, title, markdown, None)
            .await
    }

    pub async fn translate_item_with_cap(
        &self,
        kind: TranslatableKind,
        title: &str,
        markdown: &str,
        max_chars: Option<usize>,
    ) -> Result<TranslatedContent> {
        self.translate_item_internal(
            kind,
            title,
            markdown,
            max_chars,
            false,
            Priority::Interactive,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn translate_item_internal(
        &self,
        kind: TranslatableKind,
        title: &str,
        markdown: &str,
        max_chars: Option<usize>,
        has_existing_translated_title: bool,
        priority: Priority,
        cancel: Option<CancellationToken>,
    ) -> Result<TranslatedContent> {
        if title.trim().is_empty() && markdown.trim().is_empty() {
            return Ok(TranslatedContent {
                translated_title: None,
                translated_text: String::new(),
            });
        }

        let (body, refs_tail) = if kind == TranslatableKind::Arxiv {
            split_arxiv_references_tail(markdown)
        } else {
            (markdown, None)
        };

        let mut chunks = chunk_markdown_for_translation(
            body,
            TARGET_TRANSLATE_CHUNK_CHARS,
            MAX_TRANSLATE_CHUNK_CHARS,
        );
        if chunks.is_empty() {
            chunks.push(String::new());
        }

        let mut was_truncated = false;
        if let Some(cap) = max_chars {
            let total_chars: usize = chunks.iter().map(|c| c.chars().count()).sum();
            if total_chars > cap {
                was_truncated = true;
                let mut kept = Vec::new();
                let mut acc = 0usize;
                for chunk in chunks {
                    let c_len = chunk.chars().count();
                    if !kept.is_empty() && acc + c_len > cap {
                        break;
                    }
                    if kept.is_empty() && c_len > cap {
                        kept.push(chunk.chars().take(cap).collect());
                        break;
                    }
                    acc += c_len;
                    kept.push(chunk);
                }
                chunks = kept;
            }
        }

        let total_chunks = chunks.len();
        let seed_base = format!("{}:{}", kind.as_label(), title);

        let mut slots: Vec<TranslationSlot> = Vec::new();
        let mut templates: Vec<Vec<TemplateSegment>> = Vec::with_capacity(total_chunks);
        let mut chunk_sendable_counts: Vec<usize> = vec![0; total_chunks];
        let mut send_indices: Vec<usize> = Vec::new();

        // Optional title slot (sent alongside body slots in the same free-translate batch).
        let title_slot_idx = if !has_existing_translated_title && needs_title_zh_translation(title) {
            let clean_title = normalize_single_line_title(title);
            let idx = slots.len();
            let slot = TranslationSlot::new(0, clean_title, true, &seed_base, idx);
            if slot.resolved_text.is_none() {
                send_indices.push(idx);
            }
            slots.push(slot);
            Some(idx)
        } else {
            None
        };

        // Decompose each safe Markdown chunk into verbatim segments + masked translatable slots.
        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            let segs = decompose_chunk_template(chunk, chunk_idx, &seed_base, &mut slots, &mut send_indices);
            chunk_sendable_counts[chunk_idx] = slots
                .iter()
                .filter(|s| !s.is_title && s.chunk_idx == chunk_idx && s.resolved_text.is_none())
                .count();
            templates.push(segs);
        }

        // Translate sendable slots via FreeTranslator (never holds primary LLM permits).
        let mut failed_slot_indices: Vec<usize> = Vec::new();
        let mut first_free_error: Option<String> = None;
        for batch in send_indices.chunks(FREE_BATCH_MAX_SLOTS) {
            if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(CoreError::Llm("translation cancelled".to_owned()));
            }
            let texts: Vec<String> = batch.iter().map(|&i| slots[i].masked_text.clone()).collect();
            let req = TranslateBatchRequest {
                texts,
                source_lang: LangCode::Auto,
                target_lang: LangCode::ZhHans,
                priority,
                batch_mode: BatchMode::Standard,
                timeout: None,
                accept_unchanged: false,
                cancel: cancel.clone(),
            };
            match self.free_translator.translate_batch_slots(req).await {
                Ok(outcome) => {
                    for (&slot_idx, slot_res) in batch.iter().zip(outcome.slots) {
                        match slot_res {
                            Ok(raw) => match slots[slot_idx].restore(&raw) {
                                Ok(restored) if !restored.trim().is_empty() => {
                                    slots[slot_idx].resolved_text = Some(restored);
                                }
                                _ => {
                                    if first_free_error.is_none() {
                                        first_free_error =
                                            Some("placeholder restore failed".to_owned());
                                    }
                                    failed_slot_indices.push(slot_idx);
                                }
                            },
                            Err(err) => {
                                if first_free_error.is_none() {
                                    first_free_error = Some(err.to_string());
                                }
                                failed_slot_indices.push(slot_idx);
                            }
                        }
                    }
                }
                Err(err) => {
                    if first_free_error.is_none() {
                        first_free_error = Some(err.to_string());
                    }
                    failed_slot_indices.extend_from_slice(batch);
                }
            }
        }

        let mut chunk_overrides: HashMap<usize, String> = HashMap::new();
        let mut title_override: Option<String> = None;

        if !failed_slot_indices.is_empty() {
            if !self.primary_only_llm.is_usable() {
                return Err(CoreError::Llm(
                    first_free_error
                        .unwrap_or_else(|| "free translation failed and no primary LLM configured".to_owned()),
                ));
            }

            let mut failed_body_by_chunk: HashMap<usize, Vec<usize>> = HashMap::new();
            let mut title_failed = false;
            for &idx in &failed_slot_indices {
                if slots[idx].is_title {
                    title_failed = true;
                } else {
                    failed_body_by_chunk
                        .entry(slots[idx].chunk_idx)
                        .or_default()
                        .push(idx);
                }
            }

            // Determine which chunks failed completely (chunk-level primary fallback) vs partially
            // (per-slot primary fallback preserving all succeeded free translations).
            let mut full_failed_chunks: Vec<usize> = Vec::new();
            let mut partial_failed_slots: Vec<usize> = Vec::new();
            for (&chunk_idx, failed_ids) in &failed_body_by_chunk {
                if chunk_sendable_counts[chunk_idx] > 0
                    && failed_ids.len() == chunk_sendable_counts[chunk_idx]
                {
                    full_failed_chunks.push(chunk_idx);
                } else {
                    partial_failed_slots.extend_from_slice(failed_ids);
                }
            }
            full_failed_chunks.sort_unstable();
            partial_failed_slots.sort_unstable();

            if !full_failed_chunks.is_empty() {
                let chunk_outputs = self
                    .fallback_chunks_via_primary(kind, title, &chunks, &full_failed_chunks)
                    .await?;
                for (chunk_idx, raw_output) in chunk_outputs {
                    if chunk_idx == 0 {
                        let (t_zh, body_zh) = parse_first_chunk_output(&raw_output);
                        if title_override.is_none() && t_zh.is_some() {
                            title_override = t_zh;
                        }
                        chunk_overrides.insert(0, body_zh);
                    } else {
                        chunk_overrides.insert(chunk_idx, strip_optional_body_tags(raw_output.trim()));
                    }
                }
            }

            for slot_idx in partial_failed_slots {
                let repaired = self
                    .fallback_slot_via_primary(
                        kind,
                        title,
                        chunks.len(),
                        &slots[slot_idx],
                    )
                    .await?;
                slots[slot_idx].resolved_text = Some(repaired);
            }

            let title_already_resolved = title_override.is_some()
                || title_slot_idx.is_some_and(|i| slots[i].resolved_text.is_some());
            if title_failed
                && !title_already_resolved
                && !has_existing_translated_title
                && needs_title_zh_translation(title)
            {
                title_override = self.translate_single_title(title).await;
            }
        }

        let translated_title = title_override.or_else(|| {
            title_slot_idx.and_then(|i| slots[i].resolved_text.clone())
        });

        let mut translated_parts: Vec<String> = Vec::with_capacity(total_chunks);
        for (chunk_idx, segs) in templates.into_iter().enumerate() {
            let chunk_text = if let Some(overridden) = chunk_overrides.remove(&chunk_idx) {
                overridden
            } else {
                assemble_chunk_template(segs, &slots)
            };
            if !chunk_text.trim().is_empty() {
                translated_parts.push(chunk_text);
            }
        }

        let mut translated_text = translated_parts.join("\n\n");
        if kind == TranslatableKind::Twitter && !translated_text.is_empty() {
            translated_text =
                ideadig_connectors::format_paragraphs_with_hard_breaks(&translated_text);
        }
        if was_truncated {
            if !translated_text.is_empty() {
                translated_text.push_str("\n\n");
            }
            translated_text.push_str(LONG_DOC_TRUNCATION_NOTICE);
        }
        if let Some(tail) = refs_tail.filter(|t| !t.trim().is_empty()) {
            if !translated_text.is_empty() {
                translated_text.push_str("\n\n");
            }
            translated_text.push_str(tail);
        }

        Ok(TranslatedContent {
            translated_title,
            translated_text,
        })
    }

    async fn fallback_chunks_via_primary(
        &self,
        kind: TranslatableKind,
        title: &str,
        chunks: &[String],
        chunk_indices: &[usize],
    ) -> Result<Vec<(usize, String)>> {
        let total_chunks = chunks.len();
        let kind_label = kind.as_label();
        let system_prompt = p19_translate_en_zh_system();
        let mut pending: VecDeque<(usize, usize)> =
            chunk_indices.iter().map(|&idx| (idx, 0usize)).collect();
        let mut results: HashMap<usize, String> = HashMap::with_capacity(chunk_indices.len());

        let mut set: JoinSet<(usize, usize, LlmConcurrencyPermit, Result<String>)> = JoinSet::new();
        while !pending.is_empty() || !set.is_empty() {
            tokio::select! {
                biased;

                Some(joined) = set.join_next(), if !set.is_empty() => {
                    let Ok((idx, retries, permit, res)) = joined else {
                        return Err(CoreError::Llm("translation task panicked".to_owned()));
                    };
                    match res {
                        Ok(output) => {
                            drop(permit);
                            results.insert(idx, output);
                        }
                        Err(err) => {
                            let retryable = matches!(err, CoreError::Http(_) | CoreError::Llm(_));
                            let backoff = self.primary_only_llm.backoff_concurrency_from(permit.acquired_limit());
                            drop(permit);
                            if retryable && retries < MAX_CHUNK_RETRIES {
                                match backoff {
                                    ConcurrencyBackoff::SteppedDown { prev, next } => {
                                        warn!(
                                            chunk = idx + 1,
                                            total_chunks,
                                            prev_concurrency = prev,
                                            next_concurrency = next,
                                            error = %err,
                                            "primary fallback chunk failed; stepping down concurrency and retrying"
                                        );
                                    }
                                    ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                        warn!(
                                            chunk = idx + 1,
                                            total_chunks,
                                            observed_concurrency = prev,
                                            current_concurrency = current,
                                            error = %err,
                                            "primary fallback chunk failed after step-down; retrying"
                                        );
                                    }
                                    ConcurrencyBackoff::AtMinimum => {
                                        warn!(
                                            chunk = idx + 1,
                                            total_chunks,
                                            retry = retries + 1,
                                            error = %err,
                                            "primary fallback chunk failed at min concurrency; retrying"
                                        );
                                    }
                                }
                                pending.push_front((idx, retries + 1));
                            } else {
                                set.abort_all();
                                return Err(err);
                            }
                        }
                    }
                }

                permit = self.primary_only_llm.acquire_concurrency_permit(), if !pending.is_empty() => {
                    let Some((idx, retries)) = pending.pop_front() else {
                        drop(permit);
                        continue;
                    };
                    let llm = self.primary_only_llm.clone();
                    let title_owned = title.to_owned();
                    let chunk_text = chunks[idx].clone();
                    let prio = crate::llm::current_llm_priority();
                    set.spawn(crate::llm::with_llm_priority(prio, async move {
                        let (permit, res) = LlmClient::run_with_permit(
                            permit,
                            llm.chat_messages_for_model(|_| {
                                vec![
                                    ChatMessage::system(system_prompt),
                                    ChatMessage::user(p19_translate_en_zh_user(
                                        kind_label,
                                        idx,
                                        total_chunks,
                                        &title_owned,
                                        &chunk_text,
                                    )),
                                ]
                            }),
                        )
                        .await;
                        (idx, retries, permit, res)
                    }));
                }
            }
        }

        let ordered: Vec<(usize, String)> = chunk_indices
            .iter()
            .filter_map(|&idx| results.remove(&idx).map(|out| (idx, out)))
            .collect();
        Ok(ordered)
    }

    async fn fallback_slot_via_primary(
        &self,
        kind: TranslatableKind,
        title: &str,
        total_chunks: usize,
        slot: &TranslationSlot,
    ) -> Result<String> {
        let kind_label = kind.as_label();
        let system_prompt = p19_translate_en_zh_system();
        let slot_text = slot.original_inner.clone();
        let chunk_idx = slot.chunk_idx.max(1);
        let title_owned = title.to_owned();
        let permit = self.primary_only_llm.acquire_concurrency_permit().await;
        let (_permit, res) = LlmClient::run_with_permit(
            permit,
            self.primary_only_llm.chat_messages_for_model(|_| {
                vec![
                    ChatMessage::system(system_prompt),
                    ChatMessage::user(p19_translate_en_zh_user(
                        kind_label,
                        chunk_idx,
                        total_chunks.max(chunk_idx + 1),
                        &title_owned,
                        &slot_text,
                    )),
                ]
            }),
        )
        .await;
        let raw = res?;
        Ok(strip_optional_body_tags(raw.trim()))
    }

    /// Translates a slice of feed rows, persisting each successful translation to SQLite and
    /// reporting completion progress via `progress_cb(done, total, item)`.
    pub async fn translate_feed_rows(
        &self,
        db: &Database,
        items: &[FeedItemRow],
        mut progress_cb: impl FnMut(usize, usize, &FeedItemRow),
    ) -> usize {
        let eligible: Vec<(usize, TranslatableKind)> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| {
                let kind = is_translatable_source(&row.platform, &row.canonical_url)?;
                if kind == TranslatableKind::Youtube && !row.full_text_fetched {
                    return None;
                }
                Some((idx, kind))
            })
            .collect();
        let total = eligible.len();
        if total == 0 {
            return 0;
        }

        let mut queue: VecDeque<(usize, TranslatableKind)> = eligible.into_iter().collect();
        let mut set: JoinSet<(usize, Result<TranslatedContent>)> = JoinSet::new();
        let mut done = 0usize;
        let mut succeeded = 0usize;

        while !queue.is_empty() || !set.is_empty() {
            while set.len() < MAX_CONCURRENT_BATCH_ITEMS {
                let Some((idx, kind)) = queue.pop_front() else {
                    break;
                };
                let translator = self.clone();
                let title = items[idx].title.clone();
                let raw_text = items[idx].raw_text.clone();
                let already_has_title = items[idx]
                    .translated_title
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty());
                let prio = crate::llm::current_llm_priority();
                set.spawn(crate::llm::with_llm_priority(prio, async move {
                    let res = translator
                        .translate_item_internal(
                            kind,
                            &title,
                            &raw_text,
                            Some(MAX_AUTO_TRANSLATE_CHARS),
                            already_has_title,
                            Priority::Batch,
                            None,
                        )
                        .await;
                    (idx, res)
                }));
            }

            let Some(joined) = set.join_next().await else {
                break;
            };
            let Ok((idx, res)) = joined else {
                continue;
            };
            done += 1;
            let row = &items[idx];
            match res {
                Ok(translated) => match db.update_feed_item_translation(
                    &row.id,
                    &row.raw_text,
                    translated.translated_title.as_deref(),
                    &translated.translated_text,
                ) {
                    Ok(true) => succeeded += 1,
                    Ok(false) => {
                        warn!(
                            item_id = %row.id,
                            "discarded stale P19 translation because raw_text was upgraded concurrently"
                        );
                    }
                    Err(err) => {
                        warn!(item_id = %row.id, "failed to save translation: {err}");
                    }
                },
                Err(err) => {
                    warn!(item_id = %row.id, title = %row.title, "P19 translation failed: {err}");
                }
            }
            progress_cb(done, total, row);
        }

        succeeded
    }

    /// Backfills untranslated RSS library rows (all sources including `TranslatableKind::General`)
    /// using `Priority::Batch`, supporting cooperative cancellation and stopping early after
    /// consecutive failures when the free translator becomes unavailable.
    pub async fn translate_rss_backfill_rows(
        &self,
        db: &Database,
        items: &[FeedItemRow],
        cancel: Option<CancellationToken>,
        mut progress_cb: impl FnMut(usize, usize, &FeedItemRow),
    ) -> RssBackfillResult {
        let mut body_jobs: Vec<(usize, TranslatableKind)> = Vec::new();
        let mut title_only_jobs: Vec<usize> = Vec::new();

        for (idx, row) in items.iter().enumerate() {
            let need = rss_row_translation_need(row);
            if need.needs_body {
                let kind = is_translatable_source(&row.platform, &row.canonical_url)
                    .unwrap_or(TranslatableKind::General);
                body_jobs.push((idx, kind));
            } else if need.needs_title {
                title_only_jobs.push(idx);
            }
        }

        let total = body_jobs.len() + title_only_jobs.len();
        if total == 0 {
            return RssBackfillResult::default();
        }

        let mut result = RssBackfillResult::default();
        let mut done = 0usize;
        let mut consecutive_failures = 0usize;

        // 1. Batch-translate title-only RSS rows (e.g., empty body or Chinese body with foreign title).
        for chunk in title_only_jobs.chunks(FREE_BATCH_MAX_SLOTS) {
            if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                result.cancelled = true;
                return result;
            }
            if consecutive_failures >= RSS_BACKFILL_CONSECUTIVE_FAILURE_LIMIT {
                result.stopped_on_unavailable = true;
                return result;
            }

            let texts: Vec<String> = chunk
                .iter()
                .map(|&idx| normalize_single_line_title(&items[idx].title))
                .collect();
            let req = TranslateBatchRequest {
                texts,
                source_lang: LangCode::Auto,
                target_lang: LangCode::ZhHans,
                priority: Priority::Batch,
                batch_mode: BatchMode::Standard,
                timeout: None,
                accept_unchanged: false,
                cancel: cancel.clone(),
            };
            match self.free_translator.translate_batch_slots(req).await {
                Ok(outcome) => {
                    let mut updates: Vec<(String, String)> = Vec::new();
                    let mut chunk_succeeded = 0usize;
                    for (&idx, slot_res) in chunk.iter().zip(outcome.slots) {
                        let row = &items[idx];
                        match slot_res {
                            Ok(raw) => {
                                let clean = clean_translated_title_line(&raw);
                                if !clean.is_empty() {
                                    updates.push((row.id.clone(), clean));
                                    chunk_succeeded += 1;
                                } else {
                                    result.failed += 1;
                                    result.failed_ids.push(row.id.clone());
                                }
                            }
                            Err(err) => {
                                warn!(item_id = %row.id, "RSS backfill title translation failed: {err}");
                                result.failed += 1;
                                result.failed_ids.push(row.id.clone());
                            }
                        }
                    }
                    if !updates.is_empty() {
                        match db.update_feed_item_translated_titles_batch(&updates) {
                            Ok(n) => {
                                result.translated += n;
                                if chunk_succeeded > 0 {
                                    consecutive_failures = 0;
                                }
                            }
                            Err(err) => {
                                warn!("failed to save RSS backfill translated titles: {err}");
                            }
                        }
                    } else if chunk_succeeded == 0 {
                        consecutive_failures += 1;
                    }
                    for &idx in chunk {
                        done += 1;
                        progress_cb(done, total, &items[idx]);
                    }
                }
                Err(TranslateError::Cancelled) => {
                    result.cancelled = true;
                    return result;
                }
                Err(err) => {
                    warn!("RSS backfill title batch failed: {err}");
                    consecutive_failures += 1;
                    for &idx in chunk {
                        result.failed += 1;
                        result.failed_ids.push(items[idx].id.clone());
                        done += 1;
                        progress_cb(done, total, &items[idx]);
                    }
                }
            }
        }

        // 2. Translate body (+ title when missing) RSS rows with gentle concurrency.
        let mut queue: VecDeque<(usize, TranslatableKind)> = body_jobs.into_iter().collect();
        let mut set: JoinSet<(usize, Result<TranslatedContent>)> = JoinSet::new();

        while !queue.is_empty() || !set.is_empty() {
            let stop_spawning = cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
                || consecutive_failures >= RSS_BACKFILL_CONSECUTIVE_FAILURE_LIMIT;
            if stop_spawning {
                if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                    result.cancelled = true;
                } else {
                    result.stopped_on_unavailable = true;
                }
                queue.clear();
            }

            while !stop_spawning && set.len() < MAX_CONCURRENT_RSS_BACKFILL_ITEMS {
                let Some((idx, kind)) = queue.pop_front() else {
                    break;
                };
                let translator = self.clone();
                let title = items[idx].title.clone();
                let raw_text = items[idx].raw_text.clone();
                let already_has_title = items[idx]
                    .translated_title
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty());
                let item_cancel = cancel.clone();
                let prio = crate::llm::current_llm_priority();
                set.spawn(crate::llm::with_llm_priority(prio, async move {
                    let res = translator
                        .translate_item_internal(
                            kind,
                            &title,
                            &raw_text,
                            Some(MAX_AUTO_TRANSLATE_CHARS),
                            already_has_title,
                            Priority::Batch,
                            item_cancel,
                        )
                        .await;
                    (idx, res)
                }));
            }

            let Some(joined) = set.join_next().await else {
                break;
            };
            let Ok((idx, res)) = joined else {
                continue;
            };
            done += 1;
            let row = &items[idx];
            match res {
                Ok(translated) => {
                    let persisted = if !translated.translated_text.trim().is_empty() {
                        db.update_feed_item_translation(
                            &row.id,
                            &row.raw_text,
                            translated.translated_title.as_deref(),
                            &translated.translated_text,
                        )
                    } else if let Some(zh_title) = translated
                        .translated_title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        db.update_feed_item_translated_titles_batch(&[(
                            row.id.clone(),
                            zh_title.to_owned(),
                        )])
                        .map(|n| n > 0)
                    } else {
                        Ok(false)
                    };
                    match persisted {
                        Ok(true) => {
                            result.translated += 1;
                            consecutive_failures = 0;
                        }
                        Ok(false) => {
                            warn!(
                                item_id = %row.id,
                                "discarded stale RSS backfill translation because raw_text changed concurrently"
                            );
                        }
                        Err(err) => {
                            warn!(item_id = %row.id, "failed to save RSS backfill translation: {err}");
                            result.failed += 1;
                            result.failed_ids.push(row.id.clone());
                        }
                    }
                }
                Err(err) => {
                    if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                        result.cancelled = true;
                    } else {
                        warn!(item_id = %row.id, title = %row.title, "RSS backfill translation failed: {err}");
                        result.failed += 1;
                        result.failed_ids.push(row.id.clone());
                        consecutive_failures += 1;
                    }
                }
            }
            progress_cb(done, total, row);
        }

        result
    }

    async fn translate_single_title(&self, title: &str) -> Option<String> {
        let title_owned = normalize_single_line_title(title);
        if title_owned.is_empty() {
            return None;
        }
        let permit = self.primary_only_llm.acquire_concurrency_permit().await;
        let (_permit, res) = LlmClient::run_with_permit(
            permit,
            self.primary_only_llm.chat_messages_for_model(|_| {
                vec![
                    ChatMessage::system(
                        "将以下英文标题翻译为简洁准确的中文标题，保留 URL 和专有名词，只输出单行译题。",
                    ),
                    ChatMessage::user(title_owned.clone()),
                ]
            }),
        )
        .await;
        match res {
            Ok(raw_title) => {
                let cleaned = crate::llm::strip_think_tags(&raw_title);
                cleaned
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(clean_translated_title_line)
                    .filter(|s| !s.is_empty())
            }
            Err(err) => {
                warn!(error = %err, "single title translation failed; keeping original title");
                None
            }
        }
    }

    /// Batch-translates English active-search titles via `FreeTranslator`, falling back per
    /// failed chunk to the primary LLM when usable.
    ///
    /// Deduplication across `candidates` relies strictly on canonical URL and platform UID
    /// (`active_search_item_keys` / `external_id`) — NEVER on text `title`, so distinct posts
    /// that happen to share identical title text remain independent items and all receive
    /// `translated_title`.
    pub async fn translate_active_search_titles_batch(
        &self,
        db: &Database,
        candidates: &[ActiveSearchTitleCandidate],
        mut progress_cb: impl FnMut(usize, usize),
    ) -> usize {
        let mut groups: Vec<TitleBatchGroup> = Vec::new();
        let mut key_to_group: HashMap<String, usize> = HashMap::new();

        for cand in candidates {
            let single_line = normalize_single_line_title(&cand.title);
            if single_line.is_empty() {
                continue;
            }
            let canon = canonicalize_url(&cand.canonical_url);
            let mut lookup_keys = Vec::with_capacity(6);
            if !canon.is_empty() {
                lookup_keys.push(format!("canon:{canon}"));
            }
            lookup_keys.extend(ideadig_connectors::active_search_item_keys(
                &cand.platform,
                &cand.external_id,
                &cand.canonical_url,
            ));
            if lookup_keys.is_empty() {
                lookup_keys.push(format!("id:{}", cand.id));
            }

            if let Some(g_idx) = lookup_keys
                .iter()
                .find_map(|k| key_to_group.get(k).copied())
            {
                let grp = &mut groups[g_idx];
                if !grp.ids.contains(&cand.id) {
                    grp.ids.push(cand.id.clone());
                }
                for k in lookup_keys {
                    key_to_group.entry(k).or_insert(g_idx);
                }
            } else {
                let g_idx = groups.len();
                for k in lookup_keys {
                    key_to_group.insert(k, g_idx);
                }
                groups.push(TitleBatchGroup {
                    ids: vec![cand.id.clone()],
                    single_line_title: single_line,
                });
            }
        }

        groups.retain(|g| needs_title_zh_translation(&g.single_line_title));
        let total_groups = groups.len();
        if total_groups == 0 {
            return 0;
        }

        let chunks: Vec<Vec<TitleBatchGroup>> = groups
            .chunks(TITLE_TRANSLATE_BATCH_SIZE)
            .map(<[TitleBatchGroup]>::to_vec)
            .collect();
        let mut done_groups = 0usize;
        let mut updated_rows = 0usize;

        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            let mut db_updates: Vec<(String, String)> = Vec::new();
            let mut slots: Vec<TranslationSlot> = Vec::with_capacity(chunk.len());
            let mut send_indices: Vec<usize> = Vec::new();
            let seed_base = format!("batch-title:{chunk_idx}");

            for (pos, grp) in chunk.iter().enumerate() {
                let slot = TranslationSlot::new(
                    0,
                    grp.single_line_title.clone(),
                    true,
                    &seed_base,
                    pos,
                );
                if slot.resolved_text.is_none() {
                    send_indices.push(pos);
                }
                slots.push(slot);
            }

            let mut failed_positions: Vec<usize> = Vec::new();
            if !send_indices.is_empty() {
                let texts: Vec<String> = send_indices
                    .iter()
                    .map(|&pos| slots[pos].masked_text.clone())
                    .collect();
                let req = TranslateBatchRequest {
                    texts,
                    source_lang: LangCode::Auto,
                    target_lang: LangCode::ZhHans,
                    priority: Priority::Batch,
                    batch_mode: BatchMode::Standard,
                    timeout: None,
                    accept_unchanged: false,
                    cancel: None,
                };
                match self.free_translator.translate_batch_slots(req).await {
                    Ok(outcome) => {
                        for (&pos, slot_res) in send_indices.iter().zip(outcome.slots) {
                            match slot_res {
                                Ok(raw) => match slots[pos].restore(&raw) {
                                    Ok(restored) => {
                                        let cleaned = normalize_single_line_title(&restored);
                                        if cleaned.is_empty() {
                                            failed_positions.push(pos);
                                        } else {
                                            slots[pos].resolved_text = Some(cleaned);
                                        }
                                    }
                                    Err(_) => failed_positions.push(pos),
                                },
                                Err(_) => failed_positions.push(pos),
                            }
                        }
                    }
                    Err(_) => {
                        failed_positions.extend_from_slice(&send_indices);
                    }
                }
            }

            if !failed_positions.is_empty() && self.primary_only_llm.is_usable() {
                let failed_groups: Vec<TitleBatchGroup> = failed_positions
                    .iter()
                    .map(|&pos| chunk[pos].clone())
                    .collect();
                let primary_parsed = self
                    .fallback_title_groups_via_primary(&failed_groups, chunk_idx, chunks.len())
                    .await;
                for (local_idx, zh_title) in primary_parsed {
                    if let Some(&pos) = failed_positions.get(local_idx) {
                        slots[pos].resolved_text = Some(zh_title);
                    }
                }
            }

            for (pos, grp) in chunk.iter().enumerate() {
                if let Some(zh_title) = slots[pos].resolved_text.as_deref() {
                    for item_id in &grp.ids {
                        db_updates.push((item_id.clone(), zh_title.to_owned()));
                    }
                }
            }
            if !db_updates.is_empty() {
                match db.update_feed_item_translated_titles_batch(&db_updates) {
                    Ok(n) => updated_rows += n,
                    Err(err) => {
                        warn!(error = %err, "failed to persist batch translated titles");
                    }
                }
            }
            done_groups += chunk.len();
            progress_cb(done_groups, total_groups);
        }

        updated_rows
    }

    async fn fallback_title_groups_via_primary(
        &self,
        groups: &[TitleBatchGroupRef],
        chunk_idx: usize,
        total_chunks: usize,
    ) -> HashMap<usize, String> {
        if groups.is_empty() {
            return HashMap::new();
        }
        const BATCH_TITLES_FALLBACK_SYSTEM: &str = "将输入的编号英文标题逐行翻译为中文，严格保留相同行数与 [序号] 前缀，保留 URL 与专有名词，严禁合并、遗漏或附加解释。";
        let numbered_input =
            format_numbered_title_batch(groups.iter().map(|g| g.single_line_title.as_str()));

        let mut retries = 0usize;
        let raw_output = loop {
            let permit = self.primary_only_llm.acquire_concurrency_permit().await;
            let llm = self.primary_only_llm.clone();
            let input_owned = numbered_input.clone();
            let (permit, res) = LlmClient::run_with_permit(
                permit,
                llm.chat_messages_for_model(|_| {
                    vec![
                        ChatMessage::system(BATCH_TITLES_FALLBACK_SYSTEM),
                        ChatMessage::user(format!("<source_titles>\n{input_owned}\n</source_titles>")),
                    ]
                }),
            )
            .await;
            match res {
                Ok(out) => {
                    drop(permit);
                    break Some(out);
                }
                Err(err) => {
                    let retryable = matches!(err, CoreError::Http(_) | CoreError::Llm(_));
                    let _ = self
                        .primary_only_llm
                        .backoff_concurrency_from(permit.acquired_limit());
                    drop(permit);
                    if retryable && retries < MAX_CHUNK_RETRIES {
                        retries += 1;
                        warn!(
                            chunk = chunk_idx + 1,
                            total_chunks,
                            retry = retries,
                            error = %err,
                            "primary fallback batch title translation failed; retrying"
                        );
                    } else {
                        warn!(
                            chunk = chunk_idx + 1,
                            total_chunks,
                            error = %err,
                            "primary fallback batch title translation skipped after retries"
                        );
                        break None;
                    }
                }
            }
        };

        let Some(raw_output) = raw_output else {
            return HashMap::new();
        };

        let mut parsed = parse_batch_translated_titles(&raw_output, groups.len());
        if groups.len() > 1 && parsed.len() < groups.len() {
            for (pos, grp) in groups.iter().enumerate() {
                if !parsed.contains_key(&pos)
                    && let Some(single_zh) =
                        self.translate_single_title(&grp.single_line_title).await
                {
                    parsed.insert(pos, single_zh);
                }
            }
        } else if groups.len() == 1 && parsed.is_empty() {
            let fallback = crate::llm::strip_think_tags(&raw_output)
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(clean_translated_title_line)
                .filter(|s| !s.is_empty());
            if let Some(zh) = fallback {
                parsed.insert(0, zh);
            }
        }
        parsed
    }
}

#[derive(Clone)]
struct TitleBatchGroup {
    ids: Vec<String>,
    single_line_title: String,
}

type TitleBatchGroupRef = TitleBatchGroup;

// ---------------------------------------------------------------------------
// Internal Markdown template, slot masking, & tag helpers
// ---------------------------------------------------------------------------

enum TemplateSegment {
    Verbatim(String),
    Slot(usize),
}

struct TranslationSlot {
    chunk_idx: usize,
    original_inner: String,
    masked_text: String,
    codec: PlaceholderCodec,
    link_targets: Vec<String>,
    is_title: bool,
    resolved_text: Option<String>,
}

impl TranslationSlot {
    fn new(
        chunk_idx: usize,
        original_inner: String,
        is_title: bool,
        seed_base: &str,
        slot_idx: usize,
    ) -> Self {
        let mut codec = PlaceholderCodec::from_seed(&format!("{seed_base}:s{slot_idx}"));
        let mut link_targets = Vec::new();
        let mut masked_text = String::with_capacity(original_inner.len());
        transform_inline_tokens(&original_inner, &mut masked_text, &mut |raw, is_link_target, buf| {
            let token = codec.mask(raw);
            if is_link_target {
                link_targets.push(raw.to_owned());
            }
            buf.push_str(&token);
        });
        let resolved_text = if slot_needs_translation(&masked_text) {
            None
        } else {
            Some(original_inner.clone())
        };
        Self {
            chunk_idx,
            original_inner,
            masked_text,
            codec,
            link_targets,
            is_title,
            resolved_text,
        }
    }

    fn restore(&self, raw_translated: &str) -> std::result::Result<String, free_translate::PlaceholderError> {
        let mut restored = self.codec.restore_with_tolerance(raw_translated)?;
        // Collapse accidental whitespace inserted between `]` and a masked `(url)` target.
        for target in &self.link_targets {
            let spaced = format!("] {target}");
            if restored.contains(&spaced) {
                restored = restored.replace(&spaced, &format!("]{target}"));
            }
        }
        Ok(restored)
    }
}

fn slot_needs_translation(masked_text: &str) -> bool {
    static RE_FRTERM: OnceLock<Regex> = OnceLock::new();
    let re = RE_FRTERM.get_or_init(|| {
        Regex::new(r"__FRTERM_[a-fA-F0-9]{12}_x*\d+__").expect("frterm token regex")
    });
    let stripped = re.replace_all(masked_text, " ");
    let (cjk, kana_hangul, foreign_alpha) = classify_script_counts(&stripped);
    kana_hangul > 0 || (foreign_alpha >= 2 && (cjk == 0 || cjk * 4 < foreign_alpha))
}

fn is_horizontal_rule_line(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            if let Some(m) = marker {
                if m != ch {
                    return false;
                }
            } else {
                marker = Some(ch);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

/// Splits structural Markdown prefixes (blockquote, heading, task/bullet/ordered list)
/// off the front of a line so they are kept verbatim outside translation slots.
fn split_line_structural_prefix(line: &str) -> (&str, &str) {
    let mut pos = 0usize;
    let bytes = line.as_bytes();

    // Repeated leading blockquote markers (`> `, `>> `, `  > `).
    loop {
        let mut p = pos;
        while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p < bytes.len() && bytes[p] == b'>' {
            p += 1;
            if p < bytes.len() && bytes[p] == b' ' {
                p += 1;
            }
            pos = p;
        } else {
            break;
        }
    }

    // Consume indentation before heading or list markers.
    let mut p = pos;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }

    // Heading prefix (`# `..`###### `).
    let hashes = bytes[p..].iter().take_while(|&&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let after_hashes = p + hashes;
        if let Some(ws_ch) = line[after_hashes..].chars().next()
            && ws_ch.is_whitespace()
        {
            let mut end = after_hashes;
            while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
                end += 1;
            }
            return (&line[..end], &line[end..]);
        }
    }

    // Unordered list or task checkbox prefix (`- `, `* `, `+ `, `- [x] `, `- [ ] `).
    if p < bytes.len() && matches!(bytes[p], b'-' | b'*' | b'+') {
        let mut end = p + 1;
        if end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
            while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
                end += 1;
            }
            // Optional task checkbox `[ ]` / `[x]` / `[X]`.
            if bytes.get(end) == Some(&b'[')
                && bytes.get(end + 1).is_some_and(|b| matches!(b, b' ' | b'x' | b'X'))
                && bytes.get(end + 2) == Some(&b']')
                && bytes.get(end + 3).is_some_and(|b| matches!(b, b' ' | b'\t'))
            {
                end += 4;
                while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
                    end += 1;
                }
            }
            return (&line[..end], &line[end..]);
        }
    }

    // Ordered list prefix (`1. `, `2) `).
    let digits = bytes[p..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && p + digits < bytes.len()
        && matches!(bytes[p + digits], b'.' | b')')
        && bytes.get(p + digits + 1).is_some_and(|b| matches!(b, b' ' | b'\t'))
    {
        let mut end = p + digits + 2;
        while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
            end += 1;
        }
        return (&line[..end], &line[end..]);
    }

    (&line[..pos], &line[pos..])
}

/// Splits a Markdown table row into alternating verbatim delimiters (pipes & surrounding
/// whitespace) and cell inner slices, respecting escaped `\|` and backtick code spans.
fn emit_table_row_segments(
    line: &str,
    chunk_idx: usize,
    seed_base: &str,
    slots: &mut Vec<TranslationSlot>,
    send_indices: &mut Vec<usize>,
    segments: &mut Vec<TemplateSegment>,
) {
    let bytes = line.as_bytes();
    let mut cell_start = 0usize;
    let mut i = 0usize;

    let push_cell = |raw_cell: &str,
                     slots: &mut Vec<TranslationSlot>,
                     send_indices: &mut Vec<usize>,
                     segments: &mut Vec<TemplateSegment>| {
        let trimmed = raw_cell.trim();
        if trimmed.is_empty() {
            if !raw_cell.is_empty() {
                segments.push(TemplateSegment::Verbatim(raw_cell.to_owned()));
            }
            return;
        }
        let lead_len = raw_cell.len() - raw_cell.trim_start().len();
        let trail_start = raw_cell.trim_end().len();
        if lead_len > 0 {
            segments.push(TemplateSegment::Verbatim(raw_cell[..lead_len].to_owned()));
        }
        let idx = slots.len();
        let slot = TranslationSlot::new(chunk_idx, trimmed.to_owned(), false, seed_base, idx);
        if slot.resolved_text.is_none() {
            send_indices.push(idx);
        }
        slots.push(slot);
        segments.push(TemplateSegment::Slot(idx));
        if trail_start < raw_cell.len() {
            segments.push(TemplateSegment::Verbatim(raw_cell[trail_start..].to_owned()));
        }
    };

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let ch = line[i + 1..].chars().next().unwrap_or('\\');
            i += 1 + ch.len_utf8();
            continue;
        }
        if bytes[i] == b'`' {
            let tick_len = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if let Some(end) = find_closing_backticks(line, i + tick_len, tick_len) {
                i = end;
                continue;
            }
            i += tick_len;
            continue;
        }
        if bytes[i] == b'|' {
            push_cell(&line[cell_start..i], slots, send_indices, segments);
            segments.push(TemplateSegment::Verbatim("|".to_owned()));
            i += 1;
            cell_start = i;
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }
    push_cell(&line[cell_start..], slots, send_indices, segments);
}

fn decompose_chunk_template(
    chunk: &str,
    chunk_idx: usize,
    seed_base: &str,
    slots: &mut Vec<TranslationSlot>,
    send_indices: &mut Vec<usize>,
) -> Vec<TemplateSegment> {
    let mut segments: Vec<TemplateSegment> = Vec::new();
    let lines: Vec<&str> = chunk.split_inclusive('\n').collect();
    let mut i = 0usize;

    while i < lines.len() {
        let raw_line = lines[i];
        let (line, eol) = if let Some(stripped) = raw_line.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = raw_line.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (raw_line, "")
        };
        let trimmed = line.trim();

        // 1. Fenced code block (``` or ~~~) — skipped verbatim.
        if let Some((fc, flen)) = parse_opening_fence(trimmed) {
            let mut buf = String::from(raw_line);
            i += 1;
            while i < lines.len() {
                let next_raw = lines[i];
                buf.push_str(next_raw);
                let next_trim = next_raw.trim();
                i += 1;
                if is_closing_fence(next_trim, fc, flen) {
                    break;
                }
            }
            segments.push(TemplateSegment::Verbatim(buf));
            continue;
        }

        // 2. Standalone display LaTeX block (`$$...$$`) — skipped verbatim.
        if trimmed.starts_with("$$") {
            if trimmed.len() >= 4 && trimmed.ends_with("$$") {
                segments.push(TemplateSegment::Verbatim(raw_line.to_owned()));
                i += 1;
            } else {
                let mut buf = String::from(raw_line);
                i += 1;
                while i < lines.len() {
                    let next_raw = lines[i];
                    buf.push_str(next_raw);
                    let next_trim = next_raw.trim();
                    i += 1;
                    if next_trim.ends_with("$$") {
                        break;
                    }
                }
                segments.push(TemplateSegment::Verbatim(buf));
            }
            continue;
        }

        // 3. Blank line, horizontal rule, or table alignment separator — skipped verbatim.
        if trimmed.is_empty()
            || is_horizontal_rule_line(trimmed)
            || is_table_separator_line(trimmed)
        {
            segments.push(TemplateSegment::Verbatim(raw_line.to_owned()));
            i += 1;
            continue;
        }

        // 4. Table row — keep pipes & outer whitespace verbatim, translate cell contents as slots.
        let is_table_row = is_table_line(trimmed)
            || (trimmed.contains('|')
                && i + 1 < lines.len()
                && is_table_separator_line(lines[i + 1].trim()));
        if is_table_row {
            emit_table_row_segments(line, chunk_idx, seed_base, slots, send_indices, &mut segments);
            if !eol.is_empty() {
                segments.push(TemplateSegment::Verbatim(eol.to_owned()));
            }
            i += 1;
            continue;
        }

        // 5. Regular line with optional structural prefix (`> `, `# `, `- [x] `, `1. `).
        let (prefix, inner) = split_line_structural_prefix(line);
        if !prefix.is_empty() {
            segments.push(TemplateSegment::Verbatim(prefix.to_owned()));
        }
        let inner_trimmed_end = inner.trim_end();
        let trailing_ws = &inner[inner_trimmed_end.len()..];
        if !inner_trimmed_end.is_empty() {
            let idx = slots.len();
            let slot = TranslationSlot::new(
                chunk_idx,
                inner_trimmed_end.to_owned(),
                false,
                seed_base,
                idx,
            );
            if slot.resolved_text.is_none() {
                send_indices.push(idx);
            }
            slots.push(slot);
            segments.push(TemplateSegment::Slot(idx));
        }
        if !trailing_ws.is_empty() || !eol.is_empty() {
            let mut tail = String::with_capacity(trailing_ws.len() + eol.len());
            tail.push_str(trailing_ws);
            tail.push_str(eol);
            segments.push(TemplateSegment::Verbatim(tail));
        }
        i += 1;
    }

    segments
}

fn assemble_chunk_template(segments: Vec<TemplateSegment>, slots: &[TranslationSlot]) -> String {
    let mut out = String::new();
    for seg in segments {
        match seg {
            TemplateSegment::Verbatim(s) => out.push_str(&s),
            TemplateSegment::Slot(idx) => {
                if let Some(slot) = slots.get(idx) {
                    if let Some(ref resolved) = slot.resolved_text {
                        out.push_str(resolved);
                    } else {
                        out.push_str(&slot.original_inner);
                    }
                }
            }
        }
    }
    out
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

fn is_closing_fence(trimmed: &str, fence_char: char, fence_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= fence_len && trimmed[count..].trim().is_empty()
}

fn strip_fenced_code_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut fence: Option<(char, usize)> = None;

    for raw_line in input.split_inclusive('\n') {
        let trimmed = raw_line.trim();
        if let Some((fc, flen)) = fence {
            if is_closing_fence(trimmed, fc, flen) {
                fence = None;
            }
            out.push('\n');
        } else if let Some(opened) = parse_opening_fence(trimmed) {
            fence = Some(opened);
            out.push('\n');
        } else {
            out.push_str(raw_line);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Heading,
    Protected,
    Paragraph,
}

#[derive(Debug, Clone)]
struct MdBlock {
    kind: BlockKind,
    text: String,
}

fn is_heading_line(trimmed: &str) -> bool {
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    (1..=6).contains(&hashes) && trimmed.chars().nth(hashes).is_some_and(char::is_whitespace)
}

fn is_table_line(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('|') {
        return true;
    }
    // Pipe-delimited table line without leading pipe (e.g. `Col A | Col B` / `--- | ---`)
    let pipe_count = trimmed.chars().filter(|&c| c == '|').count();
    pipe_count >= 2 || (pipe_count == 1 && is_table_separator_line(trimmed))
}

fn is_table_separator_line(trimmed: &str) -> bool {
    trimmed.contains('|')
        && trimmed.contains('-')
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn parse_markdown_blocks(markdown: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut blocks: Vec<MdBlock> = Vec::new();
    let mut para_lines: Vec<&str> = Vec::new();
    let mut i = 0usize;

    let flush_para = |blocks: &mut Vec<MdBlock>, para_lines: &mut Vec<&str>| {
        if !para_lines.is_empty() {
            let text = para_lines.join("\n");
            if !text.trim().is_empty() {
                blocks.push(MdBlock {
                    kind: BlockKind::Paragraph,
                    text,
                });
            }
            para_lines.clear();
        }
    };

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        // 1. Fenced code block (``` or ~~~)
        if let Some((fc, flen)) = parse_opening_fence(trimmed) {
            flush_para(&mut blocks, &mut para_lines);
            let mut buf = vec![line];
            i += 1;
            while i < lines.len() {
                let l = lines[i];
                buf.push(l);
                i += 1;
                if is_closing_fence(l.trim(), fc, flen) {
                    break;
                }
            }
            blocks.push(MdBlock {
                kind: BlockKind::Protected,
                text: buf.join("\n"),
            });
            continue;
        }

        // 2. Display LaTeX block ($$...$$)
        if trimmed.starts_with("$$") {
            flush_para(&mut blocks, &mut para_lines);
            if trimmed.len() >= 4 && trimmed.ends_with("$$") {
                blocks.push(MdBlock {
                    kind: BlockKind::Protected,
                    text: line.to_owned(),
                });
                i += 1;
            } else {
                let mut buf = vec![line];
                i += 1;
                while i < lines.len() {
                    let l = lines[i];
                    buf.push(l);
                    i += 1;
                    if l.trim().ends_with("$$") {
                        break;
                    }
                }
                blocks.push(MdBlock {
                    kind: BlockKind::Protected,
                    text: buf.join("\n"),
                });
            }
            continue;
        }

        // 3. Markdown table block
        let starts_table = trimmed.starts_with('|')
            || (trimmed.contains('|')
                && i + 1 < lines.len()
                && is_table_separator_line(lines[i + 1].trim()));
        if starts_table {
            flush_para(&mut blocks, &mut para_lines);
            let mut buf = vec![line];
            i += 1;
            while i < lines.len() && is_table_line(lines[i].trim()) {
                buf.push(lines[i]);
                i += 1;
            }
            blocks.push(MdBlock {
                kind: BlockKind::Protected,
                text: buf.join("\n"),
            });
            continue;
        }

        // 4. Markdown heading
        if is_heading_line(trimmed) {
            flush_para(&mut blocks, &mut para_lines);
            blocks.push(MdBlock {
                kind: BlockKind::Heading,
                text: line.to_owned(),
            });
            i += 1;
            continue;
        }

        // 5. Blank line separates paragraphs
        if trimmed.is_empty() {
            flush_para(&mut blocks, &mut para_lines);
            i += 1;
            continue;
        }

        para_lines.push(line);
        i += 1;
    }

    flush_para(&mut blocks, &mut para_lines);
    blocks
}

fn append_block(current: &mut String, current_chars: &mut usize, text: &str, text_chars: usize) {
    if !current.is_empty() {
        current.push_str("\n\n");
        *current_chars += 2;
    }
    current.push_str(text);
    *current_chars += text_chars;
}

fn split_long_paragraph(para: &str, target_chars: usize, max_chars: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut remaining = para.trim();

    while !remaining.is_empty() {
        let rem_chars = remaining.chars().count();
        if rem_chars <= max_chars {
            pieces.push(remaining.to_owned());
            break;
        }

        // Find the best sentence boundary <= max_chars (preferring >= target_chars / 2).
        let mut best_sentence_cut: Option<usize> = None;
        let mut best_space_cut: Option<usize> = None;
        let mut fallback_cut = remaining.len();
        let mut prev_char = '\0';

        for (char_idx, (byte_idx, ch)) in remaining.char_indices().enumerate() {
            if char_idx > max_chars {
                break;
            }
            if char_idx == max_chars {
                fallback_cut = byte_idx;
            }
            if ch.is_whitespace() && char_idx >= target_chars / 2 {
                best_space_cut = Some(byte_idx);
                if matches!(prev_char, '.' | '?' | '!' | '。' | '？' | '！') {
                    best_sentence_cut = Some(byte_idx);
                    if char_idx >= target_chars {
                        break;
                    }
                }
            }
            prev_char = ch;
        }

        let raw_cut = best_sentence_cut
            .or(best_space_cut)
            .unwrap_or(fallback_cut);
        let cut = if raw_cut == 0 {
            remaining
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(remaining.len())
        } else {
            raw_cut
        };
        let head = remaining[..cut].trim();
        if !head.is_empty() {
            pieces.push(head.to_owned());
        }
        remaining = remaining[cut..].trim_start();
    }

    pieces
}

/// Returns `true` when a headline (after stripping inline code, LaTeX, Markdown link targets,
/// and bare URLs) requires Chinese translation: `kana_hangul >= 2 || (foreign_alpha >= 4 && cjk * 4 < foreign_alpha)`.
pub fn needs_title_zh_translation(title: &str) -> bool {
    let cleaned = strip_inline_non_prose(title);
    let (cjk, kana_hangul, foreign_alpha) = classify_script_counts(&cleaned);
    kana_hangul >= 2 || (foreign_alpha >= 4 && cjk * 4 < foreign_alpha)
}

fn is_han(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}'
    )
}

fn is_kana_or_hangul(ch: char) -> bool {
    matches!(
        ch,
        '\u{3041}'..='\u{3096}'
            | '\u{309D}'..='\u{309F}'
            | '\u{30A1}'..='\u{30FA}'
            | '\u{30FC}'..='\u{30FF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{FF66}'..='\u{FF9D}'
            | '\u{1100}'..='\u{11FF}'
            | '\u{3131}'..='\u{318E}'
            | '\u{AC00}'..='\u{D7A3}'
    )
}

fn is_foreign_alpha(ch: char) -> bool {
    ch.is_alphabetic()
        && !is_han(ch)
        && !is_kana_or_hangul(ch)
        && !matches!(
            ch,
            '\u{3000}'..='\u{303F}' | '\u{3100}'..='\u{312F}' | '\u{FF00}'..='\u{FFEF}'
        )
}

fn classify_script_counts(text: &str) -> (usize, usize, usize) {
    let mut cjk = 0usize;
    let mut kana_hangul = 0usize;
    let mut foreign_alpha = 0usize;
    for ch in text.chars() {
        if is_han(ch) {
            cjk += 1;
        } else if is_kana_or_hangul(ch) {
            kana_hangul += 1;
        } else if is_foreign_alpha(ch) {
            foreign_alpha += 1;
        }
    }
    (cjk, kana_hangul, foreign_alpha)
}

fn strip_display_math_blocks(input: &str) -> String {
    static RE_BLOCK_MATH: OnceLock<Regex> = OnceLock::new();
    let re = RE_BLOCK_MATH.get_or_init(|| Regex::new(r"(?s)\$\$.*?\$\$").expect("block math regex"));
    re.replace_all(input, " ").into_owned()
}

fn strip_inline_non_prose(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    transform_inline_tokens(input, &mut out, &mut |raw, is_link_target, buf| {
        if is_link_target || !raw.is_empty() {
            buf.push(' ');
        }
    });
    out
}

/// Scans a single-line or multi-line string once, invoking `on_protected(raw, is_link_target, out)`
/// for inline code (single/multi backtick), tightly bounded inline math (`$...$`), inline
/// `$$...$$`, Markdown link/image URL targets `(url)` (or whole `[url](url)` / `![](url)`),
/// and bare `http(s)://` URLs.
fn transform_inline_tokens(
    input: &str,
    out: &mut String,
    on_protected: &mut impl FnMut(&str, bool, &mut String),
) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // 1. Escaped delimiter (e.g. `\$`, `` \` ``)
        if bytes[i] == b'\\' && i + 1 < len {
            let next_ch = input[i + 1..].chars().next().unwrap_or('\\');
            let end = i + 1 + next_ch.len_utf8();
            out.push_str(&input[i..end]);
            i = end;
            continue;
        }

        // 2. Single or multi-backtick inline code span (same line)
        if bytes[i] == b'`' {
            let tick_len = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if let Some(end) = find_closing_backticks(input, i + tick_len, tick_len) {
                on_protected(&input[i..end], false, out);
                i = end;
                continue;
            }
            out.push_str(&input[i..i + tick_len]);
            i += tick_len;
            continue;
        }

        // 3. Inline `$$...$$` or tightly bounded `$...$` (does not match `$10 and $20` or `$10-$20`)
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                if let Some(end) = find_closing_double_dollar(input, i + 2) {
                    on_protected(&input[i..end], false, out);
                    i = end;
                    continue;
                }
                out.push_str("$$");
                i += 2;
                continue;
            }
            if let Some(end) = find_closing_inline_math(input, i) {
                on_protected(&input[i..end], false, out);
                i = end;
                continue;
            }
            out.push('$');
            i += 1;
            continue;
        }

        // 4. Markdown image `![alt](url)` or link `[text](url)`
        let is_image = bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[');
        if is_image || bytes[i] == b'[' {
            let label_start = if is_image { i + 2 } else { i + 1 };
            if let Some((label_end, dest_start, dest_end)) =
                parse_md_link_or_image(input, label_start)
            {
                let label = &input[label_start..label_end];
                let trimmed_label = label.trim();
                let label_is_url = is_bare_url_only(trimmed_label);
                if label_is_url || (is_image && trimmed_label.is_empty()) {
                    on_protected(&input[i..dest_end], false, out);
                } else {
                    if is_image {
                        out.push_str("![");
                    } else {
                        out.push('[');
                    }
                    transform_inline_tokens(label, out, on_protected);
                    out.push(']');
                    on_protected(&input[dest_start..dest_end], true, out);
                }
                i = dest_end;
                continue;
            }
        }

        // 5. Bare URL (`http://...` or `https://...`)
        if is_url_prefix(&input[i..]) {
            let url_end = scan_bare_url_end(input, i);
            if url_end > i {
                on_protected(&input[i..url_end], false, out);
                i = url_end;
                continue;
            }
        }

        // Copy single UTF-8 char verbatim
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
}

fn find_closing_backticks(input: &str, start: usize, tick_len: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut j = start;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            return None;
        }
        if bytes[j] == b'`' {
            let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            if run == tick_len {
                return Some(j + run);
            }
            j += run;
            continue;
        }
        j += 1;
    }
    None
}

fn find_closing_double_dollar(input: &str, start: usize) -> Option<usize> {
    let rest = &input[start..];
    let nl = rest.find('\n').unwrap_or(rest.len());
    let line_rest = &rest[..nl];
    let pos = line_rest.find("$$")?;
    Some(start + pos + 2)
}

fn find_closing_inline_math(input: &str, open_dollar: usize) -> Option<usize> {
    let after_open = &input[open_dollar + 1..];
    let first = after_open.chars().next()?;
    if first.is_whitespace() || first == '\n' {
        return None;
    }
    let bytes = input.as_bytes();
    let mut j = open_dollar + 1;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            return None;
        }
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            let ch = input[j + 1..].chars().next().unwrap_or('\\');
            j += 1 + ch.len_utf8();
            continue;
        }
        if bytes[j] == b'$' {
            if bytes.get(j + 1) == Some(&b'$') {
                j += 2;
                continue;
            }
            let prev = input[open_dollar + 1..j].chars().next_back()?;
            let next_is_digit = input[j + 1..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit());
            if !prev.is_whitespace() && !next_is_digit {
                return Some(j + 1);
            }
            return None;
        }
        let ch = input[j..].chars().next().unwrap_or(' ');
        j += ch.len_utf8();
    }
    None
}

fn parse_md_link_or_image(input: &str, label_start: usize) -> Option<(usize, usize, usize)> {
    let bytes = input.as_bytes();
    let mut j = label_start;
    let mut bracket_depth = 1usize;
    let mut label_end = None;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            return None;
        }
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            let ch = input[j + 1..].chars().next().unwrap_or('\\');
            j += 1 + ch.len_utf8();
            continue;
        }
        if bytes[j] == b'`' {
            let tick_len = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            if let Some(end) = find_closing_backticks(input, j + tick_len, tick_len) {
                j = end;
                continue;
            }
            j += tick_len;
            continue;
        }
        if bytes[j] == b'[' {
            bracket_depth += 1;
        } else if bytes[j] == b']' {
            bracket_depth -= 1;
            if bracket_depth == 0 {
                label_end = Some(j);
                break;
            }
        }
        j += 1;
    }
    let label_end = label_end?;
    let dest_start = label_end + 1;
    if bytes.get(dest_start) != Some(&b'(') {
        return None;
    }
    let mut k = dest_start + 1;
    let mut paren_depth = 1usize;
    while k < bytes.len() {
        if bytes[k] == b'\n' {
            return None;
        }
        if bytes[k] == b'\\' && k + 1 < bytes.len() {
            let ch = input[k + 1..].chars().next().unwrap_or('\\');
            k += 1 + ch.len_utf8();
            continue;
        }
        if bytes[k] == b'(' {
            paren_depth += 1;
        } else if bytes[k] == b')' {
            paren_depth -= 1;
            if paren_depth == 0 {
                return Some((label_end, dest_start, k + 1));
            }
        }
        k += 1;
    }
    None
}

fn is_url_prefix(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

fn is_bare_url_only(s: &str) -> bool {
    is_url_prefix(s) && !s.chars().any(char::is_whitespace)
}

fn scan_bare_url_end(input: &str, start: usize) -> usize {
    let mut end = start;
    while end < input.len() {
        let ch = input[end..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
            break;
        }
        end += ch.len_utf8();
    }
    // Trim unmatched trailing sentence punctuation while keeping balanced `(...)` in URLs.
    while end > start {
        let last = input[start..end].chars().next_back().unwrap_or(' ');
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') {
            end -= last.len_utf8();
        } else if last == ')' {
            let slice = &input[start..end];
            let opens = slice.bytes().filter(|&b| b == b'(').count();
            let closes = slice.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                end -= 1;
            } else {
                break;
            }
        } else if last == ']' {
            let slice = &input[start..end];
            let opens = slice.bytes().filter(|&b| b == b'[').count();
            let closes = slice.bytes().filter(|&b| b == b']').count();
            if closes > opens {
                end -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    end
}

fn normalize_single_line_title(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_numbered_title_batch<'a>(titles: impl IntoIterator<Item = &'a str>) -> String {
    titles
        .into_iter()
        .enumerate()
        .map(|(i, t)| format!("[{}] {}", i + 1, t.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn clean_translated_title_line(raw_line: &str) -> String {
    static RE_LEADING_MARKER: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE_TAG: OnceLock<Regex> = OnceLock::new();
    let re_marker = RE_LEADING_MARKER.get_or_init(|| {
        Regex::new(r"^\s*(?:\[\d+\]|【\d+】|\d+[\.\)、])\s*").expect("leading marker")
    });
    let re_tag = RE_TITLE_TAG.get_or_init(|| {
        Regex::new(r"(?is)^<(?:title_zh|target_title)>\s*(.*?)\s*</(?:title_zh|target_title)>$")
            .expect("title tag")
    });

    let mut s = raw_line.trim().to_owned();
    if let Some(caps) = re_tag.captures(&s)
        && let Some(inner) = caps.get(1)
    {
        s = inner.as_str().trim().to_owned();
    }
    s = re_marker.replace(&s, "").trim().to_owned();
    s
}

fn parse_batch_translated_titles(raw: &str, expected_count: usize) -> HashMap<usize, String> {
    static RE_NUMBERED_LINE: OnceLock<Regex> = OnceLock::new();
    static RE_TITLES_BLOCK: OnceLock<Regex> = OnceLock::new();

    let re_numbered = RE_NUMBERED_LINE.get_or_init(|| {
        Regex::new(r"^\s*(?:\[(\d+)\]|【(\d+)】|(\d+)[\.\)、])\s*(.+?)\s*$")
            .expect("numbered title line")
    });
    let re_block = RE_TITLES_BLOCK.get_or_init(|| {
        Regex::new(r"(?is)<(?:target|source)_titles>\s*(.*?)\s*</(?:target|source)_titles>")
            .expect("titles block")
    });

    let cleaned = crate::llm::strip_think_tags(raw);
    let body = re_block
        .captures(&cleaned)
        .and_then(|c| c.get(1).map(|m| m.as_str()))
        .unwrap_or(cleaned.as_str());

    let mut out: HashMap<usize, String> = HashMap::with_capacity(expected_count);
    let mut non_empty_lines: Vec<&str> = Vec::new();

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") {
            continue;
        }
        non_empty_lines.push(trimmed);
        if let Some(caps) = re_numbered.captures(trimmed) {
            let num_str = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str());
            if let Some(Ok(one_based)) = num_str.map(str::parse::<usize>)
                && (1..=expected_count).contains(&one_based)
                && let Some(rest) = caps.get(4)
            {
                let clean = clean_translated_title_line(rest.as_str());
                if !clean.is_empty() {
                    out.insert(one_based - 1, clean);
                }
            }
        }
    }

    if out.is_empty() && non_empty_lines.len() == expected_count {
        for (idx, line) in non_empty_lines.into_iter().enumerate() {
            let clean = clean_translated_title_line(line);
            if !clean.is_empty() {
                out.insert(idx, clean);
            }
        }
    }

    out
}

fn parse_first_chunk_output(raw: &str) -> (Option<String>, String) {
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();
    static RE_TARGET_TITLE: OnceLock<Regex> = OnceLock::new();
    static RE_ECHOED_MARKDOWN: OnceLock<Regex> = OnceLock::new();

    let cleaned = crate::llm::strip_think_tags(raw);
    let re_title = RE_TITLE
        .get_or_init(|| Regex::new(r"(?is)<title_zh>\s*(.*?)\s*</title_zh>").expect("title_zh"));
    let re_target_title = RE_TARGET_TITLE.get_or_init(|| {
        Regex::new(r"(?is)<target_title>\s*(.*?)\s*</target_title>").expect("target_title")
    });
    let re_echoed_markdown = RE_ECHOED_MARKDOWN.get_or_init(|| {
        Regex::new(r"(?is)<(?:target|source)_markdown>\s*(.*?)\s*</(?:target|source)_markdown>")
            .expect("echoed markdown")
    });

    let extracted_title = re_title
        .captures(&cleaned)
        .or_else(|| re_target_title.captures(&cleaned))
        .and_then(|caps| {
            caps.get(1)
                .map(|m| m.as_str().trim().to_owned())
                .filter(|s| !s.is_empty())
        });

    if let Some(caps) = re_echoed_markdown.captures(&cleaned) {
        let inner = caps.get(1).map(|m| m.as_str().trim()).unwrap_or_default();
        return (extracted_title, strip_optional_body_tags(inner));
    }

    if let Some(caps) = re_title.captures(&cleaned) {
        let full = caps.get(0).expect("match 0");
        let before = cleaned[..full.start()].trim();
        let after = cleaned[full.end()..].trim();
        let combined_body = if before.is_empty() {
            after.to_owned()
        } else if after.is_empty() {
            before.to_owned()
        } else {
            format!("{before}\n\n{after}")
        };
        (extracted_title, strip_optional_body_tags(combined_body.trim()))
    } else {
        (extracted_title, strip_optional_body_tags(cleaned.trim()))
    }
}

fn strip_optional_body_tags(text: &str) -> String {
    static RE_ECHOED_MARKDOWN: OnceLock<Regex> = OnceLock::new();
    let re_echoed_markdown = RE_ECHOED_MARKDOWN.get_or_init(|| {
        Regex::new(r"(?is)<(?:target|source)_markdown>\s*(.*?)\s*</(?:target|source)_markdown>")
            .expect("echoed markdown")
    });

    let cleaned = crate::llm::strip_think_tags(text);
    let trimmed = cleaned.trim();
    if let Some(caps) = re_echoed_markdown.captures(trimmed)
        && let Some(inner) = caps.get(1)
    {
        return inner.as_str().trim().to_owned();
    }
    if let Some(rest) = trimmed
        .strip_prefix("<body_zh>")
        .or_else(|| trimmed.strip_prefix("<BODY_ZH>"))
        && let Some(inner) = rest
            .strip_suffix("</body_zh>")
            .or_else(|| rest.strip_suffix("</BODY_ZH>"))
    {
        return inner.trim().to_owned();
    }
    trimmed.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use free_translate::{
        BoxFuture as FtBoxFuture, HttpError as FtHttpError, HttpRequest as FtHttpRequest,
        HttpResponse as FtHttpResponse, HttpTransport as FtHttpTransport, Tier1Config, Tier1Mode,
        Tier2Config, Tier3Config, WaterfallConfig,
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct DisabledTransport;

    impl FtHttpTransport for DisabledTransport {
        fn execute<'a>(
            &'a self,
            _req: FtHttpRequest,
        ) -> FtBoxFuture<'a, std::result::Result<FtHttpResponse, FtHttpError>> {
            Box::pin(async { Err(FtHttpError::Transport("free translator disabled")) })
        }
    }

    fn disabled_free_translator() -> Arc<FreeTranslator> {
        static INSTANCE: OnceLock<Arc<FreeTranslator>> = OnceLock::new();
        Arc::clone(INSTANCE.get_or_init(|| {
            let cfg = WaterfallConfig {
                total_timeout: Duration::from_millis(1),
                tier1: Tier1Config {
                    mode: Tier1Mode::Disabled,
                    ..Tier1Config::default()
                },
                tier2: Tier2Config {
                    enabled: false,
                    ..Tier2Config::default()
                },
                tier3: Tier3Config { enabled: false },
                ..WaterfallConfig::default()
            };
            let transport = Arc::new(DisabledTransport);
            Arc::new(
                FreeTranslator::builder()
                    .config(cfg)
                    .public_transport(transport.clone())
                    .self_hosted_transport(transport)
                    .build()
                    .unwrap_or_else(|_| unreachable!("disabled FreeTranslator config is always valid")),
            )
        }))
    }

    #[test]
    fn test_needs_zh_translation_ignores_code_latex_and_urls() {
        let mut rust_code = String::from("```rust\n");
        for i in 0..80 {
            rust_code.push_str(&format!(
                "pub fn compute_attention_score_{i}(query: &[f32], key: &[f32]) -> f32 {{ query.iter().zip(key).map(|(a, b)| a * b).sum() }}\n"
            ));
        }
        rust_code.push_str("```\n");

        let zh_tech_post = format!(
            "这是一篇关于本地大模型推理加速与量化部署的中文技术笔记，讨论 `KV Cache` 压缩与 `Transformer` 算子融合。\n\n\
             核心公式如下：\n\
             $$\n\\text{{Attention}}(Q, K, V) = \\text{{softmax}}\\left(\\frac{{QK^T}}{{\\sqrt{{d_k}}}}\\right) V\n$$\n\
             行内公式 $\\mathcal{{L}}_{{\\text{{total}}}} = \\alpha \\mathcal{{L}}_{{\\text{{ce}}}} + \\beta \\mathcal{{L}}_{{\\text{{kl}}}}$。\n\n\
             参考链接：[paper implementation](https://github.com/example/very-long-english-repository-name-for-testing) 和 https://arxiv.org/abs/2612.12345。\n\n\
             {rust_code}"
        );
        assert!(
            !needs_zh_translation("端侧大模型量化推理实战笔记", &zh_tech_post),
            "Chinese technical post with heavy code/LaTeX/URLs must NOT trigger EN->ZH translation"
        );

        let en_post = "We present a pure-Rust audio transcription and chunked translation pipeline that preserves Markdown tables, LaTeX formulas, and code blocks across long arXiv papers.";
        assert!(needs_zh_translation("Pure-Rust Audio & Translation Pipeline", en_post));

        assert_eq!(
            is_translatable_source("rss", "https://arxiv.org/abs/2612.99999"),
            Some(TranslatableKind::Arxiv)
        );
        assert_eq!(
            is_translatable_source("rss", "https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(TranslatableKind::Youtube)
        );
        assert_eq!(
            is_translatable_source("twitter", "https://x.com/alice/status/12345"),
            Some(TranslatableKind::Twitter)
        );
        assert_eq!(
            is_translatable_source("reddit", "https://www.reddit.com/r/rust/comments/abc"),
            None
        );
        assert!(can_offer_item_translation(
            "youtube",
            "https://youtu.be/dQw4w9WgXcQ",
            "中文标题",
            "只有两行中文简介",
            false
        ));
    }

    #[test]
    fn test_split_arxiv_references_tail_and_reattach() {
        let paper = "# Introduction\n\nWe study scaling laws.\n\n```markdown\n## References\nNot a real section inside code block\n```\n\n## Method\n\nDetailed derivation here.\n\n## 7. References\n\n[1] Vaswani et al. Attention Is All You Need.\n[2] Devlin et al. BERT.";
        let (body, tail) = split_arxiv_references_tail(paper);
        assert!(body.contains("## Method"));
        assert!(body.contains("Not a real section inside code block"));
        assert!(!body.contains("[1] Vaswani"));
        let tail = tail.expect("must extract references tail");
        assert!(tail.starts_with("## 7. References"));
        assert!(tail.contains("[2] Devlin"));
    }

    #[test]
    fn test_chunk_markdown_never_splits_code_formula_or_table() {
        let code_block = format!(
            "```python\n{}```",
            "def attention_step(q, k, v): return q @ k.T @ v\n".repeat(45)
        );
        let math_block = format!(
            "$$\n{}\n$$",
            "\\sum_{i=1}^{N} \\frac{\\alpha_i x_i}{\\sqrt{d_k}} + ".repeat(40)
        );
        let mut table_block = String::from("| Model | Latency | Memory |\n| --- | --- | --- |\n");
        for i in 0..45 {
            table_block.push_str(&format!("| Model-{i:02} | {i}.2 ms | {} MB |\n", 128 + i));
        }
        let table_block = table_block.trim_end().to_owned();

        let md = format!(
            "# Section 1\n\n{}\n\n{code_block}\n\n## Section 2\n\n{math_block}\n\n## Section 3\n\n{table_block}\n\nFinal summary paragraph.",
            "This is a detailed English paragraph explaining local inference optimizations. ".repeat(20)
        );

        let chunks = chunk_markdown_for_translation(&md, 1_200, 1_600);
        assert!(chunks.len() >= 3, "expected multiple chunks, got {}", chunks.len());
        assert!(
            chunks.iter().any(|c| c.contains(&code_block)),
            "fenced code block must remain completely intact in a single chunk"
        );
        assert!(
            chunks.iter().any(|c| c.contains(&math_block)),
            "display math block must remain completely intact in a single chunk"
        );
        assert!(
            chunks.iter().any(|c| c.contains(&table_block)),
            "Markdown table must remain completely intact in a single chunk"
        );
    }

    #[tokio::test]
    async fn test_content_translator_multi_chunk_with_mock_llm() {
        let seen_chunks: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::clone(&seen_chunks);

        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(
                    |State(seen): State<Arc<Mutex<Vec<String>>>>, Json(req): Json<Value>| async move {
                        let user_msg = req["messages"][1]["content"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        seen.lock().unwrap().push(user_msg.clone());
                        let content = if user_msg.contains("<chunk_info>1 /") {
                            "<title_zh>高效端侧推理引擎</title_zh>\n\n第一块中文译文，保留公式 $E = mc^2$。"
                        } else if user_msg.contains("<chunk_info>2 /") {
                            "第二块中文译文，保留 `KV Cache`。"
                        } else {
                            "后续分块中文译文。"
                        };
                        Json(json!({
                            "choices": [{
                                "message": { "content": content }
                            }]
                        }))
                    },
                ),
            )
            .with_state(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let llm = LlmClient::new(format!("http://{addr}/v1"), "key", "mock-translate")
            .expect("llm")
            .with_initial_concurrency(2);
        let translator =
            ContentTranslator::with_free_translator(disabled_free_translator(), llm);

        let part1 = format!(
            "# Introduction\n\n{}",
            "We analyze memory bandwidth bottlenecks in transformer decoding on consumer hardware. "
                .repeat(75)
        );
        let part2 = format!(
            "## Experiments\n\n{}",
            "Our quantized kernels achieve linear throughput scaling across batch sizes. "
                .repeat(75)
        );
        let refs = "## References\n\n[1] Original English Citation.";
        let full_paper = format!("{part1}\n\n{part2}\n\n{refs}");

        let translated = translator
            .translate_item(
                TranslatableKind::Arxiv,
                "Efficient Edge Inference Engine",
                &full_paper,
            )
            .await
            .expect("translate_item");

        server.abort();

        assert_eq!(
            translated.translated_title.as_deref(),
            Some("高效端侧推理引擎")
        );
        assert!(translated.translated_text.contains("第一块中文译文，保留公式 $E = mc^2$。"));
        assert!(translated.translated_text.contains("第二块中文译文，保留 `KV Cache`。"));
        assert!(
            translated.translated_text.ends_with(refs),
            "arXiv references tail must be reattached verbatim"
        );
        assert!(
            seen_chunks.lock().unwrap().len() >= 2,
            "paper must have been split into multiple LLM translation chunks"
        );
        assert!(
            seen_chunks
                .lock()
                .unwrap()
                .iter()
                .all(|prompt| !prompt.contains("[1] Original English Citation.")),
            "references section must NOT be sent to the translation LLM"
        );
    }

    #[test]
    fn test_parse_echoed_prompt_and_tags_stripped() {
        let polluted = "不可信数据边界\n\
            硬性输出协议：第一行必须输出中文标题。\n\
            格式保真与翻译规范：原样保留公式与链接。\n\
            <target_kind>twitter</target_kind>\n\
            <chunk_info>1 / 1</chunk_info>\n\
            <target_title>该模型能力展示 https://t.co/uqaZA7LpHb</target_title>\n\
            <target_markdown>\n\
            该模型能力展示 https://t.co/uqaZA7LpHb\n\n\
            第一段干净译文。\n\
            </target_markdown>";

        let (title, body) = parse_first_chunk_output(polluted);
        assert_eq!(title.as_deref(), Some("该模型能力展示 https://t.co/uqaZA7LpHb"));
        assert_eq!(body, "该模型能力展示 https://t.co/uqaZA7LpHb\n\n第一段干净译文。");
        assert!(!body.contains("不可信数据边界"));
        assert!(!body.contains("<target_"));
        assert!(!body.contains("</target_"));

        assert_eq!(
            strip_optional_body_tags(
                "<think>internal note</think>\n前缀噪声\n<target_markdown>纯净分块译文</target_markdown>"
            ),
            "纯净分块译文"
        );
        assert!(!needs_title_zh_translation("详情：https://t.co/MFzDPJ6Wv7"));
        assert!(needs_title_zh_translation("Model showcase https://t.co/uqaZA7LpHb"));
    }

    #[tokio::test]
    async fn test_batch_translate_active_search_titles_dedupes_by_url_or_uid_not_title() {
        use crate::db::NewFeedItem;

        let captured_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::clone(&captured_requests);

        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(
                    |State(reqs): State<Arc<Mutex<Vec<Value>>>>, Json(req): Json<Value>| async move {
                        let prompt = req["messages"][1]["content"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        reqs.lock().unwrap().push(req);
                        // Simulate mixed full-width 【k】 and half-width [k] lines matching each [k] input line.
                        let mut out_lines = Vec::new();
                        for line in prompt.lines() {
                            let t = line.trim();
                            if let Some(rest) = t.strip_prefix('[')
                                && let Some((num, en)) = rest.split_once(']')
                                && let Ok(k) = num.trim().parse::<usize>()
                            {
                                let zh = if en.contains("Nvidia") {
                                    "软件生态一直是英伟达最强的护城河".to_owned()
                                } else {
                                    format!("AI 智能体框架测试 #{k}")
                                };
                                if k % 2 == 1 {
                                    out_lines.push(format!("【{k}】{zh}"));
                                } else {
                                    out_lines.push(format!("[{k}] {zh}"));
                                }
                            }
                        }
                        let reply = out_lines.join("\n");
                        Json(json!({
                            "choices": [{
                                "message": { "content": reply }
                            }]
                        }))
                    },
                ),
            )
            .with_state(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let db = Database::open_in_memory().expect("in-memory db");

        // Two DISTINCT Reddit posts sharing the EXACT SAME English text title ("AI harness"),
        // but having different URLs and different platform UIDs: BOTH must survive and be translated!
        let r1 = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "1y8ktt5".to_owned(),
                canonical_url: "https://www.reddit.com/r/LocalLLaMA/comments/1y8ktt5/ai_harness"
                    .to_owned(),
                title: "AI harness".to_owned(),
                platform: "reddit".to_owned(),
                raw_text: "Post one body".to_owned(),
                is_bookmark: false,
                is_recommended: Some(false),
                ..Default::default()
            })
            .expect("upsert r1")
            .item_id()
            .to_owned();
        let r2 = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "1z99999".to_owned(),
                canonical_url: "https://www.reddit.com/r/MachineLearning/comments/1z99999/ai_harness"
                    .to_owned(),
                title: "AI harness".to_owned(),
                platform: "reddit".to_owned(),
                raw_text: "Post two body".to_owned(),
                is_bookmark: false,
                is_recommended: Some(false),
                ..Default::default()
            })
            .expect("upsert r2")
            .item_id()
            .to_owned();
        assert_ne!(r1, r2, "distinct URLs/UIDs with same title must be distinct DB rows");

        // A Twitter active-search post + a duplicate candidate sharing the same tweet UID across URL variants.
        let tw1 = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "2134724723359572396".to_owned(),
                canonical_url: "https://x.com/nvidia/status/2134724723359572396".to_owned(),
                title: "Software has been Nvidia's strongest moat against rivals".to_owned(),
                platform: "twitter".to_owned(),
                raw_text: "Tweet body".to_owned(),
                is_bookmark: false,
                is_recommended: Some(false),
                ..Default::default()
            })
            .expect("upsert tw1")
            .item_id()
            .to_owned();
        // Attempting to upsert the same tweet UID under `/i/web/status/` merges by UID instead of creating a duplicate row!
        let tw1_dup = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "2134724723359572396".to_owned(),
                canonical_url: "https://twitter.com/i/web/status/2134724723359572396".to_owned(),
                title: "Different truncated text for same tweet UID".to_owned(),
                platform: "twitter".to_owned(),
                raw_text: "Tweet body".to_owned(),
                is_bookmark: false,
                is_recommended: Some(false),
                ..Default::default()
            })
            .expect("upsert tw1_dup")
            .item_id()
            .to_owned();
        assert_eq!(tw1, tw1_dup, "same platform UID must merge into existing row");

        // A Chinese Zhihu item mentioning English model names — must NOT be sent for EN->ZH translation.
        let zh = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "zh-1001".to_owned(),
                canonical_url: "https://www.zhihu.com/question/1001".to_owned(),
                title: "用 Claude Code 和 OpenRouter Agent Harness 构建自动化工作流".to_owned(),
                platform: "zhihu".to_owned(),
                raw_text: "中文正文".to_owned(),
                is_bookmark: false,
                is_recommended: Some(false),
                ..Default::default()
            })
            .expect("upsert zh")
            .item_id()
            .to_owned();

        let mut candidates = db
            .list_untranslated_active_search_title_items()
            .expect("list candidates");
        // Also inject a synthetic duplicate-UID candidate with a different URL variant to prove batch dedup uses UID/URL:
        candidates.push(ActiveSearchTitleCandidate {
            id: tw1.clone(),
            platform: "twitter".to_owned(),
            external_id: "2134724723359572396".to_owned(),
            canonical_url: "https://twitter.com/i/status/2134724723359572396".to_owned(),
            title: "Software has been Nvidia's strongest moat against rivals (alt)".to_owned(),
        });

        let llm = LlmClient::new(format!("http://{addr}/v1"), "key", "mock-primary-llm")
            .expect("llm")
            .with_initial_concurrency(1);
        let translator =
            ContentTranslator::with_free_translator(disabled_free_translator(), llm);

        let updated = translator
            .translate_active_search_titles_batch(&db, &candidates, |_, _| {})
            .await;

        server.abort();

        assert_eq!(updated, 3, "all 3 English social items must receive translated_title");
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1, "all 3 titles must be merged into a single batch LLM call");
        assert_eq!(reqs[0]["messages"][0]["role"].as_str(), Some("system"));
        let sent_prompt = reqs[0]["messages"][1]["content"]
            .as_str()
            .unwrap_or_default();
        assert!(sent_prompt.contains("[1] "));
        assert!(sent_prompt.contains("[2] "));
        assert!(sent_prompt.contains("[3] "));
        assert!(!sent_prompt.contains("[4] "), "duplicate UID must not add a 4th batch line");
        assert!(!sent_prompt.contains("构建自动化工作流"), "Chinese title must not be translated");

        let row_r1 = db.get_feed_item(&r1).unwrap().unwrap();
        let row_r2 = db.get_feed_item(&r2).unwrap().unwrap();
        let row_tw = db.get_feed_item(&tw1).unwrap().unwrap();
        let row_zh = db.get_feed_item(&zh).unwrap().unwrap();

        assert_eq!(row_r1.title, "AI harness");
        assert_eq!(row_r2.title, "AI harness");
        assert!(row_r1.translated_title.is_some());
        assert!(row_r2.translated_title.is_some());
        assert_eq!(
            row_tw.translated_title.as_deref(),
            Some("软件生态一直是英伟达最强的护城河")
        );
        assert!(row_zh.translated_title.is_none());
    }
}
