use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use free_llm::{ChatMessage, ChatRequest, FreeLlmClient, FreeLlmError, LlmTaskProfile, ProviderId};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::ports::SharedClock;
use crate::text::{
    ChunkUnit, contains_frterm_token, decode_compact_batch, decode_sentinel_batch,
    encode_compact_batch, encode_sentinel_batch, measure_len, verify_placeholder_multiset,
};
use crate::types::{FailureCategory, LangCode};

pub const COMPACT_BATCH_MAX_SEGMENTS: usize = 16;
pub const COMPACT_BATCH_MAX_CODEPOINTS: usize = 3_000;
pub const COMPACT_BATCH_CIRCUIT_MS: u64 = 5 * 60_000;
pub const MAX_COMPACT_CIRCUIT_ENTRIES: usize = 64;

#[derive(Debug, Clone)]
pub struct Tier3BatchSuccess {
    pub texts: Vec<String>,
    pub provider_id: ProviderId,
    pub elapsed: Duration,
}

#[derive(Debug, Clone)]
pub struct Tier3ScalarSuccess {
    pub text: String,
    pub provider_id: ProviderId,
    pub elapsed: Duration,
}

#[derive(Debug, Clone)]
pub struct Tier3Error {
    pub provider_id: ProviderId,
    pub category: FailureCategory,
    pub status: Option<u16>,
    pub retry_after: Option<Duration>,
    pub reason: &'static str,
    pub summary: String,
    pub all_request_errors: bool,
    pub cancelled: bool,
    pub structural: bool,
}

/// Tier 3 adapter delegating public-content translation directly to the shared
/// `Arc<free_llm::FreeLlmClient>`, using `compactBatch` JSON with a 5-minute
/// scoped circuit breaker falling back to FNV-1a base36 sentinel slots.
#[derive(Clone)]
pub struct Tier3LlmAdapter {
    client: Option<Arc<FreeLlmClient>>,
    clock: SharedClock,
    /// Ordered oldest -> newest `(scope, until_ms)` entries, capped at 64.
    compact_circuit: Arc<Mutex<Vec<(String, u64)>>>,
}

