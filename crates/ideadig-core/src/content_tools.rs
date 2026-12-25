//! Background enrichment tools for Content Profiles (`web_search`, `history_search`).

use std::collections::HashMap;
use std::sync::OnceLock;

use chrono::{Duration, Local, NaiveDate};
use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::db::Database;
use crate::local_ranker::{Bm25FCorpus, LocalRankCandidate, add_weighted_tokens};
use crate::wiki::WikiStore;

const DUCKDUCKGO_HTML_URL: &str = "https://html.duckduckgo.com/html/";
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_TOOL_HITS: usize = 3;
const MAX_TEXT_CHARS: usize = 300;
const HISTORY_CANDIDATE_LIMIT: usize = 400;
const DEFAULT_HISTORY_DAYS: u32 = 90;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolHit {
    pub title: String,
    pub url: String,
    pub text: String,
}

/// Runs a lightweight DuckDuckGo HTML search and returns up to 3 cleaned hits.
/// Never fails hard: returns an empty vec on HTTP, status, or parse errors.
pub async fn web_search(http: &reqwest::Client, query: &str) -> Vec<ToolHit> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("q", q)
        .finish();
    let Ok(resp) = http
        .post(DUCKDUCKGO_HTML_URL)
        .header(reqwest::header::USER_AGENT, BROWSER_USER_AGENT)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body)
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(html) = resp.text().await else {
        return Vec::new();
    };
    parse_duckduckgo_html(&html)
}

/// Extracts up to 3 search results from DuckDuckGo's HTML endpoint, decoding `uddg=` redirect
/// links, stripping HTML tags and entities, and truncating snippet text to 300 chars.
pub fn parse_duckduckgo_html(html: &str) -> Vec<ToolHit> {
    static RESULT_LINK_RE: OnceLock<Regex> = OnceLock::new();
    static HREF_RE: OnceLock<Regex> = OnceLock::new();
    static SNIPPET_RE: OnceLock<Regex> = OnceLock::new();

    let result_link_re = RESULT_LINK_RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b([^>]*\bclass=["'][^"']*\bresult__a\b[^"']*["'][^>]*)>(.*?)</a>"#)
            .expect("valid result__a regex")
    });
    let href_re = HREF_RE.get_or_init(|| {
        Regex::new(r#"(?is)\bhref\s*=\s*["']([^"']+)["']"#).expect("valid href regex")
    });
    let snippet_re = SNIPPET_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)<(?:a|div|span)\b[^>]*\bclass=["'][^"']*\bresult__snippet\b[^"']*["'][^>]*>(.*?)</(?:a|div|span)>"#,
        )
        .expect("valid result__snippet regex")
    });

    let link_matches: Vec<_> = result_link_re.captures_iter(html).collect();
    let mut hits = Vec::with_capacity(MAX_TOOL_HITS);

    for (idx, caps) in link_matches.iter().enumerate() {
        if hits.len() >= MAX_TOOL_HITS {
            break;
        }
        let Some(full_match) = caps.get(0) else {
            continue;
        };
        let attrs = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let raw_title = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let Some(raw_href) = href_re
            .captures(attrs)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
        else {
            continue;
        };
        let url = decode_ddg_url(&decode_html_entities(raw_href));
        let title = clean_html_text(raw_title);
        if url.is_empty() || title.is_empty() {
            continue;
        }

        let section_start = full_match.end();
        let section_end = link_matches
            .get(idx + 1)
            .and_then(|next| next.get(0))
            .map(|m| m.start())
            .unwrap_or(html.len());
        let snippet_raw = html
            .get(section_start..section_end)
            .and_then(|slice| snippet_re.captures(slice))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .unwrap_or("");
        let text = truncate_chars(&clean_html_text(snippet_raw), MAX_TEXT_CHARS);

        hits.push(ToolHit { title, url, text });
    }

    hits
}

