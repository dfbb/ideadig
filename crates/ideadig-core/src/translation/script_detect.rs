//! CJK/foreign script detection and inline non-prose stripping.

use std::sync::OnceLock;

use regex::Regex;

use super::markdown_chunker::strip_fenced_code_blocks;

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

pub(super) fn is_kana_or_hangul(ch: char) -> bool {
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

pub(super) fn is_foreign_alpha(ch: char) -> bool {
    ch.is_alphabetic()
        && !is_han(ch)
        && !is_kana_or_hangul(ch)
        && !matches!(
            ch,
            '\u{3000}'..='\u{303F}' | '\u{3100}'..='\u{312F}' | '\u{FF00}'..='\u{FFEF}'
        )
}

pub(super) fn classify_script_counts(text: &str) -> (usize, usize, usize) {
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
pub(super) fn transform_inline_tokens(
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

pub(super) fn find_closing_backticks(input: &str, start: usize, tick_len: usize) -> Option<usize> {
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

pub(super) fn find_closing_double_dollar(input: &str, start: usize) -> Option<usize> {
    let rest = &input[start..];
    let nl = rest.find('\n').unwrap_or(rest.len());
    let line_rest = &rest[..nl];
    let pos = line_rest.find("$$")?;
    Some(start + pos + 2)
}

pub(super) fn find_closing_inline_math(input: &str, open_dollar: usize) -> Option<usize> {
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

pub(super) fn parse_md_link_or_image(input: &str, label_start: usize) -> Option<(usize, usize, usize)> {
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

pub(super) fn is_bare_url_only(s: &str) -> bool {
    is_url_prefix(s) && !s.chars().any(char::is_whitespace)
}

pub(super) fn scan_bare_url_end(input: &str, start: usize) -> usize {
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

