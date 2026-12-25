use std::borrow::Cow;
use std::collections::HashSet;
use std::net::IpAddr;
use std::time::Duration;

use serde_json::Value;
use url::{Host, Url};

use crate::providers::builtin_providers;
use crate::types::{DiscoveredEndpoint, ProviderId};

pub const DISCOVERY_INDEX_URL: &str =
    "https://raw.githubusercontent.com/amardeeplakshkar/awesome-free-llm-apis/main/README.md";
pub const DISCOVERY_TTL_MS: u64 = 86_400_000;
pub const DISCOVERY_FAILURE_BACKOFF_MS: u64 = 3_600_000;
pub const MAX_DISCOVERED_ENDPOINTS: usize = 16;
pub const MAX_MODELS_PER_DISCOVERED_ENDPOINT: usize = 8;
pub const DISCOVERED_BASE_WEIGHT_CAP: f64 = 1.5;
pub const DISCOVERY_INDEX_TIMEOUT: Duration = Duration::from_secs(15);
pub const DISCOVERY_MODELS_TIMEOUT: Duration = Duration::from_secs(10);
pub const DISCOVERY_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
pub const SYNTHETIC_PROBE_PROMPT: &str = "Reply OK";
pub const SYNTHETIC_PROBE_MAX_TOKENS: u32 = 16;

const BLACKLIST_DOMAINS: &[&str] = &[
    "ovh.net",
    "llm7.io",
    "aichat.fyi",
    "github.com",
    "githubusercontent.com",
];

const BLACKLIST_LABELS: &[&str] = &["opencode", "openclaw", "pollinations"];

const DISALLOWED_HOST_SUFFIXES: &[&str] = &[
    ".local",
    ".internal",
    ".localhost",
    ".home.arpa",
    ".invalid",
    ".test",
];

const DISQUALIFY_SUBSTRINGS: &[&str] = &[
    "proof of work",
    "proof-of-work",
    "proxy.mjs",
    "captcha",
    "turnstile",
    "recaptcha",
    "hcaptcha",
    "waitlist",
    "credit card",
    "paid only",
    "not openai",
    "non-openai",
    "anthropic messages only",
    "no longer free",
    "discontinued",
    "defunct",
    "dead",
];

const KEYLESS_MARKERS: &[&str] = &[
    "no api key",
    "no key",
    "keyless",
    "no auth",
    "no registration",
    "no signup",
    "no sign-up",
    "without key",
    "without api key",
    "not required",
    "免注册",
    "免密钥",
    "无需 api key",
];

const OPENAI_MARKERS: &[&str] = &["openai", "chat/completions", "chat completions"];

/// Validated OpenAI-compatible candidate parsed from the public directory README.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryCandidate {
    pub id: ProviderId,
    pub host: String,
    pub base_url: String,
    pub chat_url: String,
    pub models_url: String,
}

