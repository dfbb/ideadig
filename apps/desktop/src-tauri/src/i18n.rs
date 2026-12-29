//! Zero-dependency compile-time embedded localization engine for the Tauri desktop shell.
//!
//! Reads the shared flat JSON `shell.json` shards directly from
//! `apps/desktop/ui/src/locales/<locale>/shell.json` via `include_str!` so native OS menus,
//! the system tray, `ExitGuard` confirm dialogs, storage directory descriptions, and OS
//! anomaly notifications share a single source of truth with the React frontend.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};
use specta::Type;

const ZH_CN_SHELL: &str = include_str!("../../ui/src/locales/zh-CN/shell.json");
const ZH_TW_SHELL: &str = include_str!("../../ui/src/locales/zh-TW/shell.json");
const JA_SHELL: &str = include_str!("../../ui/src/locales/ja/shell.json");
const KO_SHELL: &str = include_str!("../../ui/src/locales/ko/shell.json");
const EN_SHELL: &str = include_str!("../../ui/src/locales/en/shell.json");

static ZH_CN_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse_catalog(ZH_CN_SHELL));
static ZH_TW_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse_catalog(ZH_TW_SHELL));
static JA_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse_catalog(JA_SHELL));
static KO_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse_catalog(KO_SHELL));
static EN_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse_catalog(EN_SHELL));

fn parse_catalog(raw: &str) -> HashMap<String, String> {
    serde_json::from_str::<HashMap<String, String>>(raw).expect("valid shell.json locale shard")
}

/// Supported built-in desktop UI locales.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SupportedLocale {
    ZhCn = 0,
    ZhTw = 1,
    Ja = 2,
    Ko = 3,
    En = 4,
}

impl SupportedLocale {
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::En => "en",
        }
    }

    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::ZhCn,
            1 => Self::ZhTw,
            2 => Self::Ja,
            3 => Self::Ko,
            _ => Self::En,
        }
    }
}

/// User-persisted locale preference stored in `ui_prefs.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, Default)]
pub enum LocaleMode {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "zh-TW")]
    ZhTw,
    #[serde(rename = "ja")]
    Ja,
    #[serde(rename = "ko")]
    Ko,
    #[serde(rename = "en")]
    En,
}

impl LocaleMode {
    pub fn preference(self) -> String {
        match self {
            Self::Auto => "auto",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::En => "en",
        }
        .to_owned()
    }

    pub fn from_preference(raw: &str) -> Self {
        match raw.trim() {
            "zh-CN" => Self::ZhCn,
            "zh-TW" => Self::ZhTw,
            "ja" => Self::Ja,
            "ko" => Self::Ko,
            "en" => Self::En,
            _ => Self::Auto,
        }
    }

    pub fn resolve(self) -> SupportedLocale {
        match self {
            Self::Auto => detect_os_locale(),
            Self::ZhCn => SupportedLocale::ZhCn,
            Self::ZhTw => SupportedLocale::ZhTw,
            Self::Ja => SupportedLocale::Ja,
            Self::Ko => SupportedLocale::Ko,
            Self::En => SupportedLocale::En,
        }
    }
}

static ACTIVE_LOCALE: AtomicU8 = AtomicU8::new(SupportedLocale::En as u8);

pub fn active_locale() -> SupportedLocale {
    SupportedLocale::from_u8(ACTIVE_LOCALE.load(Ordering::Relaxed))
}

pub fn set_active_locale(locale: SupportedLocale) -> SupportedLocale {
    ACTIVE_LOCALE.store(locale as u8, Ordering::Relaxed);
    locale
}

pub fn apply_locale_mode(mode: LocaleMode) -> SupportedLocale {
    set_active_locale(mode.resolve())
}

fn normalize_tag(raw: &str) -> String {
    raw.trim()
        .split('@')
        .next()
        .unwrap_or("")
        .split('.')
        .next()
        .unwrap_or("")
        .replace('_', "-")
        .to_ascii_lowercase()
}

