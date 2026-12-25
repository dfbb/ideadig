use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

static CANONICAL_FRTERM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"__FRTERM_[a-f0-9]{12}_\d+__").unwrap_or_else(|_| unreachable!()));
static TOLERANT_FRTERM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)__FRTERM_([a-f0-9]{12})_\s*x*(\d+)\s*__").unwrap_or_else(|_| unreachable!())
});
static ANY_FRTERM_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)__FRTERM_").unwrap_or_else(|_| unreachable!()));
static SENTINEL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"___FLUENTREAD_[a-z0-9]+_\d+_(?:BEGIN|END)___").unwrap_or_else(|_| unreachable!())
});

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaceholderError {
    #[error("placeholder mismatch")]
    Mismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SlotProtocolError {
    #[error("compact batch response invalid")]
    CompactBatchResponseInvalid,
    #[error("glossary placeholder invalid")]
    GlossaryPlaceholderInvalid,
    #[error("sentinel slot invalid")]
    SentinelSlotInvalid,
}

/// Canonical `__FRTERM_{12 lowercase hex}_{index}__` placeholder codec with tolerant restoration
/// and multiset verification.
#[derive(Debug, Clone)]
pub struct PlaceholderCodec {
    nonce: String,
    entries: Vec<(String, String)>,
}

impl PlaceholderCodec {
    pub fn from_seed(seed: &str) -> Self {
        let hash = Sha256::digest(seed.as_bytes());
        let nonce = hex::encode(&hash[..6]);
        Self {
            nonce,
            entries: Vec::new(),
        }
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn tokens(&self) -> Vec<String> {
        self.entries.iter().map(|(t, _)| t.clone()).collect()
    }

    pub fn mask(&mut self, original: &str) -> String {
        let idx = self.entries.len();
        let token = format!("__FRTERM_{}_{}__", self.nonce, idx);
        self.entries.push((token.clone(), original.to_string()));
        token
    }

    /// Restores placeholders after tolerant normalization (iflyrec uppercase/`x*`, tartu missing `_`)
    /// and strict multiset verification against recorded entries.
    pub fn restore_with_tolerance(&self, text: &str) -> Result<String, PlaceholderError> {
        let expected: Vec<String> = self.entries.iter().map(|(t, _)| t.clone()).collect();
        let normalized = normalize_frterm_tokens(text);
        let repaired = repair_tartu_trailing_underscore(&normalized, &expected);

        let mut expected_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for tok in &expected {
            *expected_counts.entry(tok.as_str()).or_insert(0) += 1;
        }
        let actual_counts = extract_canonical_counts(&repaired)?;
        if expected_counts.len() != actual_counts.len()
            || expected_counts
                .iter()
                .any(|(k, v)| actual_counts.get(*k) != Some(v))
        {
            return Err(PlaceholderError::Mismatch);
        }

        let map: BTreeMap<&str, &str> = self
            .entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let restored = CANONICAL_FRTERM_RE.replace_all(&repaired, |caps: &regex::Captures<'_>| {
            caps.get(0)
                .and_then(|m| map.get(m.as_str()).copied())
                .unwrap_or("")
                .to_string()
        });
        Ok(restored.into_owned())
    }
}

fn extract_canonical_counts(text: &str) -> Result<BTreeMap<String, usize>, PlaceholderError> {
    let prefix_count = ANY_FRTERM_PREFIX_RE.find_iter(text).count();
    let mut counts = BTreeMap::new();
    let mut matched = 0usize;
    for m in CANONICAL_FRTERM_RE.find_iter(text) {
        matched += 1;
        *counts.entry(m.as_str().to_string()).or_insert(0) += 1;
    }
    if prefix_count != matched {
        return Err(PlaceholderError::Mismatch);
    }
    Ok(counts)
}

/// Returns `true` if `text` contains any `__FRTERM_` marker.
pub fn contains_frterm_token(text: &str) -> bool {
    ANY_FRTERM_PREFIX_RE.is_match(text)
}

/// Returns `true` if `text` contains any `___FLUENTREAD_{nonce}_{i}_BEGIN/END___` sentinel marker.
pub fn contains_sentinel_marker(text: &str) -> bool {
    SENTINEL_RE.is_match(text)
}

/// Normalizes uppercase/spaced/`x*`-prefixed `__FRTERM_` tokens (e.g. from `iflyrecFree`).
pub fn normalize_frterm_tokens(text: &str) -> String {
    TOLERANT_FRTERM_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let hex_part = caps
                .get(1)
                .map(|m| m.as_str().to_ascii_lowercase())
                .unwrap_or_default();
            let idx = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            format!("__FRTERM_{hex_part}_{idx}__")
        })
        .into_owned()
}

