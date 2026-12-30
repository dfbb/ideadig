//! Lossless Markdown template decomposition, placeholder masking, and reassembly.

use std::sync::OnceLock;

use free_translate::PlaceholderCodec;
use regex::Regex;

use super::markdown_chunker::{
    is_closing_fence, is_table_line, is_table_separator_line, parse_opening_fence,
};
use super::script_detect::{
    classify_script_counts, find_closing_backticks, transform_inline_tokens,
};

// ---------------------------------------------------------------------------
// Internal Markdown template, slot masking, & tag helpers
// ---------------------------------------------------------------------------

pub(super) enum TemplateSegment {
    Verbatim(String),
    Slot(usize),
}

pub(super) struct TranslationSlot {
    pub(super) chunk_idx: usize,
    pub(super) original_inner: String,
    pub(super) masked_text: String,
    codec: PlaceholderCodec,
    link_targets: Vec<String>,
    pub(super) is_title: bool,
    pub(super) resolved_text: Option<String>,
}

impl TranslationSlot {
    pub(super) fn new(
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

    pub(super) fn restore(&self, raw_translated: &str) -> std::result::Result<String, free_translate::PlaceholderError> {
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

pub(super) fn slot_needs_translation(masked_text: &str) -> bool {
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

pub(super) fn decompose_chunk_template(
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

pub(super) fn assemble_chunk_template(segments: Vec<TemplateSegment>, slots: &[TranslationSlot]) -> String {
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