/// Deterministic BCP-47 / POSIX locale tag mapping matching `resolveSystemLocale` in TS.
pub fn resolve_system_locale(tags: &[String]) -> SupportedLocale {
    for raw in tags {
        let tag = normalize_tag(raw);
        if tag.is_empty() || tag == "c" || tag == "posix" {
            continue;
        }
        if tag == "zh" || tag.starts_with("zh-") {
            if tag.contains("-hant")
                || tag.contains("-tw")
                || tag.contains("-hk")
                || tag.contains("-mo")
            {
                return SupportedLocale::ZhTw;
            }
            return SupportedLocale::ZhCn;
        }
        if tag == "ja" || tag.starts_with("ja-") {
            return SupportedLocale::Ja;
        }
        if tag == "ko" || tag.starts_with("ko-") {
            return SupportedLocale::Ko;
        }
        if tag == "en" || tag.starts_with("en-") {
            return SupportedLocale::En;
        }
    }
    SupportedLocale::En
}

fn env_locale_tags() -> Vec<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .filter(|val| !val.trim().is_empty())
        .collect()
}

/// Detects the effective OS display language (falls back to `en` when unmatched).
pub fn detect_os_locale() -> SupportedLocale {
    #[cfg(target_os = "macos")]
    {
        let langs = objc2_foundation::NSLocale::preferredLanguages();
        let mut tags: Vec<String> = langs.iter().map(|s| s.to_string()).collect();
        if tags.is_empty() {
            tags = env_locale_tags();
        }
        return resolve_system_locale(&tags);
    }
    #[cfg(not(target_os = "macos"))]
    {
        resolve_system_locale(&env_locale_tags())
    }
}

fn catalog_for(locale: SupportedLocale) -> &'static HashMap<String, String> {
    match locale {
        SupportedLocale::ZhCn => &ZH_CN_MAP,
        SupportedLocale::ZhTw => &ZH_TW_MAP,
        SupportedLocale::Ja => &JA_MAP,
        SupportedLocale::Ko => &KO_MAP,
        SupportedLocale::En => &EN_MAP,
    }
}

fn lookup_non_empty(locale: SupportedLocale, key: &str) -> Option<&'static str> {
    catalog_for(locale)
        .get(key)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
}

/// Looks up `key` with fallback chain `locale -> en -> zh-CN -> key`.
pub fn tr(locale: SupportedLocale, key: &str) -> String {
    lookup_non_empty(locale, key)
        .or_else(|| lookup_non_empty(SupportedLocale::En, key))
        .or_else(|| lookup_non_empty(SupportedLocale::ZhCn, key))
        .unwrap_or(key)
        .to_owned()
}

fn find_matching_brace(text: &str, open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, ch) in text[open_idx..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open_idx + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_plural_case<'a>(body: &'a str, target_category: &str) -> Option<&'a str> {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut other_branch = None;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'{' {
            i += 1;
        }
        let selector = &body[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'{' {
            break;
        }
        let close_idx = find_matching_brace(body, i)?;
        let branch = &body[i + 1..close_idx];
        if selector == target_category {
            return Some(branch);
        }
        if selector == "other" {
            other_branch = Some(branch);
        }
        i = close_idx + 1;
    }
    other_branch
}

fn format_template(locale: SupportedLocale, template: &str, args: &[(&str, &str)]) -> String {
    if args.is_empty() || !template.contains('{') {
        return template.to_owned();
    }
    let mut out = String::with_capacity(template.len());
    let mut i = 0usize;
    while i < template.len() {
        let Some(rel_open) = template[i..].find('{') else {
            out.push_str(&template[i..]);
            break;
        };
        let open_idx = i + rel_open;
        out.push_str(&template[i..open_idx]);
        let Some(close_idx) = find_matching_brace(template, open_idx) else {
            out.push_str(&template[open_idx..]);
            break;
        };
        let expr = &template[open_idx + 1..close_idx];
        if let Some((var_part, rest)) = expr.split_once(',') {
            let trimmed_rest = rest.trim_start();
            if let Some(cases_body) = trimmed_rest
                .strip_prefix("plural")
                .map(str::trim_start)
                .and_then(|s| s.strip_prefix(','))
            {
                let var_name = var_part.trim();
                if let Some((_, raw_val)) = args.iter().find(|(k, _)| *k == var_name) {
                    let is_one = matches!(locale, SupportedLocale::En)
                        && raw_val.trim().parse::<f64>().ok() == Some(1.0);
                    let category = if is_one { "one" } else { "other" };
                    if let Some(branch) = parse_plural_case(cases_body, category) {
                        let replaced = branch.replace('#', raw_val);
                        out.push_str(&format_template(locale, &replaced, args));
                        i = close_idx + 1;
                        continue;
                    }
                }
                out.push_str(&template[open_idx..=close_idx]);
                i = close_idx + 1;
                continue;
            }
        }
        let key = expr.trim();
        if let Some((_, value)) = args.iter().find(|(k, _)| *k == key) {
            out.push_str(value);
        } else {
            out.push_str(&template[open_idx..=close_idx]);
        }
        i = close_idx + 1;
    }
    out
}

