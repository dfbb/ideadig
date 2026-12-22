use crate::config::BrowserCookie;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

/// Internal CDP cookie payload carrying Chrome's optional CHIPS `partitionKey` field
/// without exposing `serde_json::Value` in the public `BrowserCookie` API.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RawCdpCookie {
    #[serde(flatten)]
    pub cookie: BrowserCookie,
    #[serde(default, rename = "partitionKey")]
    pub partition_key: Option<Value>,
}

/// Scope filter matching OpenCLI `matchesCookieDomain`: strips leading `.` on both sides and
/// checks exact match or subdomain suffix, so platform root `"douyin.com"` collects host-only
/// `"www.douyin.com"` cookies.
pub fn matches_cookie_domain(cookie_domain: &str, allowed_root_domain: &str) -> bool {
    let cookie = cookie_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let root = allowed_root_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    if cookie.is_empty() || root.is_empty() {
        return false;
    }
    is_same_or_subdomain(&cookie, &root)
}

/// RFC 6265 request-level host matching:
/// - Host-only cookies (no leading `.`) match only the exact host.
/// - Domain cookies (leading `.`) match the apex domain and any subdomain.
#[allow(dead_code)]
pub fn cookie_matches_host(cookie_domain: &str, request_host: &str) -> bool {
    let domain = cookie_domain.trim().to_ascii_lowercase();
    let host = request_host.trim().to_ascii_lowercase();
    if domain.is_empty() || host.is_empty() {
        return false;
    }
    if let Some(base) = domain.strip_prefix('.') {
        !base.is_empty() && is_same_or_subdomain(&host, base)
    } else {
        host == domain
    }
}

/// Filters raw CDP cookies by allowed platform root domains and expiry (`expires <= 0.0` = session).
pub fn filter_cookies_for_domains(
    cookies: &[BrowserCookie],
    domains: &[&str],
    now_unix: f64,
) -> Vec<BrowserCookie> {
    cookies
        .iter()
        .filter(|c| {
            if c.name.is_empty() || c.domain.is_empty() {
                return false;
            }
            if c.expires > 0.0 && c.expires <= now_unix {
                return false;
            }
            domains
                .iter()
                .any(|root| matches_cookie_domain(&c.domain, root))
        })
        .cloned()
        .collect()
}

/// Formats a `BrowserCookie` into `(origin_url, set_cookie_header)` honoring RFC 6265 host-only vs domain
/// rules and preserving persistent cookie expiry (`Max-Age`).
pub fn format_set_cookie_header(cookie: &BrowserCookie) -> (String, String) {
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    format_set_cookie_header_at(cookie, now_unix)
}

pub fn format_set_cookie_header_at(cookie: &BrowserCookie, now_unix: f64) -> (String, String) {
    let scheme = if cookie.secure { "https" } else { "http" };
    let host = cookie.domain.trim().trim_start_matches('.');
    let origin = format!("{scheme}://{host}");
    let path = if cookie.path.is_empty() {
        "/"
    } else {
        cookie.path.as_str()
    };
    let mut header = format!("{}={}; Path={path}", cookie.name, cookie.value);
    if cookie.domain.starts_with('.') {
        header.push_str(&format!("; Domain={}", cookie.domain));
    }
    if cookie.expires > 0.0 {
        let max_age = (cookie.expires - now_unix).floor() as i64;
        header.push_str(&format!("; Max-Age={}", max_age.max(0)));
    }
    if cookie.secure {
        header.push_str("; Secure");
    }
    if cookie.http_only {
        header.push_str("; HttpOnly");
    }
    (origin, header)
}

/// Filters raw CDP cookies (including Chrome CHIPS `partitionKey`) for `domains`:
/// - Drops third-party cross-site partitioned cookies (`hasCrossSiteAncestor == true` or
///   `topLevelSite` outside `domains`).
/// - Prefers unpartitioned cookies over same-site partitioned duplicates of `(domain, path, name)`.
pub(crate) fn filter_raw_cdp_cookies(
    raw: &[RawCdpCookie],
    domains: &[&str],
    now_unix: f64,
) -> Vec<BrowserCookie> {
    let mut unpartitioned = Vec::new();
    let mut same_site_partitioned = Vec::new();

    for entry in raw {
        let c = &entry.cookie;
        if c.name.is_empty() || c.domain.is_empty() {
            continue;
        }
        if c.expires > 0.0 && c.expires <= now_unix {
            continue;
        }
        if !domains
            .iter()
            .any(|root| matches_cookie_domain(&c.domain, root))
        {
            continue;
        }

        match entry.partition_key.as_ref() {
            None | Some(Value::Null) => unpartitioned.push(c.clone()),
            Some(pk) => {
                if is_same_site_partition_key(pk, domains) {
                    same_site_partitioned.push(c.clone());
                }
            }
        }
    }

    let mut seen: HashSet<(String, String, String)> = HashSet::with_capacity(unpartitioned.len());
    let mut out = Vec::with_capacity(unpartitioned.len() + same_site_partitioned.len());
    for c in unpartitioned {
        seen.insert(cookie_dedup_key(&c));
        out.push(c);
    }
    for c in same_site_partitioned {
        if seen.insert(cookie_dedup_key(&c)) {
            out.push(c);
        }
    }
    out
}

fn cookie_dedup_key(c: &BrowserCookie) -> (String, String, String) {
    (
        c.domain.trim().to_ascii_lowercase(),
        c.path.clone(),
        c.name.clone(),
    )
}

fn is_same_site_partition_key(pk: &Value, domains: &[&str]) -> bool {
    let site = match pk {
        Value::String(s) => s.as_str(),
        Value::Object(map) => {
            if map.get("hasCrossSiteAncestor").and_then(Value::as_bool) == Some(true) {
                return false;
            }
            match map.get("topLevelSite").and_then(Value::as_str) {
                Some(s) => s,
                None => return false,
            }
        }
        _ => return false,
    };
    let Ok(parsed) = url::Url::parse(site) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    domains.iter().any(|root| matches_cookie_domain(host, root))
}

fn is_same_or_subdomain(candidate: &str, root: &str) -> bool {
    candidate == root
        || (candidate.len() > root.len()
            && candidate.ends_with(root)
            && candidate.as_bytes()[candidate.len() - root.len() - 1] == b'.')
}