fn contains_ascii_word(lower_text: &str, word: &str) -> bool {
    let h = lower_text.as_bytes();
    let n = word.as_bytes();
    if h.len() < n.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = lower_text[start..].find(word) {
        let pos = start + rel;
        let left_ok = pos == 0 || !h[pos - 1].is_ascii_alphanumeric();
        let right_pos = pos + n.len();
        let right_ok = right_pos == h.len() || !h[right_pos].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

const REQUIREMENT_DISQUALIFY_SUBSTRINGS: &[&str] = &[
    "api key required",
    "requires api key",
    "requires an api key",
    "key required",
    "requires key",
    "registration required",
    "requires registration",
    "sign up required",
    "signup required",
    "account required",
];

fn has_disqualified_text(lower_text: &str) -> bool {
    if contains_ascii_word(lower_text, "pow")
        || DISQUALIFY_SUBSTRINGS.iter().any(|k| lower_text.contains(k))
    {
        return true;
    }
    let scrubbed = lower_text
        .replace("no api key required", "")
        .replace("no key required", "")
        .replace("no registration required", "")
        .replace("no sign-up required", "")
        .replace("no signup required", "")
        .replace("no account required", "");
    REQUIREMENT_DISQUALIFY_SUBSTRINGS
        .iter()
        .any(|k| scrubbed.contains(k))
}

fn has_keyless_marker(lower_text: &str) -> bool {
    KEYLESS_MARKERS.iter().any(|k| lower_text.contains(k))
}

fn has_openai_marker(lower_text: &str) -> bool {
    OPENAI_MARKERS.iter().any(|k| lower_text.contains(k))
}

fn is_builtin_or_blacklisted_host(host: &str) -> bool {
    if host == "localhost"
        || !host.contains('.')
        || host.parse::<IpAddr>().is_ok()
        || DISALLOWED_HOST_SUFFIXES.iter().any(|s| host.ends_with(s))
    {
        return true;
    }
    if host
        .split('.')
        .any(|label| BLACKLIST_LABELS.contains(&label))
    {
        return true;
    }
    if BLACKLIST_DOMAINS
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
    {
        return true;
    }
    builtin_providers().iter().any(|spec| {
        Url::parse(spec.base_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case(host)))
            .unwrap_or(false)
    })
}

fn make_endpoint_id(host: &str, path: &str) -> ProviderId {
    let mut raw = String::from("discovered_");
    let mut last_underscore = true;
    for ch in host.chars().chain(std::iter::once('_')).chain(path.chars()) {
        if ch.is_ascii_alphanumeric() {
            raw.push(ch.to_ascii_lowercase());
            last_underscore = false;
        } else if !last_underscore {
            raw.push('_');
            last_underscore = true;
        }
    }
    while raw.ends_with('_') {
        raw.pop();
    }
    if raw.len() > 64 {
        raw.truncate(64);
        while raw.ends_with('_') {
            raw.pop();
        }
    }
    Cow::Owned(raw)
}

/// Validates and normalizes a candidate base URL, returning `None` if it violates policy.
pub fn normalize_candidate_base_url(raw_url: &str) -> Option<DiscoveryCandidate> {
    let trimmed = raw_url
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '<' | '>' | '"' | '\'' | ',' | ';' | ')' | ']'));
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    if parsed.port_or_known_default() != Some(443) {
        return None;
    }
    let Host::Domain(domain) = parsed.host()? else {
        return None;
    };
    let host = domain.trim_end_matches('.').to_ascii_lowercase();
    if is_builtin_or_blacklisted_host(&host) {
        return None;
    }

    let mut path = parsed.path().trim_end_matches('/');
    for suffix in ["/chat/completions", "/models"] {
        if let Some(stripped) = path.strip_suffix(suffix) {
            path = stripped.trim_end_matches('/');
        }
    }
    let base_url = format!("https://{host}:443{path}");
    let chat_url = format!("{base_url}/chat/completions");
    let models_url = format!("{base_url}/models");
    let id = make_endpoint_id(&host, path);
    Some(DiscoveryCandidate {
        id,
        host,
        base_url,
        chat_url,
        models_url,
    })
}

fn extract_http_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = text;
    while let Some(idx) = rest.find("https://").or_else(|| rest.find("http://")) {
        let slice = &rest[idx..];
        let end = slice
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '`' | '|' | ')' | ']' | '>' | '"' | '\'' | ',' | ';')
            })
            .unwrap_or(slice.len());
        let candidate = &slice[..end];
        if !candidate.is_empty() {
            urls.push(candidate.to_string());
        }
        rest = &slice[end..];
    }
    urls
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_table_separator(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) && c.contains('-')
        })
}

struct TableSchema {
    url_col: Option<usize>,
    auth_col: Option<usize>,
    openai_col: Option<usize>,
}

impl TableSchema {
    fn from_header(cells: &[String]) -> Self {
        let mut url_col = None;
        let mut auth_col = None;
        let mut openai_col = None;
        for (idx, cell) in cells.iter().enumerate() {
            let lower = cell.to_ascii_lowercase();
            if url_col.is_none()
                && (lower.contains("base url")
                    || lower.contains("endpoint")
                    || lower.contains("api url")
                    || lower == "url")
            {
                url_col = Some(idx);
            }
            if auth_col.is_none()
                && (lower.contains("key")
                    || lower.contains("auth")
                    || lower.contains("registration")
                    || lower.contains("signup")
                    || lower.contains("sign-up"))
            {
                auth_col = Some(idx);
            }
            if openai_col.is_none() && (lower.contains("openai") || lower.contains("compat")) {
                openai_col = Some(idx);
            }
        }
        Self {
            url_col,
            auth_col,
            openai_col,
        }
    }
}