/// Looks up `key` and substitutes named `{param}` placeholders and ICU-lite plural blocks.
pub fn tr_args(locale: SupportedLocale, key: &str, args: &[(&str, &str)]) -> String {
    let raw = tr(locale, key);
    format_template(locale, &raw, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_system_locale_matches_ts_variants_and_falls_back_to_en() {
        let cases: &[(&[&str], SupportedLocale)] = &[
            (&["zh-TW"], SupportedLocale::ZhTw),
            (&["zh-HK"], SupportedLocale::ZhTw),
            (&["zh-MO"], SupportedLocale::ZhTw),
            (&["zh-Hant"], SupportedLocale::ZhTw),
            (&["zh-Hant-TW"], SupportedLocale::ZhTw),
            (&["zh_TW.UTF-8@posix"], SupportedLocale::ZhTw),
            (&["zh"], SupportedLocale::ZhCn),
            (&["zh-CN"], SupportedLocale::ZhCn),
            (&["zh-SG"], SupportedLocale::ZhCn),
            (&["zh-Hans"], SupportedLocale::ZhCn),
            (&["zh-Hans-CN"], SupportedLocale::ZhCn),
            (&["zh_CN.UTF-8"], SupportedLocale::ZhCn),
            (&["ja"], SupportedLocale::Ja),
            (&["ja-JP"], SupportedLocale::Ja),
            (&["ja_JP.UTF-8"], SupportedLocale::Ja),
            (&["ko"], SupportedLocale::Ko),
            (&["ko-KR"], SupportedLocale::Ko),
            (&["ko_KR.UTF-8"], SupportedLocale::Ko),
            (&["en"], SupportedLocale::En),
            (&["en-US"], SupportedLocale::En),
            (&["en-GB"], SupportedLocale::En),
            (&["fr-FR", "ja-JP"], SupportedLocale::Ja),
            (&["fr-FR", "de-DE"], SupportedLocale::En),
            (&["C", "POSIX"], SupportedLocale::En),
            (&[], SupportedLocale::En),
        ];

        for (tags, expected) in cases {
            let owned: Vec<String> = tags.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(
                resolve_system_locale(&owned),
                *expected,
                "expected {tags:?} -> {expected:?}"
            );
        }
    }

    #[test]
    fn locale_mode_roundtrips_serde_and_preferences() {
        for (mode, wire) in [
            (LocaleMode::Auto, "auto"),
            (LocaleMode::ZhCn, "zh-CN"),
            (LocaleMode::ZhTw, "zh-TW"),
            (LocaleMode::Ja, "ja"),
            (LocaleMode::Ko, "ko"),
            (LocaleMode::En, "en"),
        ] {
            assert_eq!(mode.preference(), wire);
            assert_eq!(LocaleMode::from_preference(wire), mode);
            let encoded = serde_json::to_string(&mode).unwrap();
            assert_eq!(encoded, format!("\"{wire}\""));
            let decoded: LocaleMode = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, mode);
        }
        assert_eq!(LocaleMode::from_preference("fr-FR"), LocaleMode::Auto);
    }

    #[test]
    fn tr_and_tr_args_resolve_shell_keys_with_fallback_chain() {
        assert_eq!(tr(SupportedLocale::ZhCn, "shell.menu.edit"), "编辑");
        assert_eq!(tr(SupportedLocale::Ja, "shell.menu.edit"), "編集");
        assert_eq!(tr(SupportedLocale::En, "missing.shell.key"), "missing.shell.key");
        assert_eq!(
            tr_args(
                SupportedLocale::ZhCn,
                "shell.anomaly.socialAuthExpired.body",
                &[("platforms", "X / Reddit")]
            ),
            "以下平台登录态失效，自动采集已跳过：X / Reddit"
        );
    }

    #[test]
    fn tr_args_and_format_template_evaluate_icu_plurals() {
        let tpl = "Migrated {count, plural, one {# item} other {# items}} from {src}.";
        assert_eq!(
            format_template(
                SupportedLocale::En,
                tpl,
                &[("count", "1"), ("src", "old")]
            ),
            "Migrated 1 item from old."
        );
        assert_eq!(
            format_template(
                SupportedLocale::En,
                tpl,
                &[("count", "3"), ("src", "old")]
            ),
            "Migrated 3 items from old."
        );
        assert_eq!(
            format_template(
                SupportedLocale::En,
                tpl,
                &[("count", "0"), ("src", "old")]
            ),
            "Migrated 0 items from old."
        );
        assert_eq!(
            tr_args(SupportedLocale::En, "common.itemCount", &[("count", "1")]),
            "1 item"
        );
        assert_eq!(
            tr_args(SupportedLocale::En, "common.itemCount", &[("count", "3")]),
            "3 items"
        );
        assert_eq!(
            tr_args(SupportedLocale::ZhCn, "common.itemCount", &[("count", "1")]),
            "1 条"
        );
        assert_eq!(
            tr_args(SupportedLocale::ZhCn, "common.itemCount", &[("count", "3")]),
            "3 条"
        );
    }

    #[test]
    fn all_native_shell_keys_exist_and_are_non_empty_in_zh_cn() {
        let required = [
            "shell.menu.edit",
            "shell.menu.view",
            "shell.menu.window",
            "shell.menu.help",
            "shell.menu.settings",
            "shell.menu.quit",
            "shell.menu.navFeed",
            "shell.menu.navWiki",
            "shell.menu.navChat",
            "shell.menu.navStudio",
            "shell.menu.navProfile",
            "shell.menu.toggleSidebar",
            "shell.menu.openShortcuts",
            "shell.tray.open",
            "shell.tray.syncNow",
            "shell.tray.quit",
            "shell.exitConfirm.title",
            "shell.exitConfirm.message",
            "shell.exitConfirm.continueEditing",
            "shell.exitConfirm.discardAndQuit",
            "shell.anomaly.socialAuthExpired.title",
            "shell.anomaly.socialAuthExpired.body",
            "shell.anomaly.chromeOffline.title",
            "shell.anomaly.chromeOffline.body",
            "shell.anomaly.personaEvolveFailed.title",
            "shell.anomaly.llmDegraded.title",
            "shell.anomaly.llmAllDown.title",
            "shell.anomaly.rssSyncFailed.title",
            "shell.anomaly.activeSearchFailed.title",
            "shell.anomaly.bookmarkSyncFailed.title",
            "shell.anomaly.coldStartFailed.title",
            "shell.storage.subdir.config.label",
            "shell.storage.subdir.config.desc",
            "shell.storage.subdir.db.label",
            "shell.storage.subdir.db.desc",
            "shell.storage.subdir.wiki.label",
            "shell.storage.subdir.wiki.desc",
            "shell.storage.subdir.cache.label",
            "shell.storage.subdir.cache.desc",
            "shell.storage.subdir.media.label",
            "shell.storage.subdir.media.desc",
            "shell.storage.subdir.uploads.label",
            "shell.storage.subdir.uploads.desc",
            "shell.storage.subdir.exports.label",
            "shell.storage.subdir.exports.desc",
            "shell.storage.subdir.sessions.label",
            "shell.storage.subdir.sessions.desc",
            "shell.storage.subdir.filter-logs.label",
            "shell.storage.subdir.filter-logs.desc",
            "shell.storage.switched.moved",
            "shell.storage.switched.unmoved",
        ];
        for key in required {
            let val = tr(SupportedLocale::ZhCn, key);
            assert_ne!(val, key, "missing key in zh-CN/shell.json: {key}");
            assert!(!val.trim().is_empty(), "empty value in zh-CN/shell.json: {key}");
        }
    }

    #[test]
    fn active_locale_atomic_store_and_load_work() {
        let prev = active_locale();
        assert_eq!(set_active_locale(SupportedLocale::Ko), SupportedLocale::Ko);
        assert_eq!(active_locale(), SupportedLocale::Ko);
        assert_eq!(apply_locale_mode(LocaleMode::Ja), SupportedLocale::Ja);
        assert_eq!(active_locale(), SupportedLocale::Ja);
        set_active_locale(prev);
    }
}
