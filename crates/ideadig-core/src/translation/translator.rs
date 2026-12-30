//! Translation orchestration across `FreeTranslator` and primary-only `LlmClient` fallback.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use free_translate::{
    BatchMode, CancellationToken, FreeTranslator, LangCode, Priority, TranslateBatchRequest,
    TranslateError, TranslateRequest,
};
use tokio::task::JoinSet;
use tracing::warn;

use super::markdown_chunker::{chunk_markdown_for_translation, split_arxiv_references_tail};
use super::script_detect::needs_title_zh_translation;
use super::template_mask::{
    TemplateSegment, TranslationSlot, assemble_chunk_template, decompose_chunk_template,
};
use super::title_batch::{
    TitleBatchGroup, TitleBatchGroupRef, clean_slot_translated_title, clean_translated_title_line,
    format_numbered_title_batch, normalize_single_line_title, parse_batch_translated_titles,
    parse_first_chunk_output, strip_optional_body_tags,
};
use super::{
    FREE_BATCH_MAX_SLOTS, FREE_TRANSLATE_PROBE_TIMEOUT, LONG_DOC_TRUNCATION_NOTICE,
    MAX_AUTO_TRANSLATE_CHARS, MAX_CHUNK_RETRIES, MAX_TRANSLATE_CHUNK_CHARS, QueueItemOutcome,
    TARGET_TRANSLATE_CHUNK_CHARS, TITLE_TRANSLATE_BATCH_SIZE, TranslatableKind,
    is_translatable_source,
};
use crate::db::{ActiveSearchTitleCandidate, Database, FeedItemRow};
use crate::dedupe::canonicalize_url;
use crate::error::{CoreError, Result};
use crate::llm::{ChatMessage, ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::prompts::{p19_translate_en_zh_system, p19_translate_en_zh_user};
use crate::translation_queue::QUEUE_TITLE_BATCH_MAX;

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
            BatchMode::Standard,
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
        batch_mode: BatchMode,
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
                batch_mode: batch_mode.clone(),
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

    /// Translates a single queue item's body (and title when missing) using `Priority::Batch`.
    /// Checks `cancel.is_cancelled()` after translation and before any DB write so cancelled runs
    /// never persist stale output; missing rows or concurrently mutated `raw_text` return `Skipped`.
    pub async fn translate_queue_body(
        &self,
        db: &Database,
        row: &FeedItemRow,
        cancel: CancellationToken,
    ) -> QueueItemOutcome {
        if cancel.is_cancelled() {
            return QueueItemOutcome::Cancelled;
        }
        let kind = is_translatable_source(&row.platform, &row.canonical_url)
            .unwrap_or(TranslatableKind::General);
        let has_translated_title = row
            .translated_title
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty());
        let batch_mode = if row.is_bookmark {
            BatchMode::StrictPrivacy
        } else {
            BatchMode::Standard
        };
        let res = self
            .translate_item_internal(
                kind,
                &row.title,
                &row.raw_text,
                Some(MAX_AUTO_TRANSLATE_CHARS),
                has_translated_title,
                Priority::Batch,
                batch_mode,
                Some(cancel.clone()),
            )
            .await;
        if cancel.is_cancelled() {
            return QueueItemOutcome::Cancelled;
        }
        match res {
            Ok(translated) => {
                if !translated.translated_text.trim().is_empty() {
                    match db.update_feed_item_translation_if_empty_with_cancel(
                        &row.id,
                        &row.raw_text,
                        translated.translated_title.as_deref(),
                        &translated.translated_text,
                        &cancel,
                    ) {
                        Ok(crate::db::QueueDbWrite::Written) => QueueItemOutcome::Translated,
                        Ok(crate::db::QueueDbWrite::Skipped) => QueueItemOutcome::Skipped,
                        Ok(crate::db::QueueDbWrite::Cancelled) => QueueItemOutcome::Cancelled,
                        Err(err) => QueueItemOutcome::Failed(err.to_string()),
                    }
                } else if let Some(zh_title) = translated
                    .translated_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    match db.update_feed_item_translated_title_with_cancel(
                        &row.id,
                        zh_title,
                        &cancel,
                    ) {
                        Ok(crate::db::QueueDbWrite::Written) => QueueItemOutcome::Translated,
                        Ok(crate::db::QueueDbWrite::Skipped) => QueueItemOutcome::Skipped,
                        Ok(crate::db::QueueDbWrite::Cancelled) => QueueItemOutcome::Cancelled,
                        Err(err) => QueueItemOutcome::Failed(err.to_string()),
                    }
                } else {
                    QueueItemOutcome::Skipped
                }
            }
            Err(err) => QueueItemOutcome::Failed(err.to_string()),
        }
    }

    /// Batch-translates title-only queue rows (at most `QUEUE_TITLE_BATCH_MAX` slots per request)
    /// using `Priority::Batch`. Checks `cancel.is_cancelled()` inside each DB write lock and
    /// persists each translated title individually without stripping legitimate numeric prefixes.
    pub async fn translate_queue_titles(
        &self,
        db: &Database,
        rows: &[FeedItemRow],
        cancel: CancellationToken,
    ) -> Vec<(String, QueueItemOutcome)> {
        if rows.is_empty() {
            return Vec::new();
        }
        let mut outcomes = Vec::with_capacity(rows.len());
        for chunk in rows.chunks(QUEUE_TITLE_BATCH_MAX) {
            if cancel.is_cancelled() {
                outcomes.extend(
                    rows[outcomes.len()..]
                        .iter()
                        .map(|r| (r.id.clone(), QueueItemOutcome::Cancelled)),
                );
                return outcomes;
            }
            let texts: Vec<String> = chunk
                .iter()
                .map(|row| normalize_single_line_title(&row.title))
                .collect();
            let batch_mode = if chunk.iter().any(|r| r.is_bookmark) {
                BatchMode::StrictPrivacy
            } else {
                BatchMode::Standard
            };
            let req = TranslateBatchRequest {
                texts,
                source_lang: LangCode::Auto,
                target_lang: LangCode::ZhHans,
                priority: Priority::Batch,
                batch_mode,
                timeout: None,
                accept_unchanged: false,
                cancel: Some(cancel.clone()),
            };
            let batch_res = self.free_translator.translate_batch_slots(req).await;
            if cancel.is_cancelled() {
                outcomes.extend(
                    rows[outcomes.len()..]
                        .iter()
                        .map(|r| (r.id.clone(), QueueItemOutcome::Cancelled)),
                );
                return outcomes;
            }
            match batch_res {
                Ok(outcome) => {
                    let mut slots = outcome.slots.into_iter();
                    for row in chunk {
                        if cancel.is_cancelled() {
                            outcomes.extend(
                                rows[outcomes.len()..]
                                    .iter()
                                    .map(|r| (r.id.clone(), QueueItemOutcome::Cancelled)),
                            );
                            return outcomes;
                        }
                        let item_outcome = match slots.next() {
                            Some(Ok(raw)) => {
                                let clean = clean_slot_translated_title(&raw);
                                if clean.is_empty() {
                                    QueueItemOutcome::Failed("empty translated title".to_owned())
                                } else {
                                    match db.update_feed_item_translated_title_with_cancel(
                                        &row.id,
                                        &clean,
                                        &cancel,
                                    ) {
                                        Ok(crate::db::QueueDbWrite::Written) => {
                                            QueueItemOutcome::Translated
                                        }
                                        Ok(crate::db::QueueDbWrite::Skipped) => {
                                            QueueItemOutcome::Skipped
                                        }
                                        Ok(crate::db::QueueDbWrite::Cancelled) => {
                                            outcomes.extend(
                                                rows[outcomes.len()..]
                                                    .iter()
                                                    .map(|r| {
                                                        (r.id.clone(), QueueItemOutcome::Cancelled)
                                                    }),
                                            );
                                            return outcomes;
                                        }
                                        Err(err) => QueueItemOutcome::Failed(err.to_string()),
                                    }
                                }
                            }
                            Some(Err(err)) => QueueItemOutcome::Failed(err.to_string()),
                            None => {
                                QueueItemOutcome::Failed("missing translation slot".to_owned())
                            }
                        };
                        outcomes.push((row.id.clone(), item_outcome));
                    }
                }
                Err(TranslateError::Cancelled) => {
                    outcomes.extend(
                        rows[outcomes.len()..]
                            .iter()
                            .map(|r| (r.id.clone(), QueueItemOutcome::Cancelled)),
                    );
                    return outcomes;
                }
                Err(err) => {
                    let msg = err.to_string();
                    for row in chunk {
                        outcomes.push((row.id.clone(), QueueItemOutcome::Failed(msg.clone())));
                    }
                }
            }
        }
        outcomes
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

