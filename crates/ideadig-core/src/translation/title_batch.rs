//! Numbered title batch formatting, cleaning, and chunk-tag parsing.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

#[derive(Clone)]
pub(super) struct TitleBatchGroup {
    pub(super) ids: Vec<String>,
    pub(super) single_line_title: String,
}

pub(super) type TitleBatchGroupRef = TitleBatchGroup;


pub(super) fn normalize_single_line_title(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn format_numbered_title_batch<'a>(titles: impl IntoIterator<Item = &'a str>) -> String {
    titles
        .into_iter()
        .enumerate()
        .map(|(i, t)| format!("[{}] {}", i + 1, t.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Cleans an independent slot-translated title: strips optional wrapper tags and bracketed
/// index markers (`[1]`, `【2】`) while preserving legitimate numeric prefixes (`3.14 版本发布`,
/// `2.5 倍加速`).
pub(super) fn clean_slot_translated_title(raw_line: &str) -> String {
    static RE_BRACKET_MARKER: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE_TAG: OnceLock<Regex> = OnceLock::new();
    let re_marker = RE_BRACKET_MARKER.get_or_init(|| {
        Regex::new(r"^\s*(?:\[\d+\]|【\d+】)\s*").expect("bracket marker")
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
    normalize_single_line_title(&s)
}

pub(super) fn clean_translated_title_line(raw_line: &str) -> String {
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

pub(super) fn parse_batch_translated_titles(raw: &str, expected_count: usize) -> HashMap<usize, String> {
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

pub(super) fn parse_first_chunk_output(raw: &str) -> (Option<String>, String) {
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

pub(super) fn strip_optional_body_tags(text: &str) -> String {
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

