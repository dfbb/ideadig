use std::sync::LazyLock;

use regex::Regex;
use unicode_segmentation::UnicodeSegmentation;

static ATOM_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"__FRTERM_[A-Za-z0-9_]+?__").unwrap_or_else(|_| unreachable!()));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkUnit {
    Codepoints,
    Utf16,
    Utf8Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkOptions {
    pub max_len: usize,
    pub unit: ChunkUnit,
    pub split_lines: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChunkError {
    #[error("chunk budget must be greater than zero")]
    ZeroBudget,
    #[error("atomic segment exceeds chunk budget")]
    AtomExceedsBudget,
}

/// Measures a string slice in Unicode codepoints, UTF-16 code units, or UTF-8 bytes.
pub fn measure_len(text: &str, unit: ChunkUnit) -> usize {
    match unit {
        ChunkUnit::Codepoints => text.chars().count(),
        ChunkUnit::Utf16 => text.encode_utf16().count(),
        ChunkUnit::Utf8Bytes => text.len(),
    }
}

struct Atom<'a> {
    text: &'a str,
    len: usize,
    is_protected: bool,
}

fn split_into_atoms(text: &str, unit: ChunkUnit) -> Vec<Atom<'_>> {
    let mut atoms = Vec::new();
    let mut cursor = 0usize;
    for m in ATOM_TOKEN_RE.find_iter(text) {
        if m.start() > cursor {
            push_graphemes(&text[cursor..m.start()], unit, &mut atoms);
        }
        let tok = m.as_str();
        atoms.push(Atom {
            text: tok,
            len: measure_len(tok, unit),
            is_protected: true,
        });
        cursor = m.end();
    }
    if cursor < text.len() {
        push_graphemes(&text[cursor..], unit, &mut atoms);
    }
    atoms
}

fn push_graphemes<'a>(slice: &'a str, unit: ChunkUnit, out: &mut Vec<Atom<'a>>) {
    for g in slice.graphemes(true) {
        out.push(Atom {
            text: g,
            len: measure_len(g, unit),
            is_protected: false,
        });
    }
}

fn is_non_breaking_space(s: &str) -> bool {
    matches!(s, "\u{00a0}" | "\u{202f}")
}

fn ends_with_abbreviation(prefix: &str) -> bool {
    const ABBRS: &[&str] = &[
        "mr.", "mrs.", "ms.", "dr.", "prof.", "sr.", "jr.", "vs.", "etc.", "e.g.", "i.e.", "no.",
        "fig.", "st.",
    ];
    let lower = prefix.trim_end().to_ascii_lowercase();
    ABBRS.iter().any(|abbr| lower.ends_with(abbr))
}

fn is_sentence_boundary(atoms: &[Atom<'_>], cut_after: usize) -> bool {
    if cut_after == 0 || cut_after >= atoms.len() {
        return false;
    }
    let prev = &atoms[cut_after - 1];
    let next = &atoms[cut_after];
    if prev.is_protected || next.is_protected {
        return false;
    }
    let is_cjk_end = matches!(prev.text, "。" | "！" | "？");
    if is_cjk_end {
        return true;
    }
    if matches!(prev.text, "." | "!" | "?") {
        let next_is_ws =
            next.text.chars().all(|c| c.is_whitespace()) && !is_non_breaking_space(next.text);
        if !next_is_ws {
            return false;
        }
        if prev.text == "." {
            let mut prefix = String::new();
            let start = cut_after.saturating_sub(8);
            for a in &atoms[start..cut_after] {
                prefix.push_str(a.text);
            }
            if ends_with_abbreviation(&prefix) {
                return false;
            }
            if cut_after >= 2
                && atoms[cut_after - 2]
                    .text
                    .chars()
                    .all(|c| c.is_ascii_digit())
            {
                return false;
            }
        }
        return true;
    }
    false
}

fn is_word_boundary(atoms: &[Atom<'_>], cut_after: usize) -> bool {
    if cut_after == 0 || cut_after >= atoms.len() {
        return false;
    }
    let prev = &atoms[cut_after - 1];
    !prev.is_protected
        && prev.text.chars().all(|c| c.is_whitespace())
        && !is_non_breaking_space(prev.text)
}

fn chunk_segment(text: &str, opts: ChunkOptions, out: &mut Vec<String>) -> Result<(), ChunkError> {
    if text.is_empty() {
        return Ok(());
    }
    let atoms = split_into_atoms(text, opts.unit);
    for atom in &atoms {
        if atom.len > opts.max_len {
            return Err(ChunkError::AtomExceedsBudget);
        }
    }

    let mut start = 0usize;
    while start < atoms.len() {
        let mut end = start;
        let mut used = 0usize;
        while end < atoms.len() && used + atoms[end].len <= opts.max_len {
            used += atoms[end].len;
            end += 1;
        }
        if end < atoms.len() {
            let min_pref = start + (end - start) / 2;
            let mut chosen = None;
            for i in (min_pref..=end).rev() {
                if is_sentence_boundary(&atoms, i) {
                    chosen = Some(i);
                    break;
                }
            }
            if chosen.is_none() {
                for i in (min_pref..=end).rev() {
                    if is_word_boundary(&atoms, i) {
                        chosen = Some(i);
                        break;
                    }
                }
            }
            if let Some(c) = chosen
                && c > start
            {
                end = c;
            }
        }
        let mut chunk = String::new();
        for a in &atoms[start..end] {
            chunk.push_str(a.text);
        }
        out.push(chunk);
        start = end;
    }
    Ok(())
}

/// Splits text without breaking `__FRTERM_...__` placeholders or extended emoji grapheme clusters.
pub fn split_free_text_chunks(text: &str, opts: ChunkOptions) -> Result<Vec<String>, ChunkError> {
    if opts.max_len == 0 {
        return Err(ChunkError::ZeroBudget);
    }
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    if opts.split_lines {
        for segment in text.split_inclusive('\n') {
            if measure_len(segment, opts.unit) <= opts.max_len {
                out.push(segment.to_string());
            } else {
                chunk_segment(segment, opts, &mut out)?;
            }
        }
    } else {
        chunk_segment(text, opts, &mut out)?;
    }
    Ok(out)
}
