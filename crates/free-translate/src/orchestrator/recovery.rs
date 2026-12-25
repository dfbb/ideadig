use std::sync::LazyLock;

use regex::Regex;

use crate::text::{
    contains_frterm_token, is_echo_translation, is_wrong_script_translation,
    normalize_frterm_tokens, repair_tartu_trailing_underscore, verify_placeholder_multiset,
};
use crate::types::LangCode;

/// Bounded concurrency for single-slot recovery and batch-split retries.
pub const RECOVERY_CONCURRENCY: usize = 8;

static CANONICAL_FRTERM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"__FRTERM_[a-f0-9]{12}_\d+__").unwrap_or_else(|_| unreachable!()));

/// Applies engine-specific normalization/repairs before slot quality validation.
/// - `iflyrecFree`: restores uppercased / spaced / `x*`-prefixed `__FRTERM_` tokens.
/// - `tartuNlpFree`: restores a single dropped trailing underscore on exact expected tokens.
pub fn apply_engine_repairs(provider_id: &str, source: &str, translated: &str) -> String {
    if provider_id == "iflyrecFree" {
        return normalize_frterm_tokens(translated);
    }
    if provider_id == "tartuNlpFree" && contains_frterm_token(source) {
        let expected: Vec<String> = CANONICAL_FRTERM_RE
            .find_iter(source)
            .map(|m| m.as_str().to_string())
            .collect();
        if !expected.is_empty() {
            return repair_tartu_trailing_underscore(translated, &expected);
        }
    }
    translated.to_string()
}

/// Validates a single translated slot after engine-specific repairs.
/// Returns a static defect literal when the slot must be retried on another provider.
pub fn validate_slot(
    source: &str,
    translated: &str,
    source_lang: &LangCode,
    target_lang: &LangCode,
    accept_unchanged: bool,
) -> Option<&'static str> {
    if !source.trim().is_empty() && translated.trim().is_empty() {
        return Some("empty translation");
    }
    if (contains_frterm_token(source) || contains_frterm_token(translated))
        && !verify_placeholder_multiset(source, translated)
    {
        return Some("placeholder multiset mismatch");
    }
    if !accept_unchanged && is_echo_translation(source, translated, source_lang, target_lang) {
        return Some("echo translation");
    }
    if !accept_unchanged && is_wrong_script_translation(translated, target_lang) {
        return Some("wrong script translation");
    }
    None
}