fn auth_cell_allows_keyless(lower_cell: &str) -> bool {
    let trimmed = lower_cell.trim();
    trimmed == "none"
        || trimmed == "no"
        || trimmed == "n/a"
        || trimmed == "-"
        || trimmed == "free"
        || has_keyless_marker(trimmed)
}

fn openai_cell_is_compatible(lower_cell: &str) -> bool {
    let trimmed = lower_cell.trim();
    if trimmed == "no" || trimmed == "false" || trimmed.contains('✗') || trimmed.contains('❌') {
        return false;
    }
    trimmed == "yes"
        || trimmed == "true"
        || trimmed.contains('✓')
        || trimmed.contains('✅')
        || has_openai_marker(trimmed)
}

/// Parses strictly keyless, OpenAI Chat Completions-compatible candidates from the directory README.
pub fn parse_readme_candidates(markdown: &str) -> Vec<DiscoveryCandidate> {
    let mut out = Vec::new();
    let mut seen_base_urls = HashSet::new();
    let mut section_lower = String::new();
    let mut pending_header: Option<Vec<String>> = None;
    let mut table_schema: Option<TableSchema> = None;

    for raw_line in markdown.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            pending_header = None;
            table_schema = None;
            continue;
        }
        if line.starts_with('#') {
            section_lower = line.trim_start_matches('#').trim().to_ascii_lowercase();
            pending_header = None;
            table_schema = None;
            continue;
        }

        if line.starts_with('|') && line.contains('|') {
            let cells = split_table_row(line);
            if is_table_separator(&cells) {
                table_schema = pending_header
                    .take()
                    .map(|hdr| TableSchema::from_header(&hdr));
                continue;
            }
            let Some(ref schema) = table_schema else {
                pending_header = Some(cells);
                continue;
            };
            if has_disqualified_text(&section_lower) {
                continue;
            }
            let row_lower = line.to_ascii_lowercase();
            if has_disqualified_text(&row_lower) {
                continue;
            }

            let auth_ok = match schema.auth_col.and_then(|i| cells.get(i)) {
                Some(cell) => auth_cell_allows_keyless(&cell.to_ascii_lowercase()),
                None => has_keyless_marker(&row_lower) || has_keyless_marker(&section_lower),
            };
            if !auth_ok {
                continue;
            }

            let openai_ok = match schema.openai_col.and_then(|i| cells.get(i)) {
                Some(cell) => openai_cell_is_compatible(&cell.to_ascii_lowercase()),
                None => has_openai_marker(&row_lower) || has_openai_marker(&section_lower),
            };
            if !openai_ok {
                continue;
            }

            let raw_urls = match schema.url_col.and_then(|i| cells.get(i)) {
                Some(cell) => {
                    let from_col = extract_http_urls(cell);
                    if from_col.is_empty() {
                        extract_http_urls(line)
                    } else {
                        from_col
                    }
                }
                None => extract_http_urls(line),
            };
            for raw_url in raw_urls {
                if let Some(cand) = normalize_candidate_base_url(&raw_url)
                    && seen_base_urls.insert(cand.base_url.clone())
                {
                    out.push(cand);
                }
            }
            continue;
        }

        pending_header = None;
        table_schema = None;

        if line.starts_with("- ") || line.starts_with("* ") {
            if has_disqualified_text(&section_lower) {
                continue;
            }
            let line_lower = line.to_ascii_lowercase();
            if has_disqualified_text(&line_lower) {
                continue;
            }
            let auth_ok = has_keyless_marker(&line_lower) || has_keyless_marker(&section_lower);
            let openai_ok = has_openai_marker(&line_lower) || has_openai_marker(&section_lower);
            if !auth_ok || !openai_ok {
                continue;
            }
            for raw_url in extract_http_urls(line) {
                if let Some(cand) = normalize_candidate_base_url(&raw_url)
                    && seen_base_urls.insert(cand.base_url.clone())
                {
                    out.push(cand);
                }
            }
        }
    }

    out
}