/// Searches prior recommended/bookmarked feed items (via BM25F) and optionally the LLM Wiki,
/// interleaving the top matches up to 3 hits total.
pub fn history_search(
    db: &Database,
    wiki: Option<&WikiStore>,
    query: &str,
    days: u32,
    item_date: &str,
    item_url: &str,
) -> Vec<ToolHit> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let clamped_days = if days == 0 {
        DEFAULT_HISTORY_DAYS
    } else {
        days.clamp(1, 365)
    };
    let base_date = NaiveDate::parse_from_str(item_date.trim(), "%Y-%m-%d")
        .unwrap_or_else(|_| Local::now().date_naive());
    let before_date = base_date.format("%Y-%m-%d").to_string();
    let since_date = (base_date - Duration::days(i64::from(clamped_days)))
        .format("%Y-%m-%d")
        .to_string();

    let feed_hits = search_feed_history(db, q, &before_date, &since_date, item_url.trim());
    let wiki_hits = wiki
        .and_then(|store| store.search(q, None, MAX_TOOL_HITS).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|hit| ToolHit {
            title: hit.title,
            url: format!("wiki://{}", hit.slug),
            text: truncate_chars(hit.excerpt.as_deref().unwrap_or(""), MAX_TEXT_CHARS),
        })
        .collect::<Vec<_>>();

    interleave_hits(feed_hits, wiki_hits, MAX_TOOL_HITS)
}

fn search_feed_history(
    db: &Database,
    query: &str,
    before_date: &str,
    since_date: &str,
    exclude_url: &str,
) -> Vec<ToolHit> {
    let candidates = db
        .list_history_candidates(before_date, since_date, exclude_url, HISTORY_CANDIDATE_LIMIT)
        .unwrap_or_default();
    if candidates.is_empty() {
        return Vec::new();
    }

    let rank_candidates: Vec<LocalRankCandidate> = candidates
        .iter()
        .map(|c| LocalRankCandidate {
            item_id: c.id.clone(),
            platform: String::new(),
            author: None,
            title: c.title.clone(),
            content: c.text.clone(),
            cluster_size: 1,
            is_bookmark: false,
        })
        .collect();
    let corpus = Bm25FCorpus::build(&rank_candidates);
    let mut query_terms: HashMap<String, f64> = HashMap::new();
    add_weighted_tokens(&mut query_terms, query, 1.0);
    if query_terms.is_empty() {
        return Vec::new();
    }

    let mut scored: Vec<(usize, f64)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, _)| {
            let score = corpus.score_norm(idx, &query_terms);
            (score > 0.0).then_some((idx, score))
        })
        .collect();
    scored.sort_by(|(ia, sa), (ib, sb)| {
        sb.total_cmp(sa)
            .then_with(|| candidates[*ib].feed_date.cmp(&candidates[*ia].feed_date))
            .then_with(|| candidates[*ia].id.cmp(&candidates[*ib].id))
    });

    scored
        .into_iter()
        .take(MAX_TOOL_HITS)
        .map(|(idx, _)| {
            let c = &candidates[idx];
            ToolHit {
                title: format!("[{}] {}", c.feed_date, c.title),
                url: c.url.clone(),
                text: truncate_chars(&c.text, MAX_TEXT_CHARS),
            }
        })
        .collect()
}

fn interleave_hits(feed_hits: Vec<ToolHit>, wiki_hits: Vec<ToolHit>, limit: usize) -> Vec<ToolHit> {
    let mut out = Vec::with_capacity(limit);
    let mut feed_iter = feed_hits.into_iter();
    let mut wiki_iter = wiki_hits.into_iter();
    while out.len() < limit {
        match (feed_iter.next(), wiki_iter.next()) {
            (None, None) => break,
            (Some(f), Some(w)) => {
                out.push(f);
                if out.len() < limit {
                    out.push(w);
                }
            }
            (Some(f), None) => out.push(f),
            (None, Some(w)) => out.push(w),
        }
    }
    out
}

fn decode_ddg_url(href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://duckduckgo.com{trimmed}")
    } else {
        trimmed.to_owned()
    };
    if let Ok(parsed) = Url::parse(&normalized) {
        if let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "uddg") {
            let decoded = target.trim();
            if !decoded.is_empty() {
                return decoded.to_owned();
            }
        }
    }
    normalized
}