/// Repairs exact expected tokens missing a single trailing underscore (seen on `tartuNlpFree`).
pub fn repair_tartu_trailing_underscore(text: &str, expected_tokens: &[String]) -> String {
    let mut out = text.to_string();
    for token in expected_tokens {
        let Some(short) = token.strip_suffix('_') else {
            continue;
        };
        if !short.ends_with('_') {
            continue;
        }
        let mut rebuilt = String::with_capacity(out.len() + 4);
        let mut rest = out.as_str();
        while let Some(pos) = rest.find(short) {
            let end = pos + short.len();
            rebuilt.push_str(&rest[..end]);
            let already_closed = rest[end..].starts_with('_');
            if !already_closed {
                rebuilt.push('_');
            }
            rest = &rest[end..];
        }
        rebuilt.push_str(rest);
        out = rebuilt;
    }
    out
}

/// Verifies that the exact multiset of canonical `__FRTERM_{12hex}_{idx}__` tokens in `source`
/// is preserved in `translated` with zero stray/malformed fragments.
pub fn verify_placeholder_multiset(source: &str, translated: &str) -> bool {
    let Ok(src_counts) = extract_canonical_counts(source) else {
        return false;
    };
    let Ok(dst_counts) = extract_canonical_counts(translated) else {
        return false;
    };
    src_counts == dst_counts
}

