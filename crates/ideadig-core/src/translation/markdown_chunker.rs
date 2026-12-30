//! Markdown structural block parser, arXiv References splitter, and chunker.

use std::sync::OnceLock;

use regex::Regex;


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


pub(super) fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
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

pub(super) fn is_closing_fence(trimmed: &str, fence_char: char, fence_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= fence_len && trimmed[count..].trim().is_empty()
}

pub(super) fn strip_fenced_code_blocks(input: &str) -> String {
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

pub(super) fn is_table_line(trimmed: &str) -> bool {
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

pub(super) fn is_table_separator_line(trimmed: &str) -> bool {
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