fn is_free_model_entry(item: &Value, id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    if lower.contains(":free") || lower.contains("-free") || lower.contains("/free") {
        return true;
    }
    if let Some(pricing) = item.get("pricing") {
        let prompt_zero = pricing
            .get("prompt")
            .and_then(|v| {
                v.as_str()
                    .map(|s| s == "0" || s == "0.0")
                    .or_else(|| v.as_f64().map(|n| n == 0.0))
            })
            .unwrap_or(false);
        let completion_zero = pricing
            .get("completion")
            .and_then(|v| {
                v.as_str()
                    .map(|s| s == "0" || s == "0.0")
                    .or_else(|| v.as_f64().map(|n| n == 0.0))
            })
            .unwrap_or(false);
        if prompt_zero && completion_zero {
            return true;
        }
    }
    false
}

/// Extracts candidate model IDs from an OpenAI `/models` response body, preferring free models.
pub fn parse_discovered_models(body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let Some(items) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut free = Vec::new();
    let mut other = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let id = raw_id.trim();
        if id.is_empty() || id.contains('\0') {
            continue;
        }
        if !seen.insert(id.to_string()) {
            continue;
        }
        if is_free_model_entry(item, id) {
            free.push(id.to_string());
        } else {
            other.push(id.to_string());
        }
    }
    free.extend(other);
    free.truncate(MAX_MODELS_PER_DISCOVERED_ENDPOINT);
    free
}

/// Computes base routing weight for a discovered endpoint, strictly capped at `<= 1.5`.
pub fn discovered_base_weight(probe_latency_ms: f64) -> f64 {
    let lat = if probe_latency_ms.is_finite() && probe_latency_ms > 0.0 {
        probe_latency_ms.max(1_000.0)
    } else {
        10_000.0
    };
    ((1_000.0 / lat) * DISCOVERED_BASE_WEIGHT_CAP).clamp(0.5, DISCOVERED_BASE_WEIGHT_CAP)
}

