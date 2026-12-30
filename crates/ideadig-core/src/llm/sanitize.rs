//! Reasoning `<think>` tag stripping and balanced JSON payload extraction.

use serde::de::DeserializeOwned;

use super::client::RawChatCompletion;
use crate::error::{CoreError, Result};
use crate::local_ranker::truncate_chars;

/// and orphan closing prefixes emitted by servers that inject the opening tag in prompts.
/// Strips `<think>...</think>`, `<thought>...</thought>`, and `<seed:think>...</seed:think>`
/// blocks (case-insensitive) emitted by reasoning models, including unclosed trailing blocks
pub fn strip_think_tags(raw: &str) -> String {
    const PAIRS: [(&str, &str); 3] = [
        ("<think>", "</think>"),
        ("<thought>", "</thought>"),
        ("<seed:think>", "</seed:think>"),
    ];

    let mut text = raw.to_owned();
    loop {
        let earliest = PAIRS
            .iter()
            .filter_map(|&(open, close)| find_ascii_ci(&text, open).map(|pos| (pos, close)))
            .min_by_key(|&(pos, _)| pos);
        let Some((start, close)) = earliest else {
            break;
        };
        if let Some(end_rel) = find_ascii_ci(&text[start..], close) {
            let end = start + end_rel + close.len();
            text.replace_range(start..end, "");
        } else {
            text.truncate(start);
            break;
        }
    }
    loop {
        let earliest_close = PAIRS
            .iter()
            .filter_map(|&(_, close)| find_ascii_ci(&text, close).map(|pos| (pos, close.len())))
            .min_by_key(|&(pos, _)| pos);
        let Some((end_pos, close_len)) = earliest_close else {
            break;
        };
        text.replace_range(..end_pos + close_len, "");
    }
    text.trim().to_owned()
}

fn find_ascii_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

/// Extracts a clean JSON object or array string from raw LLM output (handling `<think>` tags,
/// markdown code fences, and leading/trailing prose containing non-JSON brackets or draft arrays).
pub fn extract_json_payload(raw: &str) -> Result<String> {
    let cleaned = strip_think_tags(raw);
    let trimmed = cleaned.trim();
    if let Some(best) = extract_json_candidates(trimmed).into_iter().next() {
        return Ok(best);
    }

    Err(CoreError::Llm(format!(
        "no valid JSON payload found in LLM response: {}",
        truncate_chars(trimmed, 300)
    )))
}

pub(super) fn try_deserialize_json_response<T: DeserializeOwned>(
    completion: &RawChatCompletion,
) -> std::result::Result<T, String> {
    let trimmed = completion.cleaned.trim();
    if trimmed.is_empty() {
        return Err(completion.empty_content_error());
    }

    let candidates = extract_json_candidates(trimmed);
    if candidates.is_empty() {
        let suffix = if completion.finish_reason.as_deref() == Some("length") {
            " (finish_reason=length)"
        } else {
            ""
        };
        return Err(format!(
            "no valid JSON payload found in LLM response{suffix}: {}",
            truncate_chars(trimmed, 300)
        ));
    }

    let mut first_err: Option<String> = None;
    for candidate in &candidates {
        match serde_json::from_str::<T>(candidate) {
            Ok(parsed) => return Ok(parsed),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(format!(
                        "failed to deserialize LLM JSON: {e}; payload={}",
                        truncate_chars(candidate, 400)
                    ));
                }
            }
        }
    }

    Err(first_err.unwrap_or_else(|| {
        format!(
            "no valid JSON payload found in LLM response: {}",
            truncate_chars(trimmed, 300)
        )
    }))
}

/// Collects valid JSON substrings ordered by likelihood of being the final structured answer:
/// 1) Entire trimmed string if already valid JSON.
/// 2) Markdown fenced code blocks (last to first).
/// 3) Balanced JSON objects `{...}` (last to first), skipping stray `[...]`/`{` noise in prose.
/// 4) Balanced JSON arrays `[...]` (last to first).
fn extract_json_candidates(trimmed: &str) -> Vec<String> {
    if trimmed.is_empty() {
        return Vec::new();
    }
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return vec![trimmed.to_owned()];
    }

    let mut candidates: Vec<String> = Vec::new();

    // 1. All markdown fenced blocks (last to first, since final output follows any reasoning).
    let mut fenced = Vec::new();
    let mut fence_pos = 0usize;
    while let Some(rel_open) = trimmed[fence_pos..].find("```") {
        let open = fence_pos + rel_open + 3;
        let after_open = &trimmed[open..];
        let body_rel = after_open.find('\n').map(|i| i + 1).unwrap_or(0);
        let body_start = open + body_rel;
        let Some(rel_close) = trimmed[body_start..].find("```") else {
            break;
        };
        let candidate = trimmed[body_start..body_start + rel_close].trim();
        if !candidate.is_empty() && serde_json::from_str::<serde_json::Value>(candidate).is_ok() {
            fenced.push(candidate.to_owned());
        }
        fence_pos = body_start + rel_close + 3;
    }
    for item in fenced.into_iter().rev() {
        if !candidates.contains(&item) {
            candidates.push(item);
        }
    }

    // 2. Scan all balanced top-level `{...}` and `[...]` substrings without stopping at stray brackets.
    let bytes = trimmed.as_bytes();
    let mut objects = Vec::new();
    let mut arrays = Vec::new();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(rel) = bytes[cursor..]
            .iter()
            .position(|&b| b == b'{' || b == b'[')
        else {
            break;
        };
        let start = cursor + rel;
        if let Some(end) = find_balanced_end(bytes, start) {
            let slice = &trimmed[start..end];
            if serde_json::from_str::<serde_json::Value>(slice).is_ok() {
                if bytes[start] == b'{' {
                    objects.push(slice.to_owned());
                } else {
                    arrays.push(slice.to_owned());
                }
                cursor = end;
                continue;
            }
        }
        cursor = start + 1;
    }

    for item in objects.into_iter().rev() {
        if !candidates.contains(&item) {
            candidates.push(item);
        }
    }
    for item in arrays.into_iter().rev() {
        if !candidates.contains(&item) {
            candidates.push(item);
        }
    }

    candidates
}

fn find_balanced_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut stack: Vec<u8> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for (offset, &b) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }

        match b {
            b'"' => in_string = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => {
                if stack.last() == Some(&b) {
                    stack.pop();
                    if stack.is_empty() {
                        return Some(start + offset + 1);
                    }
                } else {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