/// Standard 32-bit FNV-1a hash formatted as lowercase base36.
pub fn fnv1a_32_base36(input: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in input.as_bytes() {
        hash ^= *byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    to_base36(hash)
}

fn to_base36(mut value: u32) -> String {
    if value == 0 {
        return "0".to_string();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = Vec::with_capacity(8);
    while value > 0 {
        buf.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_else(|_| "0".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentinelBatch {
    pub nonce: String,
    pub slot_count: usize,
    pub prompt_text: String,
}

/// Encodes multiple text slots into FNV-1a base36 sentinel markers for Tier 3 fallback.
pub fn encode_sentinel_batch(texts: &[String]) -> SentinelBatch {
    let joined = texts.join("\x1e");
    let mut nonce = fnv1a_32_base36(&joined);
    let mut salt = 0u32;
    while joined.contains(&format!("___FLUENTREAD_{nonce}_")) {
        salt += 1;
        nonce = fnv1a_32_base36(&format!("{joined}:{salt}"));
    }
    let mut prompt = String::new();
    for (i, text) in texts.iter().enumerate() {
        if i > 0 {
            prompt.push('\n');
        }
        prompt.push_str(&format!("___FLUENTREAD_{nonce}_{i}_BEGIN___\n"));
        prompt.push_str(text);
        prompt.push_str(&format!("\n___FLUENTREAD_{nonce}_{i}_END___"));
    }
    SentinelBatch {
        nonce,
        slot_count: texts.len(),
        prompt_text: prompt,
    }
}

/// Decodes sentinel-wrapped slots strictly validating uniqueness, pairing, and order.
pub fn decode_sentinel_batch(
    raw: &str,
    batch: &SentinelBatch,
) -> Result<Vec<String>, SlotProtocolError> {
    let mut out = Vec::with_capacity(batch.slot_count);
    let mut cursor = 0usize;
    for i in 0..batch.slot_count {
        let begin_tag = format!("___FLUENTREAD_{}_{}_BEGIN___", batch.nonce, i);
        let end_tag = format!("___FLUENTREAD_{}_{}_END___", batch.nonce, i);
        if raw.matches(&begin_tag).count() != 1 || raw.matches(&end_tag).count() != 1 {
            return Err(SlotProtocolError::SentinelSlotInvalid);
        }
        let begin_pos = raw[cursor..]
            .find(&begin_tag)
            .map(|p| cursor + p)
            .ok_or(SlotProtocolError::SentinelSlotInvalid)?;
        let content_start = begin_pos + begin_tag.len();
        let end_pos = raw[content_start..]
            .find(&end_tag)
            .map(|p| content_start + p)
            .ok_or(SlotProtocolError::SentinelSlotInvalid)?;
        let mut inner = &raw[content_start..end_pos];
        if let Some(stripped) = inner.strip_prefix("\r\n") {
            inner = stripped;
        } else if let Some(stripped) = inner.strip_prefix('\n') {
            inner = stripped;
        }
        if let Some(stripped) = inner.strip_suffix("\r\n") {
            inner = stripped;
        } else if let Some(stripped) = inner.strip_suffix('\n') {
            inner = stripped;
        }
        out.push(inner.to_string());
        cursor = end_pos + end_tag.len();
    }
    Ok(out)
}

#[derive(Debug, Serialize, Deserialize)]
struct CompactBatchItem {
    i: usize,
    t: String,
}

#[derive(Debug, Deserialize)]
struct CompactBatchEnvelope {
    items: Vec<CompactBatchItem>,
}

/// Encodes text segments as a compact indexed JSON array for Tier 3 LLM batching.
pub fn encode_compact_batch(texts: &[String]) -> String {
    let items: Vec<CompactBatchItem> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| CompactBatchItem { i, t: t.clone() })
        .collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
}

fn strip_markdown_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = match rest.find('\n') {
            Some(nl) => &rest[nl + 1..],
            None => rest,
        };
        if let Some(inner) = after_lang.strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}

fn assemble_indexed_items(
    items: Vec<CompactBatchItem>,
    expected_len: usize,
) -> Result<Vec<String>, SlotProtocolError> {
    if items.len() != expected_len {
        return Err(SlotProtocolError::CompactBatchResponseInvalid);
    }
    let mut slots: Vec<Option<String>> = vec![None; expected_len];
    for item in items {
        if item.i >= expected_len || slots[item.i].is_some() {
            return Err(SlotProtocolError::CompactBatchResponseInvalid);
        }
        slots[item.i] = Some(item.t);
    }
    slots
        .into_iter()
        .map(|s| s.ok_or(SlotProtocolError::CompactBatchResponseInvalid))
        .collect()
}

/// Decodes `compactBatch` JSON/JSONL output strictly enforcing index bijection `0..expected_len`.
pub fn decode_compact_batch(
    raw: &str,
    expected_len: usize,
) -> Result<Vec<String>, SlotProtocolError> {
    let body = strip_markdown_fence(raw);
    if body.is_empty() {
        return Err(SlotProtocolError::CompactBatchResponseInvalid);
    }
    if let Ok(items) = serde_json::from_str::<Vec<CompactBatchItem>>(body) {
        return assemble_indexed_items(items, expected_len);
    }
    if let Ok(envelope) = serde_json::from_str::<CompactBatchEnvelope>(body) {
        return assemble_indexed_items(envelope.items, expected_len);
    }
    if let Ok(strings) = serde_json::from_str::<Vec<String>>(body) {
        if strings.len() == expected_len {
            return Ok(strings);
        }
        return Err(SlotProtocolError::CompactBatchResponseInvalid);
    }
    // Try JSONL fallback.
    let mut items = Vec::new();
    for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let parsed = serde_json::from_str::<CompactBatchItem>(line)
            .map_err(|_| SlotProtocolError::CompactBatchResponseInvalid)?;
        items.push(parsed);
    }
    assemble_indexed_items(items, expected_len)
}