fn clean_html_text(raw: &str) -> String {
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"(?is)<[^>]+>").expect("valid tag regex"));
    let stripped = tag_re.replace_all(raw, " ");
    let decoded = decode_html_entities(&stripped);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_html_entities(input: &str) -> String {
    static NUMERIC_ENTITY_RE: OnceLock<Regex> = OnceLock::new();
    let num_re = NUMERIC_ENTITY_RE
        .get_or_init(|| Regex::new(r"&#(x[0-9a-fA-F]+|[0-9]+);").expect("valid entity regex"));

    let with_numeric = num_re.replace_all(input, |caps: &regex::Captures<'_>| {
        let raw = &caps[1];
        let code = if let Some(hex) = raw.strip_prefix('x').or_else(|| raw.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            raw.parse::<u32>().ok()
        };
        code.and_then(char::from_u32)
            .map(|ch| ch.to_string())
            .unwrap_or_else(|| caps[0].to_owned())
    });

    with_numeric
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{FeedEnrichmentUpdate, NewFeedItem};

    #[test]
    fn test_parse_duckduckgo_html_extracts_top_three_and_decodes_uddg() {
        let long_snippet = "A".repeat(360);
        let html = format!(
            r##"
            <div class="result">
              <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fone%3Fa%3D1%26b%3D2&amp;rut=1">First <b>Result</b> &amp; Co</a>
              <a class="result__snippet" href="#">Snippet <b>one</b> &quot;quoted&quot; {long_snippet}</a>
            </div>
            <div class="result">
              <a href="https://example.org/two" class="result__a">Second Result</a>
              <div class="result__snippet">Snippet two &#39;ok&#39;</div>
            </div>
            <div class="result">
              <a class="result__a" href="/l/?uddg=https%3A%2F%2Fexample.net%2Fthree">Third Result</a>
              <span class="result__snippet">Snippet three</span>
            </div>
            <div class="result">
              <a class="result__a" href="https://example.com/four">Fourth Ignored</a>
              <a class="result__snippet">Should not appear</a>
            </div>
            "##
        );

        let hits = parse_duckduckgo_html(&html);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].title, "First Result & Co");
        assert_eq!(hits[0].url, "https://example.com/one?a=1&b=2");
        assert_eq!(hits[0].text.chars().count(), 300);
        assert!(hits[0].text.starts_with("Snippet one \"quoted\""));

        assert_eq!(hits[1].title, "Second Result");
        assert_eq!(hits[1].url, "https://example.org/two");
        assert_eq!(hits[1].text, "Snippet two 'ok'");

        assert_eq!(hits[2].title, "Third Result");
        assert_eq!(hits[2].url, "https://example.net/three");
        assert_eq!(hits[2].text, "Snippet three");
    }

    #[test]
    fn test_history_search_excludes_same_day_future_and_current_url() {
        let db = Database::open_in_memory().expect("db");
        let past_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "h-past".to_owned(),
                canonical_url: "https://example.com/past-sqlite".to_owned(),
                title: "SQLite WAL concurrency deep dive".to_owned(),
                platform: "rss".to_owned(),
                raw_text: "Details about SQLite WAL locking".to_owned(),
                is_recommended: Some(true),
                feed_date: Some("2026-12-20".to_owned()),
                ..Default::default()
            })
            .expect("past")
            .item_id()
            .to_owned();
        db.update_feed_item_enrichment(
            &past_id,
            &FeedEnrichmentUpdate {
                summary_one_liner: Some("SQLite WAL transaction notes".to_owned()),
                ..Default::default()
            },
        )
        .expect("enrich");

        // Same day — excluded.
        db.upsert_feed_item(&NewFeedItem {
            external_id: "h-same".to_owned(),
            canonical_url: "https://example.com/same-sqlite".to_owned(),
            title: "SQLite WAL same day".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(true),
            feed_date: Some("2026-12-24".to_owned()),
            ..Default::default()
        })
        .expect("same");
        // Future date — excluded.
        db.upsert_feed_item(&NewFeedItem {
            external_id: "h-future".to_owned(),
            canonical_url: "https://example.com/future-sqlite".to_owned(),
            title: "SQLite WAL future".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(true),
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .expect("future");
        // Current URL — excluded.
        db.upsert_feed_item(&NewFeedItem {
            external_id: "h-self".to_owned(),
            canonical_url: "https://example.com/current-sqlite".to_owned(),
            title: "SQLite WAL self".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(true),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("self");

        let hits = history_search(
            &db,
            None,
            "SQLite WAL",
            0, // defaults to 90 days
            "2026-12-24",
            "https://example.com/current-sqlite",
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "[2026-12-20] SQLite WAL concurrency deep dive");
        assert_eq!(hits[0].url, "https://example.com/past-sqlite");
        assert_eq!(hits[0].text, "SQLite WAL transaction notes");
    }
}
