use serde_json::Value;

const OPEN_TAG: &[u8] = b"<think>";
const CLOSE_TAG: &[u8] = b"</think>";

fn find_ascii_ci(haystack: &str, needle: &[u8]) -> Option<usize> {
    let bytes = haystack.as_bytes();
    if bytes.len() < needle.len() {
        return None;
    }
    bytes
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

fn partial_tag_suffix_start(s: &str, tag: &[u8]) -> Option<usize> {
    let bytes = s.as_bytes();
    let max_prefix = tag.len().saturating_sub(1).min(bytes.len());
    for len in (1..=max_prefix).rev() {
        let start = bytes.len() - len;
        if s.is_char_boundary(start) && bytes[start..].eq_ignore_ascii_case(&tag[..len]) {
            return Some(start);
        }
    }
    None
}

/// Removes closed `<think>...</think>` segments and rejects unclosed `<think>` or empty output.
pub fn strip_think_tags(input: &str) -> Result<String, &'static str> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_pos) = find_ascii_ci(rest, OPEN_TAG) {
        out.push_str(&rest[..open_pos]);
        let after_open = &rest[open_pos + OPEN_TAG.len()..];
        let Some(close_pos) = find_ascii_ci(after_open, CLOSE_TAG) else {
            return Err("unclosed think tag");
        };
        rest = &after_open[close_pos + CLOSE_TAG.len()..];
    }
    out.push_str(rest);
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return Err("empty content");
    }
    Ok(trimmed.to_string())
}

/// Extracts `choices[0].message.content` (ignoring reasoning fields) and optional resolved model ID.
pub fn extract_chat_content(body: &[u8]) -> Result<(String, Option<String>), &'static str> {
    let value: Value = serde_json::from_slice(body).map_err(|_| "invalid json response")?;
    let resolved_model = value
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let raw_content = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .ok_or("missing message content")?;
    let cleaned = strip_think_tags(raw_content)?;
    Ok((cleaned, resolved_model))
}

/// Parses a single SSE `data:` line and returns `choices[0].delta.content`, ignoring reasoning fields.
pub fn parse_sse_delta(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let payload = trimmed.strip_prefix("data:")?.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return None;
    }
    let value: Value = serde_json::from_str(payload).ok()?;
    let delta = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("delta"))
        .and_then(|d| d.get("content"))
        .and_then(Value::as_str)?;
    if delta.is_empty() {
        None
    } else {
        Some(delta.to_string())
    }
}

/// Streaming filter that strips `<think>...</think>` across chunk boundaries.
#[derive(Debug, Default)]
pub struct ThinkStreamFilter {
    pending: String,
    in_think: bool,
}

impl ThinkStreamFilter {
    pub fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let mut emitted = String::new();
        loop {
            if !self.in_think {
                if let Some(open_pos) = find_ascii_ci(&self.pending, OPEN_TAG) {
                    emitted.push_str(&self.pending[..open_pos]);
                    self.pending.drain(..open_pos + OPEN_TAG.len());
                    self.in_think = true;
                } else if let Some(keep_from) = partial_tag_suffix_start(&self.pending, OPEN_TAG) {
                    emitted.push_str(&self.pending[..keep_from]);
                    self.pending.drain(..keep_from);
                    break;
                } else {
                    emitted.push_str(&self.pending);
                    self.pending.clear();
                    break;
                }
            } else if let Some(close_pos) = find_ascii_ci(&self.pending, CLOSE_TAG) {
                self.pending.drain(..close_pos + CLOSE_TAG.len());
                self.in_think = false;
            } else if let Some(keep_from) = partial_tag_suffix_start(&self.pending, CLOSE_TAG) {
                self.pending.drain(..keep_from);
                break;
            } else {
                self.pending.clear();
                break;
            }
        }
        emitted
    }

    pub fn finish(&mut self) -> Result<String, &'static str> {
        if self.in_think {
            return Err("unclosed think tag");
        }
        Ok(std::mem::take(&mut self.pending))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_closed_think_tags_and_rejects_unclosed() {
        assert_eq!(
            strip_think_tags("<think>internal plan</think>\nHello world").unwrap(),
            "Hello world"
        );
        assert_eq!(
            strip_think_tags("A <THINK>first</THINK> B <think>second</think> C").unwrap(),
            "A  B  C"
        );
        assert_eq!(
            strip_think_tags("<think>only thoughts</think>").err(),
            Some("empty content")
        );
        assert_eq!(
            strip_think_tags("Hello <think>truncated").err(),
            Some("unclosed think tag")
        );
    }

    #[test]
    fn extracts_content_only_ignoring_reasoning_fields() {
        let body = br#"{
            "model": "qwen3-30b",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "reasoning": "secret reasoning",
                    "reasoning_content": "more reasoning",
                    "content": "<think>drop me</think>final answer"
                }
            }]
        }"#;
        let (content, resolved) = extract_chat_content(body).unwrap();
        assert_eq!(content, "final answer");
        assert_eq!(resolved.as_deref(), Some("qwen3-30b"));
    }

    #[test]
    fn sse_parser_and_filter_strip_reasoning_and_split_think_tags() {
        assert_eq!(
            parse_sse_delta(
                r#"data: {"choices":[{"delta":{"reasoning":"ignore","reasoning_content":"ignore","content":"Hi"}}]}"#
            ),
            Some("Hi".to_string())
        );
        assert_eq!(
            parse_sse_delta(r#"data: {"choices":[{"delta":{"reasoning":"only"}}]}"#),
            None
        );

        let mut filter = ThinkStreamFilter::default();
        let mut out = String::new();
        out.push_str(&filter.push("Hel"));
        out.push_str(&filter.push("<thi"));
        out.push_str(&filter.push("nk>secret</th"));
        out.push_str(&filter.push("ink>lo"));
        out.push_str(&filter.finish().unwrap());
        assert_eq!(out, "Hello");

        let mut bad = ThinkStreamFilter::default();
        let _ = bad.push("<think>never closed");
        assert_eq!(bad.finish().err(), Some("unclosed think tag"));
    }
}
