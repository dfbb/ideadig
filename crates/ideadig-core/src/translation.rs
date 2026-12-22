//! Fidelity-preserving EN->ZH Markdown translation engine for Twitter, YouTube, and arXiv
//! (`P19: content_translate_en_zh`), sharing `LlmConcurrencyLimiter::global()`.

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;

use ideadig_connectors::{is_arxiv_url, is_youtube_url};
use regex::Regex;
use tokio::task::JoinSet;
use tracing::warn;
use url::Url;

use crate::db::{ActiveSearchTitleCandidate, Database, FeedItemRow};
use crate::dedupe::canonicalize_url;
use crate::error::{CoreError, Result};
use crate::llm::{ChatMessage, ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::prompts::{
    is_dedicated_mt_model, p19_hy_mt_translate_en_zh_user, p19_translate_en_zh_system,
    p19_translate_en_zh_user, p20_batch_titles_translate_en_zh_system,
    p20_batch_titles_translate_en_zh_user, p20_hy_mt_batch_titles_translate_en_zh_user,
};

pub const TARGET_TRANSLATE_CHUNK_CHARS: usize = 5_000;
pub const MAX_TRANSLATE_CHUNK_CHARS: usize = 6_800;
pub const MAX_AUTO_TRANSLATE_CHARS: usize = 120_000;
pub const TITLE_TRANSLATE_BATCH_SIZE: usize = 25;
const MAX_CHUNK_RETRIES: usize = 2;
const MAX_CONCURRENT_BATCH_ITEMS: usize = 4;

const LONG_DOC_TRUNCATION_NOTICE: &str = "> *注：原文篇幅超长，以上为核心正文译文；其余部分可切换顶栏「英文原文」或点击「阅读原文」查看。*";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslatableKind {
    Twitter,
    Youtube,
    Arxiv,
}

impl TranslatableKind {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Twitter => "twitter",
            Self::Youtube => "youtube",
            Self::Arxiv => "arxiv",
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

/// Returns `true` when the prose (after stripping code blocks, inline code, LaTeX, links, and URLs)
/// is predominantly English (`latin >= 20 && cjk * 4 < latin`).
pub fn needs_zh_translation(title: &str, text: &str) -> bool {
    let mut combined = String::with_capacity(title.len() + text.len() + 1);
    combined.push_str(title);
    combined.push('\n');
    combined.push_str(text);

    let without_fences = strip_fenced_code_blocks(&combined);

    static RE_BLOCK_MATH: OnceLock<Regex> = OnceLock::new();
    static RE_INLINE_CODE: OnceLock<Regex> = OnceLock::new();
    static RE_INLINE_MATH: OnceLock<Regex> = OnceLock::new();
    static RE_MD_LINK_URL: OnceLock<Regex> = OnceLock::new();
    static RE_BARE_URL: OnceLock<Regex> = OnceLock::new();

    let re_block_math =
        RE_BLOCK_MATH.get_or_init(|| Regex::new(r"(?s)\$\$.*?\$\$").expect("block math regex"));
    let re_inline_code =
        RE_INLINE_CODE.get_or_init(|| Regex::new(r"`[^`\n]*`").expect("inline code regex"));
    let re_inline_math =
        RE_INLINE_MATH.get_or_init(|| Regex::new(r"\$[^$\n]+\$").expect("inline math regex"));
    let re_md_link_url =
        RE_MD_LINK_URL.get_or_init(|| Regex::new(r"\]\([^\)\n]*\)").expect("md link regex"));
    let re_bare_url =
        RE_BARE_URL.get_or_init(|| Regex::new(r"https?://\S+").expect("bare url regex"));

    let cleaned = re_block_math.replace_all(&without_fences, " ");
    let cleaned = re_inline_code.replace_all(&cleaned, " ");
    let cleaned = re_inline_math.replace_all(&cleaned, " ");
    let cleaned = re_md_link_url.replace_all(&cleaned, "]");
    let cleaned = re_bare_url.replace_all(&cleaned, " ");

    let mut latin = 0usize;
    let mut cjk = 0usize;
    for ch in cleaned.chars() {
        if ch.is_ascii_alphabetic() {
            latin += 1;
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            cjk += 1;
        }
    }

    latin >= 20 && cjk * 4 < latin
}

/// Determines whether the reader UI should offer on-demand translation (or transcribe + translate
/// for unhydrated YouTube videos).
pub fn can_offer_item_translation(
    platform: &str,
    canonical_url: &str,
    title: &str,
    raw_text: &str,
    full_text_fetched: bool,
) -> bool {
    match is_translatable_source(platform, canonical_url) {
        Some(TranslatableKind::Youtube) => {
            !full_text_fetched || needs_zh_translation(title, raw_text)
        }
        Some(_) => needs_zh_translation(title, raw_text),
        None => false,
    }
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
    llm: LlmClient,
}

impl ContentTranslator {
    pub fn new(llm: LlmClient) -> Self {
        Self { llm }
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
        self.translate_item_internal(kind, title, markdown, max_chars, false)
            .await
    }

    async fn translate_item_internal(
        &self,
        kind: TranslatableKind,
        title: &str,
        markdown: &str,
        max_chars: Option<usize>,
        has_existing_translated_title: bool,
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
        let kind_label = kind.as_label();
        let system_prompt = p19_translate_en_zh_system();
        let skip_empty_for_mt = is_dedicated_mt_model(self.llm.model());
        let first_chunk_used_mt = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

        let mut pending: VecDeque<(usize, usize)> = VecDeque::new();
        let mut results: Vec<Option<String>> = vec![None; total_chunks];
        for (idx, chunk) in chunks.iter().enumerate() {
            if skip_empty_for_mt && chunk.trim().is_empty() {
                if idx == 0 {
                    first_chunk_used_mt.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                results[idx] = Some(String::new());
            } else {
                pending.push_back((idx, 0usize));
            }
        }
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
                            results[idx] = Some(output);
                        }
                        Err(err) => {
                            let retryable = matches!(err, CoreError::Http(_) | CoreError::Llm(_));
                            let backoff = self.llm.backoff_concurrency_from(permit.acquired_limit());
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
                                            "P19 chunk translation failed; stepping down concurrency and retrying"
                                        );
                                    }
                                    ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                        warn!(
                                            chunk = idx + 1,
                                            total_chunks,
                                            observed_concurrency = prev,
                                            current_concurrency = current,
                                            error = %err,
                                            "P19 chunk translation failed after concurrency step-down; retrying"
                                        );
                                    }
                                    ConcurrencyBackoff::AtMinimum => {
                                        warn!(
                                            chunk = idx + 1,
                                            total_chunks,
                                            retry = retries + 1,
                                            error = %err,
                                            "P19 chunk translation failed at min concurrency; retrying"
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

                permit = self.llm.acquire_concurrency_permit(), if !pending.is_empty() => {
                    let Some((idx, retries)) = pending.pop_front() else {
                        drop(permit);
                        continue;
                    };
                    let llm = self.llm.clone();
                    let title_owned = title.to_owned();
                    let chunk_text = chunks[idx].clone();
                    let first_mt_flag = std::sync::Arc::clone(&first_chunk_used_mt);
                    let prio = crate::llm::current_llm_priority();
                    set.spawn(crate::llm::with_llm_priority(prio, async move {
                        let (permit, res) = LlmClient::run_with_permit(
                            permit,
                            llm.chat_messages_for_model(|active_model| {
                                let is_mt = is_dedicated_mt_model(active_model);
                                if idx == 0 {
                                    first_mt_flag
                                        .store(is_mt, std::sync::atomic::Ordering::Relaxed);
                                }
                                if is_mt {
                                    vec![ChatMessage::user(p19_hy_mt_translate_en_zh_user(
                                        &chunk_text,
                                    ))]
                                } else {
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
                                }
                            }),
                        )
                        .await;
                        (idx, retries, permit, res)
                    }));
                }
            }
        }

        let mut translated_title: Option<String> = None;
        let mut translated_parts: Vec<String> = Vec::with_capacity(total_chunks);
        for (idx, maybe_raw) in results.into_iter().enumerate() {
            let raw = maybe_raw.unwrap_or_default();
            if idx == 0 {
                let (t_zh, body_zh) = parse_first_chunk_output(&raw);
                translated_title = t_zh;
                if !body_zh.is_empty() {
                    translated_parts.push(body_zh);
                }
            } else {
                let body_zh = strip_optional_body_tags(raw.trim());
                if !body_zh.is_empty() {
                    translated_parts.push(body_zh);
                }
            }
        }

        if translated_title.is_none()
            && !has_existing_translated_title
            && needs_title_zh_translation(title)
            && (first_chunk_used_mt.load(std::sync::atomic::Ordering::Relaxed)
                || is_dedicated_mt_model(self.llm.model()))
        {
            translated_title = self.translate_single_title(title).await;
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

    async fn translate_single_title(&self, title: &str) -> Option<String> {
        let title_owned = normalize_single_line_title(title);
        if title_owned.is_empty() {
            return None;
        }
        let permit = self.llm.acquire_concurrency_permit().await;
        let (_permit, res) = LlmClient::run_with_permit(
            permit,
            self.llm.chat_messages_for_model(|active_model| {
                if is_dedicated_mt_model(active_model) {
                    vec![ChatMessage::user(p19_hy_mt_translate_en_zh_user(
                        &title_owned,
                    ))]
                } else {
                    vec![
                        ChatMessage::system(
                            "将以下英文标题翻译为简洁准确的中文标题，保留 URL 和专有名词，只输出单行译题。",
                        ),
                        ChatMessage::user(title_owned.clone()),
                    ]
                }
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

    /// Merges English active-search social media titles into numbered batches (`P20`) and
    /// translates them into Chinese (`feed_items.translated_title`).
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
        #[derive(Clone)]
        struct TitleBatchGroup {
            ids: Vec<String>,
            single_line_title: String,
        }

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
        let total_chunks = chunks.len();

        let mut pending: VecDeque<(usize, usize)> = (0..total_chunks).map(|i| (i, 0usize)).collect();
        let mut set: JoinSet<(usize, usize, LlmConcurrencyPermit, Result<String>)> = JoinSet::new();
        let mut done_groups = 0usize;
        let mut updated_rows = 0usize;
        let system_prompt = p20_batch_titles_translate_en_zh_system();

        while !pending.is_empty() || !set.is_empty() {
            tokio::select! {
                biased;

                Some(joined) = set.join_next(), if !set.is_empty() => {
                    let Ok((chunk_idx, retries, permit, res)) = joined else {
                        continue;
                    };
                    match res {
                        Ok(raw_output) => {
                            drop(permit);
                            let chunk = &chunks[chunk_idx];
                            let mut parsed = parse_batch_translated_titles(&raw_output, chunk.len());
                            if chunk.len() > 1 && parsed.len() < chunk.len() {
                                for (pos, grp) in chunk.iter().enumerate() {
                                    if !parsed.contains_key(&pos)
                                        && let Some(single_zh) =
                                            self.translate_single_title(&grp.single_line_title).await
                                    {
                                        parsed.insert(pos, single_zh);
                                    }
                                }
                            } else if chunk.len() == 1 && parsed.is_empty() {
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

                            let mut db_updates: Vec<(String, String)> = Vec::new();
                            for (pos, zh_title) in parsed {
                                if let Some(grp) = chunk.get(pos) {
                                    for item_id in &grp.ids {
                                        db_updates.push((item_id.clone(), zh_title.clone()));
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
                        Err(err) => {
                            let retryable = matches!(err, CoreError::Http(_) | CoreError::Llm(_));
                            let _ = self.llm.backoff_concurrency_from(permit.acquired_limit());
                            drop(permit);
                            if retryable && retries < MAX_CHUNK_RETRIES {
                                warn!(
                                    chunk = chunk_idx + 1,
                                    total_chunks,
                                    retry = retries + 1,
                                    error = %err,
                                    "P20 batch title translation failed; retrying"
                                );
                                pending.push_front((chunk_idx, retries + 1));
                            } else {
                                warn!(
                                    chunk = chunk_idx + 1,
                                    total_chunks,
                                    error = %err,
                                    "P20 batch title translation skipped after retries"
                                );
                                done_groups += chunks[chunk_idx].len();
                                progress_cb(done_groups, total_groups);
                            }
                        }
                    }
                }

                permit = self.llm.acquire_concurrency_permit(), if !pending.is_empty() && set.len() < MAX_CONCURRENT_BATCH_ITEMS => {
                    let Some((chunk_idx, retries)) = pending.pop_front() else {
                        drop(permit);
                        continue;
                    };
                    let llm = self.llm.clone();
                    let numbered_input = format_numbered_title_batch(
                        chunks[chunk_idx]
                            .iter()
                            .map(|g| g.single_line_title.as_str()),
                    );
                    let prio = crate::llm::current_llm_priority();
                    set.spawn(crate::llm::with_llm_priority(prio, async move {
                        let (permit, res) = LlmClient::run_with_permit(
                            permit,
                            llm.chat_messages_for_model(|active_model| {
                                if is_dedicated_mt_model(active_model) {
                                    vec![ChatMessage::user(
                                        p20_hy_mt_batch_titles_translate_en_zh_user(&numbered_input),
                                    )]
                                } else {
                                    vec![
                                        ChatMessage::system(system_prompt),
                                        ChatMessage::user(p20_batch_titles_translate_en_zh_user(
                                            &numbered_input,
                                        )),
                                    ]
                                }
                            }),
                        )
                        .await;
                        (chunk_idx, retries, permit, res)
                    }));
                }
            }
        }

        updated_rows
    }
}

// ---------------------------------------------------------------------------
// Internal Markdown & tag helpers
// ---------------------------------------------------------------------------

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

/// Returns `true` when a headline (after stripping Markdown link targets and bare URLs) is
/// predominantly English (`latin >= 4 && cjk * 4 < latin`) and should be translated into Chinese.
pub fn needs_title_zh_translation(title: &str) -> bool {
    static RE_MD_LINK_URL: OnceLock<Regex> = OnceLock::new();
    static RE_BARE_URL: OnceLock<Regex> = OnceLock::new();
    let re_md_link_url =
        RE_MD_LINK_URL.get_or_init(|| Regex::new(r"\]\([^\)\n]*\)").expect("md link regex"));
    let re_bare_url =
        RE_BARE_URL.get_or_init(|| Regex::new(r"https?://\S+").expect("bare url regex"));
    let cleaned = re_md_link_url.replace_all(title, "]");
    let cleaned = re_bare_url.replace_all(&cleaned, " ");
    let mut latin = 0usize;
    let mut cjk = 0usize;
    for ch in cleaned.chars() {
        if ch.is_ascii_alphabetic() {
            latin += 1;
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            cjk += 1;
        }
    }
    latin >= 4 && cjk * 4 < latin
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
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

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
        let translator = ContentTranslator::new(llm);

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
    fn test_parse_hy_mt_echoed_prompt_and_tags_stripped() {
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
    async fn test_content_translator_hy_mt_sends_single_user_message_without_system_or_xml() {
        let captured_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::clone(&captured_requests);

        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(
                    |State(reqs): State<Arc<Mutex<Vec<Value>>>>, Json(req): Json<Value>| async move {
                        let content = req["messages"][0]["content"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        reqs.lock().unwrap().push(req);
                        let reply = if content.contains("We benchmark") {
                            "我们在消费级硬件上测试了端侧模型推理速度。"
                        } else {
                            "端侧推理速度基准测试"
                        };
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

        let llm = LlmClient::new(
            format!("http://{addr}/v1"),
            "key",
            "tencent/Hunyuan-MT-7B",
        )
        .expect("llm")
        .with_initial_concurrency(1);
        let translator = ContentTranslator::new(llm);

        let translated = translator
            .translate_item(
                TranslatableKind::Twitter,
                "Edge Inference Benchmark",
                "We benchmark edge model inference speed on consumer hardware.",
            )
            .await
            .expect("translate_item");

        server.abort();

        assert_eq!(
            translated.translated_title.as_deref(),
            Some("端侧推理速度基准测试")
        );
        assert_eq!(
            translated.translated_text,
            "我们在消费级硬件上测试了端侧模型推理速度。"
        );

        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 2, "expected one body request and one title request");
        for req in reqs.iter() {
            let msgs = req["messages"].as_array().expect("messages array");
            assert_eq!(msgs.len(), 1, "HY-MT must only send a single user message");
            assert_eq!(msgs[0]["role"].as_str(), Some("user"));
            let text = msgs[0]["content"].as_str().unwrap_or_default();
            assert!(
                text.contains("将以下文本翻译为中文，注意只需要输出翻译后的结果，不要额外解释："),
                "expected official Hunyuan-MT user prompt template"
            );
            assert!(!text.contains("<source_markdown>"));
            assert!(!text.contains("<source_kind>"));
            assert!(!text.contains("<source_title>"));
            assert!(!text.contains("<chunk_info>"));
            assert!(!text.contains("不可信数据边界"));
        }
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
                        let prompt = req["messages"][0]["content"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        reqs.lock().unwrap().push(req);
                        // Simulate HY-MT returning mixed full-width 【k】 and half-width [k] lines matching each [k] input line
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

        let llm = LlmClient::new(
            format!("http://{addr}/v1"),
            "key",
            "tencent/Hunyuan-MT-7B",
        )
        .expect("llm")
        .with_initial_concurrency(1);
        let translator = ContentTranslator::new(llm);

        let updated = translator
            .translate_active_search_titles_batch(&db, &candidates, |_, _| {})
            .await;

        server.abort();

        assert_eq!(updated, 3, "all 3 English social items must receive translated_title");
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1, "all 3 titles must be merged into a single batch LLM call");
        let sent_prompt = reqs[0]["messages"][0]["content"]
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