impl Tier3LlmAdapter {
    pub fn new(client: Option<Arc<FreeLlmClient>>, clock: SharedClock) -> Self {
        Self {
            client,
            clock,
            compact_circuit: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn client(&self) -> Option<&Arc<FreeLlmClient>> {
        self.client.as_ref()
    }

    pub fn is_available(&self) -> bool {
        self.client.as_ref().is_some_and(|c| c.is_enabled())
    }

    pub fn reset_circuits(&self) {
        self.compact_circuit.lock().clear();
    }

    fn is_compact_circuit_open(&self, scope: &str, now_ms: u64) -> bool {
        let mut entries = self.compact_circuit.lock();
        entries.retain(|(_, until)| *until > now_ms);
        entries
            .iter()
            .any(|(s, until)| s == scope && *until > now_ms)
    }

    fn trip_compact_circuit(&self, scope: &str, now_ms: u64) {
        let until_ms = now_ms.saturating_add(COMPACT_BATCH_CIRCUIT_MS);
        let mut entries = self.compact_circuit.lock();
        entries.retain(|(s, until)| s != scope && *until > now_ms);
        entries.push((scope.to_string(), until_ms));
        while entries.len() > MAX_COMPACT_CIRCUIT_ENTRIES {
            entries.remove(0);
        }
    }

    pub async fn translate_scalar(
        &self,
        text: &str,
        source_lang: &LangCode,
        target_lang: &LangCode,
        timeout: Duration,
        cancel: Option<CancellationToken>,
        allow_unvetted: bool,
    ) -> Result<Tier3ScalarSuccess, Tier3Error> {
        let Some(client) = self.client.as_ref() else {
            return Err(unavailable_error(
                "tier3_unconfigured",
                "free_llm not attached",
            ));
        };
        if !client.is_enabled() {
            return Err(unavailable_error("tier3_disabled", "free_llm disabled"));
        }
        if timeout.is_zero() {
            return Err(unavailable_error("tier3_llm", "budget exhausted"));
        }
        let started = Instant::now();
        let prompt = build_scalar_prompt(text, source_lang, target_lang);
        let codepoints = measure_len(text, ChunkUnit::Codepoints);
        let profile = if allow_unvetted {
            LlmTaskProfile::ShortScalar { codepoints }
        } else {
            LlmTaskProfile::LongGeneral {
                needs_json: false,
                estimated_input_chars: codepoints,
                allow_unvetted_discovered: false,
            }
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user(prompt)],
            profile,
            max_tokens: None,
            temperature: Some(0.0),
            tools: None,
            timeout: Some(timeout),
            cancel,
        };
        let resp = client.chat(req).await.map_err(map_llm_error)?;
        Ok(Tier3ScalarSuccess {
            text: resp.content.trim().to_string(),
            provider_id: resp.provider_id,
            elapsed: started.elapsed().max(resp.elapsed),
        })
    }

    pub async fn translate_batch(
        &self,
        texts: &[String],
        source_lang: &LangCode,
        target_lang: &LangCode,
        timeout: Duration,
        cancel: Option<CancellationToken>,
        allow_unvetted: bool,
    ) -> Result<Tier3BatchSuccess, Tier3Error> {
        let Some(client) = self.client.as_ref() else {
            return Err(unavailable_error(
                "tier3_unconfigured",
                "free_llm not attached",
            ));
        };
        if !client.is_enabled() {
            return Err(unavailable_error("tier3_disabled", "free_llm disabled"));
        }
        if texts.is_empty() {
            return Err(Tier3Error {
                provider_id: Cow::Borrowed("tier3_llm"),
                category: FailureCategory::Request,
                status: None,
                retry_after: None,
                reason: "empty batch",
                summary: "tier3:empty".to_string(),
                all_request_errors: true,
                cancelled: false,
                structural: false,
            });
        }
        if texts.len() == 1 {
            let res = self
                .translate_scalar(
                    &texts[0],
                    source_lang,
                    target_lang,
                    timeout,
                    cancel,
                    allow_unvetted,
                )
                .await?;
            return Ok(Tier3BatchSuccess {
                texts: vec![res.text],
                provider_id: res.provider_id,
                elapsed: res.elapsed,
            });
        }

        let started = Instant::now();
        let deadline = started + timeout;
        let scope = format!(
            "{}:{}",
            source_lang.canonical_tag(),
            target_lang.canonical_tag()
        );
        let chunks = partition_batch(texts);
        let mut results = Vec::with_capacity(texts.len());
        let mut last_provider: ProviderId = Cow::Borrowed("tier3_llm");

        for chunk in chunks {
            if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                return Err(cancelled_error());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(unavailable_error("tier3_llm", "budget exhausted"));
            }
            if chunk.len() == 1 {
                let res = self
                    .translate_scalar(
                        &chunk[0],
                        source_lang,
                        target_lang,
                        remaining,
                        cancel.clone(),
                        allow_unvetted,
                    )
                    .await?;
                last_provider = res.provider_id;
                results.push(res.text);
                continue;
            }

            let now_ms = self.clock.now_ms();
            let mut decoded: Option<(Vec<String>, ProviderId)> = None;

            if !self.is_compact_circuit_open(&scope, now_ms) {
                let total_codepoints = chunk
                    .iter()
                    .map(|s| measure_len(s, ChunkUnit::Codepoints))
                    .sum();
                let profile = if allow_unvetted {
                    LlmTaskProfile::BatchTranslation {
                        segment_count: chunk.len(),
                        total_codepoints,
                    }
                } else {
                    LlmTaskProfile::LongGeneral {
                        needs_json: false,
                        estimated_input_chars: total_codepoints,
                        allow_unvetted_discovered: false,
                    }
                };
                let req = ChatRequest {
                    messages: vec![ChatMessage::user(build_compact_batch_prompt(
                        chunk,
                        source_lang,
                        target_lang,
                    ))],
                    profile,
                    max_tokens: None,
                    temperature: Some(0.0),
                    tools: None,
                    timeout: Some(remaining),
                    cancel: cancel.clone(),
                };
                let resp = client.chat(req).await.map_err(map_llm_error)?;
                match decode_compact_batch(&resp.content, chunk.len()) {
                    Ok(items) => {
                        let placeholders_ok = chunk.iter().zip(items.iter()).all(|(src, dst)| {
                            if contains_frterm_token(src) || contains_frterm_token(dst) {
                                verify_placeholder_multiset(src, dst)
                            } else {
                                true
                            }
                        });
                        if placeholders_ok {
                            decoded = Some((items, resp.provider_id));
                        } else {
                            // GLOSSARY_PLACEHOLDER_INVALID -> trip 5m circuit and fall back to sentinel slots.
                            tracing::warn!(
                                provider_id = %resp.provider_id,
                                "compactBatch placeholder mismatch; tripping 5m sentinel circuit"
                            );
                            self.trip_compact_circuit(&scope, self.clock.now_ms());
                        }
                    }
                    Err(_) => {
                        // COMPACT_BATCH_RESPONSE_INVALID -> trip 5m circuit and fall back to sentinel slots.
                        tracing::warn!(
                            provider_id = %resp.provider_id,
                            "compactBatch response invalid; tripping 5m sentinel circuit"
                        );
                        self.trip_compact_circuit(&scope, self.clock.now_ms());
                    }
                }
            }

            if let Some((items, provider)) = decoded {
                last_provider = provider;
                results.extend(items);
                continue;
            }

            // Sentinel slot fallback protocol (FNV-1a base36 nonce).
            let rem_sentinel = deadline.saturating_duration_since(Instant::now());
            if rem_sentinel.is_zero() {
                return Err(unavailable_error("tier3_llm", "budget exhausted"));
            }
            let batch = encode_sentinel_batch(chunk);
            let total_codepoints = chunk
                .iter()
                .map(|s| measure_len(s, ChunkUnit::Codepoints))
                .sum();
            let profile = if allow_unvetted {
                LlmTaskProfile::BatchTranslation {
                    segment_count: chunk.len(),
                    total_codepoints,
                }
            } else {
                LlmTaskProfile::LongGeneral {
                    needs_json: false,
                    estimated_input_chars: total_codepoints,
                    allow_unvetted_discovered: false,
                }
            };
            let req = ChatRequest {
                messages: vec![ChatMessage::user(build_sentinel_prompt(
                    &batch.prompt_text,
                    source_lang,
                    target_lang,
                ))],
                profile,
                max_tokens: None,
                temperature: Some(0.0),
                tools: None,
                timeout: Some(rem_sentinel),
                cancel: cancel.clone(),
            };
            let resp = client.chat(req).await.map_err(map_llm_error)?;
            last_provider = resp.provider_id.clone();
            let items = decode_sentinel_batch(&resp.content, &batch).map_err(|_| Tier3Error {
                provider_id: resp.provider_id,
                category: FailureCategory::Request,
                status: None,
                retry_after: None,
                reason: "sentinel slot invalid",
                summary: format!("{}:sentinel-invalid", last_provider),
                all_request_errors: true,
                cancelled: false,
                structural: true,
            })?;
            results.extend(items);
        }

        Ok(Tier3BatchSuccess {
            texts: results,
            provider_id: last_provider,
            elapsed: started.elapsed(),
        })
    }
}

