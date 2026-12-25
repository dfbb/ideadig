use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::types::LangCode;

static HTML_ENTITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"&(?:#[0-9]+|#[xX][0-9A-Fa-f]+|[A-Za-z][A-Za-z0-9]*);")
        .unwrap_or_else(|_| unreachable!())
});
static UNESCAPE_ONCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"&#0*39;|&#[xX]0*27;|&quot;|&gt;|&lt;|&amp;").unwrap_or_else(|_| unreachable!())
});
static FRTERM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"__FRTERM_[a-fA-F0-9]{12}_x*\d+__").unwrap_or_else(|_| unreachable!())
});
static TECH_SLUG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:[A-Za-z0-9]+(?:::[A-Za-z0-9_]+)+|[A-Za-z0-9]+(?:-[A-Za-z0-9]+){2,}|[A-Za-z0-9_]+(?:/[A-Za-z0-9._-]+)+|[A-Za-z0-9]+(?:__[A-Za-z0-9]+)+)",
    )
    .unwrap_or_else(|_| unreachable!())
});

/// Escapes `&`, `<`, `>`, `"`, and `'` (`&#39;`) for Microsoft/Google HTML translation payloads.
pub fn escape_html_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Performs single-pass ordered HTML entity unescaping (never double-unescapes `&amp;lt;`).
pub fn unescape_html_entities_once(text: &str) -> String {
    UNESCAPE_ONCE_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            match caps.get(0).map(|m| m.as_str()) {
                Some("&quot;") => "\"",
                Some("&gt;") => ">",
                Some("&lt;") => "<",
                Some("&amp;") => "&",
                Some(_) => "'",
                None => "",
            }
        })
        .into_owned()
}

/// Extracts literal HTML entity token frequencies using Microsoft's validation pattern.
pub fn extract_html_entity_multiset(text: &str) -> BTreeMap<String, usize> {
    let mut map = BTreeMap::new();
    for m in HTML_ENTITY_RE.find_iter(text) {
        *map.entry(m.as_str().to_string()).or_insert(0) += 1;
    }
    map
}

/// Verifies source and translated texts preserve identical HTML entity literal multisets.
pub fn verify_html_entity_multiset(source: &str, translated: &str) -> bool {
    extract_html_entity_multiset(source) == extract_html_entity_multiset(translated)
}

/// Masks multi-segment technical slugs (kebab-case, `::`, `__`, `/`) while leaving prose intact.
pub fn mask_technical_slugs(text: &str) -> String {
    let without_terms = FRTERM_RE.replace_all(text, " ");
    TECH_SLUG_RE.replace_all(&without_terms, " ").into_owned()
}

fn normalize_for_echo(text: &str) -> String {
    let masked = mask_technical_slugs(text);
    let nfc: String = masked.nfc().collect();
    nfc.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Returns `true` when `translated` echoes `source` after masking `__FRTERM_` placeholders
/// and technical slugs.
pub fn is_echo_translation(
    source: &str,
    translated: &str,
    source_lang: &LangCode,
    target_lang: &LangCode,
) -> bool {
    if source_lang != &LangCode::Auto && source_lang == target_lang {
        return false;
    }
    let src_norm = normalize_for_echo(source);
    let dst_norm = normalize_for_echo(translated);
    let alpha_count = src_norm.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_count < 4 {
        return false;
    }
    src_norm == dst_norm
}

/// Detects obvious wrong-script outputs (e.g., long English text returned for Chinese target).
pub fn is_wrong_script_translation(translated: &str, target_lang: &LangCode) -> bool {
    let cleaned = mask_technical_slugs(translated);
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut cyrillic = 0usize;
    let mut latin = 0usize;

    for c in cleaned.chars() {
        match c as u32 {
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => han += 1,
            0x3040..=0x30FF => kana += 1,
            0xAC00..=0xD7AF | 0x1100..=0x11FF => hangul += 1,
            0x0400..=0x04FF => cyrillic += 1,
            _ if c.is_ascii_alphabetic() => latin += 1,
            _ => {}
        }
    }
    let total = han + kana + hangul + cyrillic + latin;
    match target_lang {
        LangCode::ZhHans | LangCode::ZhHant | LangCode::Yue => han == 0 && latin >= 12,
        LangCode::Ja => (kana + han) == 0 && latin >= 12,
        LangCode::Ko => hangul == 0 && latin >= 12,
        LangCode::Ru | LangCode::Uk => cyrillic == 0 && latin >= 12,
        LangCode::En => total >= 6 && (han + kana + hangul) * 5 >= total * 3,
        _ => false,
    }
}