/// Sorts active discovered endpoints by ascending probe latency and retains at most 16.
pub fn select_top_discovered(endpoints: &mut Vec<DiscoveredEndpoint>) {
    endpoints.sort_by(|a, b| {
        a.probe_latency_ms
            .total_cmp(&b.probe_latency_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    endpoints.truncate(MAX_DISCOVERED_ENDPOINTS);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    #[test]
    fn parses_keyless_openai_table_and_bullet_entries_and_rejects_disallowed() {
        let readme = r#"
# Awesome Free LLM APIs

## Free APIs

| Provider | Base URL | API Key | Notes |
| --- | --- | --- | --- |
| CleanOne | `https://api.clean-one.example/v1` | No API key required | OpenAI compatible chat completions, powered by community |
| CleanFull | https://api.clean-full.example/api/v1/chat/completions | None (no registration) | OpenAI-compatible |
| WithDocs ([Docs](https://docs.with-docs.example/guide)) | https://api.with-docs.example/v1 | Keyless | OpenAI compatible |
| NeedsKey | https://api.needs-key.example/v1 | API key required | OpenAI compatible |
| NeedsReg | https://api.needs-reg.example/v1 | Free tier (registration required) | OpenAI compatible |
| PowEntry | https://api.pow.example/v1 | No API key (PoW challenge) | OpenAI compatible |
| ProofOfWork | https://api.proofwork.example/v1 | No key, proof-of-work | OpenAI compatible |
| ProxyMjs | https://api.proxy.example/v1 | No key (run proxy.mjs) | OpenAI compatible |
| CaptchaEntry | https://api.captcha.example/v1 | No key (CAPTCHA) | OpenAI compatible |
| NonOpenAi | https://api.non-openai.example/v1 | No API key | Anthropic Messages only |
| PlainHttp | http://api.plain.example/v1 | No API key | OpenAI compatible |
| BareIpv4 | https://8.8.8.8/v1 | No API key | OpenAI compatible |
| BareIpv6 | https://[2606:2800:220:1:248:1893:25c8:1946]/v1 | No API key | OpenAI compatible |
| LocalHost | https://localhost/v1 | No API key | OpenAI compatible |
| DotLocal | https://box.local/v1 | No API key | OpenAI compatible |
| DotInternal | https://svc.internal/v1 | No API key | OpenAI compatible |
| CustomPort | https://api.port.example:8443/v1 | No API key | OpenAI compatible |
| BuiltinFreeAi | https://api.free.ai/v1 | No API key | OpenAI compatible |
| BuiltinGrex | https://www.grexlabs.in/api/v1 | No API key | OpenAI compatible |
| BuiltinKilo | https://ai-gateway.kilo.ai/api/v1 | No API key | OpenAI compatible |
| BuiltinBlockRun | https://blockrun.ai/api/v1 | No API key | OpenAI compatible |
| BuiltinFlop | https://api.flopmesh.com/v1 | No API key | OpenAI compatible |
| BuiltinHorde | https://oai.aihorde.net/v1 | No API key | OpenAI compatible |
| BuiltinPoll | https://text.pollinations.ai/openai | No API key | OpenAI compatible |
| BlackOpencode | https://api.opencode.ai/v1 | No API key | OpenAI compatible |
| BlackOpenclaw | https://api.openclaw.ai/v1 | No API key | OpenAI compatible |
| BlackPollinations | https://gen.pollinations.ai/v1 | No API key | OpenAI compatible |
| BlackOvh | https://oai.endpoints.kepler.ai.cloud.ovh.net/v1 | No API key | OpenAI compatible |
| BlackLlm7 | https://api.llm7.io/v1 | No API key | OpenAI compatible |
| BlackAichat | https://api.aichat.fyi/v1 | No API key | OpenAI compatible |

## No Registration OpenAI Compatible Endpoints

- **BulletOne**: https://api.bullet-one.example/v1 — keyless OpenAI chat completions endpoint
- **BulletHttp**: http://api.bullet-http.example/v1 — keyless OpenAI chat completions endpoint
- **BulletDup**: https://api.clean-one.example/v1/chat/completions — duplicate should collapse

## Discontinued / Dead

- **DeadOne**: https://api.dead.example/v1 — no API key, OpenAI compatible
"#;

        let got = parse_readme_candidates(readme);
        let base_urls: Vec<&str> = got.iter().map(|c| c.base_url.as_str()).collect();
        assert_eq!(
            base_urls,
            vec![
                "https://api.clean-one.example:443/v1",
                "https://api.clean-full.example:443/api/v1",
                "https://api.with-docs.example:443/v1",
                "https://api.bullet-one.example:443/v1",
            ]
        );
    }

    #[test]
    fn prefers_url_column_and_parses_explicit_443() {
        let readme = r#"
| Provider | Website | API Base URL | Auth | Compatibility |
| --- | --- | --- | --- | --- |
| GoodApi | [Home](https://good.example/home) | https://api.good.example:443/v1/models | None | OpenAI |
"#;
        let got = parse_readme_candidates(readme);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].base_url, "https://api.good.example:443/v1");
        assert_eq!(
            got[0].chat_url,
            "https://api.good.example:443/v1/chat/completions"
        );
        assert_eq!(got[0].models_url, "https://api.good.example:443/v1/models");
    }

    #[test]
    fn model_parser_prefers_free_models_and_skips_invalid_ids() {
        let body = br#"{
            "data": [
                {"id": ""},
                {"id": "paid-pro-model"},
                {"id": "bad\u0000id"},
                {"id": "llama-3:free"},
                {"id": "qwen-free"}
            ]
        }"#;
        let models = parse_discovered_models(body);
        assert_eq!(models, vec!["llama-3:free", "qwen-free", "paid-pro-model"]);
    }

    #[test]
    fn top_16_sorted_by_latency_and_weight_capped_at_1_5() {
        let mut endpoints: Vec<DiscoveredEndpoint> = (0..20)
            .rev()
            .map(|i| DiscoveredEndpoint {
                id: Cow::Owned(format!("discovered_ep_{i}")),
                base_url: format!("https://ep-{i}.example:443/v1"),
                chat_url: format!("https://ep-{i}.example:443/v1/chat/completions"),
                models_url: format!("https://ep-{i}.example:443/v1/models"),
                models: vec!["free-m".to_string()],
                base_weight: discovered_base_weight((i as f64 + 1.0) * 100.0),
                probe_latency_ms: (i as f64 + 1.0) * 100.0,
                discovered_at_ms: 1_000,
                supports_tools: false,
            })
            .collect();
        select_top_discovered(&mut endpoints);
        assert_eq!(endpoints.len(), 16);
        assert_eq!(endpoints[0].id.as_ref(), "discovered_ep_0");
        assert_eq!(endpoints[15].id.as_ref(), "discovered_ep_15");
        for ep in &endpoints {
            assert!(ep.base_weight > 0.0 && ep.base_weight <= DISCOVERED_BASE_WEIGHT_CAP);
        }
    }
}