fn partition_batch(texts: &[String]) -> Vec<&[String]> {
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut count = 0usize;
    let mut cp = 0usize;
    for (idx, text) in texts.iter().enumerate() {
        let len = measure_len(text, ChunkUnit::Codepoints);
        if count > 0
            && (count >= COMPACT_BATCH_MAX_SEGMENTS || cp + len > COMPACT_BATCH_MAX_CODEPOINTS)
        {
            chunks.push(&texts[start..idx]);
            start = idx;
            count = 0;
            cp = 0;
        }
        count += 1;
        cp += len;
    }
    if start < texts.len() {
        chunks.push(&texts[start..]);
    }
    chunks
}

fn lang_display_name(lang: &LangCode) -> &str {
    match lang {
        LangCode::Auto => "the source language",
        LangCode::ZhHans => "Simplified Chinese",
        LangCode::ZhHant => "Traditional Chinese",
        LangCode::Yue => "Cantonese",
        LangCode::En => "English",
        LangCode::Ja => "Japanese",
        LangCode::Ko => "Korean",
        LangCode::Fr => "French",
        LangCode::De => "German",
        LangCode::Es => "Spanish",
        LangCode::Ru => "Russian",
        LangCode::Pt => "Portuguese",
        LangCode::It => "Italian",
        LangCode::Ar => "Arabic",
        LangCode::Hi => "Hindi",
        LangCode::Vi => "Vietnamese",
        LangCode::Th => "Thai",
        LangCode::Id => "Indonesian",
        LangCode::Nl => "Dutch",
        LangCode::Pl => "Polish",
        LangCode::Uk => "Ukrainian",
        LangCode::Cs => "Czech",
        LangCode::Tr => "Turkish",
        LangCode::Nb => "Norwegian",
        LangCode::Fil => "Filipino",
        LangCode::SrCyrl => "Serbian (Cyrillic)",
        LangCode::SrLatn => "Serbian (Latin)",
        LangCode::Other(s) => s.as_ref(),
    }
}

fn build_scalar_prompt(text: &str, source_lang: &LangCode, target_lang: &LangCode) -> String {
    let from = lang_display_name(source_lang);
    let to = lang_display_name(target_lang);
    let placeholder_note = if contains_frterm_token(text) {
        " Preserve all __FRTERM_...__ placeholder tokens verbatim."
    } else {
        ""
    };
    format!(
        "Translate the following {from} sentence into {to}. Output only the translation:{placeholder_note}\n{text}"
    )
}

fn build_compact_batch_prompt(
    texts: &[String],
    source_lang: &LangCode,
    target_lang: &LangCode,
) -> String {
    let from = lang_display_name(source_lang);
    let to = lang_display_name(target_lang);
    let encoded = encode_compact_batch(texts);
    format!(
        "Translate each item's `t` field from {from} into {to}. Return only a valid JSON array of {{\"i\": <index>, \"t\": \"<translation>\"}} with every index preserved verbatim. Preserve all __FRTERM_...__ placeholder tokens exactly.\n{encoded}"
    )
}

fn build_sentinel_prompt(
    sentinel_text: &str,
    source_lang: &LangCode,
    target_lang: &LangCode,
) -> String {
    let from = lang_display_name(source_lang);
    let to = lang_display_name(target_lang);
    format!(
        "Translate the text inside each ___FLUENTREAD_..._BEGIN___ and ___FLUENTREAD_..._END___ block from {from} into {to}. Keep every BEGIN/END marker and every __FRTERM_...__ placeholder verbatim and in order. Output only the translated blocks:\n{sentinel_text}"
    )
}

fn unavailable_error(provider: &'static str, reason: &'static str) -> Tier3Error {
    Tier3Error {
        provider_id: Cow::Borrowed(provider),
        category: FailureCategory::Unavailable,
        status: None,
        retry_after: None,
        reason,
        summary: format!("{provider}:{reason}"),
        all_request_errors: false,
        cancelled: false,
        structural: false,
    }
}

fn cancelled_error() -> Tier3Error {
    Tier3Error {
        provider_id: Cow::Borrowed("tier3_llm"),
        category: FailureCategory::Request,
        status: None,
        retry_after: None,
        reason: "cancelled",
        summary: "cancelled".to_string(),
        all_request_errors: false,
        cancelled: true,
        structural: false,
    }
}

fn map_llm_error(err: FreeLlmError) -> Tier3Error {
    match err {
        FreeLlmError::Cancelled => cancelled_error(),
        FreeLlmError::Disabled => unavailable_error("tier3_disabled", "free_llm disabled"),
        FreeLlmError::InvalidInput(msg) => Tier3Error {
            provider_id: Cow::Borrowed("tier3_llm"),
            category: FailureCategory::Request,
            status: None,
            retry_after: None,
            reason: msg,
            summary: format!("tier3:{msg}"),
            all_request_errors: true,
            cancelled: false,
            structural: false,
        },
        FreeLlmError::DiscoveryFailed(msg) => unavailable_error("tier3_llm", msg),
        FreeLlmError::StreamInterrupted {
            provider_id,
            reason,
        } => Tier3Error {
            summary: format!("{provider_id}:{reason}"),
            provider_id,
            category: FailureCategory::Unavailable,
            status: None,
            retry_after: None,
            reason,
            all_request_errors: false,
            cancelled: false,
            structural: false,
        },
        FreeLlmError::AllProvidersExhausted {
            earliest_retry_after,
            attempts,
        } => {
            let all_req = !attempts.is_empty()
                && attempts
                    .iter()
                    .all(|a| a.category == Some(FailureCategory::Request));
            let last_provider = attempts
                .last()
                .map(|a| a.provider_id.clone())
                .unwrap_or(Cow::Borrowed("tier3_llm"));
            let last_status = attempts.last().and_then(|a| a.status);
            let last_cat = attempts
                .last()
                .and_then(|a| a.category)
                .unwrap_or(FailureCategory::Unavailable);
            let summary = if attempts.is_empty() {
                "exhausted".to_string()
            } else {
                attempts
                    .iter()
                    .map(|a| format!("{}:{}", a.provider_id, a.status.unwrap_or(0)))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            Tier3Error {
                provider_id: last_provider,
                category: last_cat,
                status: last_status,
                retry_after: earliest_retry_after,
                reason: "tier3 providers exhausted",
                summary,
                all_request_errors: all_req,
                cancelled: false,
                structural: false,
            }
        }
    }
}
