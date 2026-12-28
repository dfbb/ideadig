use crate::RawFeedItem;
use crate::error::ConnectorError;
use crate::media::{resolve_against_base, should_skip_image_url};
use htmd::element_handler::{Context, Handlers};
use htmd::node::{Node, NodeType};
use regex::Regex;
use reqwest::StatusCode;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

pub const ARXIV_HTML_CONCURRENCY: usize = 4;
pub const ARXIV_HTML_TIMEOUT_SECS: u64 = 20;
pub const MAX_INLINE_RSS_ARXIV_HTML_ITEMS: usize = 25;

fn re_multi_blank() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\n(?:[ \t]*\n){2,}").unwrap())
}

fn re_bare_arxiv_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:\d{4}\.\d{4,5}|[a-z-]+(?:\.[a-z]{2})?/\d{7})(?:v\d+)?$").unwrap()
    })
}

/// Returns true when `raw_url` points to an `arxiv.org` or `*.arxiv.org` URL.
pub fn is_arxiv_url(raw_url: &str) -> bool {
    Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| h == "arxiv.org" || h.ends_with(".arxiv.org"))
}

/// Resolves an arXiv paper URL (`/abs/<id>`, `/pdf/<id>.pdf`, `/html/<id>`) or identifier
/// (`oai:arXiv.org:<id>`, `arXiv:<id>`, bare `<id>`) to its HTML full-text URL
/// (`https://arxiv.org/html/<id>`).
pub fn arxiv_html_url(raw_url_or_id: &str) -> Option<String> {
    arxiv_html_url_with_mode(raw_url_or_id, false)
}

pub(crate) fn arxiv_html_url_with_mode(
    raw_url_or_id: &str,
    allow_custom_origin: bool,
) -> Option<String> {
    let trimmed = raw_url_or_id.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("oai:arxiv.org:") {
        let id = trim_arxiv_id(&trimmed["oai:arxiv.org:".len()..])?;
        return Some(format!("https://arxiv.org/html/{id}"));
    }
    if lower.starts_with("arxiv:") {
        let id = trim_arxiv_id(&trimmed["arxiv:".len()..])?;
        return Some(format!("https://arxiv.org/html/{id}"));
    }

    if !trimmed.contains("://") {
        let candidate = trim_arxiv_id(trimmed)?;
        if re_bare_arxiv_id().is_match(&candidate) {
            return Some(format!("https://arxiv.org/html/{candidate}"));
        }
        return None;
    }

    let mut parsed = Url::parse(trimmed).ok()?;
    let is_arxiv_host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .is_some_and(|h| h == "arxiv.org" || h.ends_with(".arxiv.org"));

    if !is_arxiv_host && !allow_custom_origin {
        return None;
    }

    let path = parsed.path();
    let raw_id = if let Some(rest) = path.strip_prefix("/abs/") {
        rest
    } else if let Some(rest) = path.strip_prefix("/pdf/") {
        rest
    } else {
        path.strip_prefix("/html/")?
    };

    let paper_id = trim_arxiv_id(raw_id)?;
    if is_arxiv_host {
        Some(format!("https://arxiv.org/html/{paper_id}"))
    } else {
        parsed.set_path(&format!("/html/{paper_id}"));
        parsed.set_query(None);
        parsed.set_fragment(None);
        Some(parsed.to_string())
    }
}

fn trim_arxiv_id(raw: &str) -> Option<String> {
    let mut s = raw.trim().trim_matches('/');
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.ends_with(".pdf") {
        s = &s[..s.len() - 4];
    } else if lower.ends_with(".html") {
        s = &s[..s.len() - 5];
    }
    let s = s.trim_matches('/');
    if s.is_empty() || !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/'))
    {
        return None;
    }
    Some(s.to_string())
}

/// Fetches `https://arxiv.org/html/<id>` and converts the LaTeXML document to clean Markdown.
/// Returns `Ok(None)` when the paper has no HTML version (e.g. HTTP 404 or non-LaTeXML landing page).
pub async fn fetch_arxiv_html_markdown(
    client: &reqwest::Client,
    url_or_id: &str,
) -> Result<Option<String>, ConnectorError> {
    fetch_arxiv_html_markdown_with_mode(client, url_or_id, false).await
}

pub(crate) async fn fetch_arxiv_html_markdown_with_mode(
    client: &reqwest::Client,
    url_or_id: &str,
    allow_custom_origin: bool,
) -> Result<Option<String>, ConnectorError> {
    let Some(html_url) = arxiv_html_url_with_mode(url_or_id, allow_custom_origin) else {
        return Ok(None);
    };

    let resp = client
        .get(&html_url)
        .timeout(Duration::from_secs(ARXIV_HTML_TIMEOUT_SECS))
        .send()
        .await?;

    let status = resp.status();
    if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(ConnectorError::HttpStatus {
            url: html_url,
            status: status.as_u16(),
        });
    }

    let final_url = resp.url().to_string();
    let body = resp.text().await?;
    Ok(arxiv_html_to_markdown(&body, &final_url))
}

/// Directly populates `content` of arXiv items with their `https://arxiv.org/html/<id>` Markdown
/// full text (bounded concurrency, graceful fallback to existing abstract on 404 or parse miss).
///
/// When `max_inline` is `Some(cap)` (used for large RSS category feeds), at most `cap` arXiv items
/// are fetched inline and any remaining arXiv items keep `needs_full_text = true` for Stage 2c.
pub async fn enrich_arxiv_items_with_html(
    client: &reqwest::Client,
    items: &mut [RawFeedItem],
    max_inline: Option<usize>,
) {
    let mut targets: Vec<(usize, String, bool)> = Vec::new();
    for (idx, item) in items.iter_mut().enumerate() {
        let is_arxiv_platform = item.platform.eq_ignore_ascii_case("arxiv");
        let is_arxiv_item =
            is_arxiv_platform || is_arxiv_url(&item.url) || is_arxiv_url(&item.external_id);
        if !is_arxiv_item {
            continue;
        }

        let allow_custom = is_arxiv_platform;
        let candidate = arxiv_html_url_with_mode(&item.url, allow_custom)
            .or_else(|| arxiv_html_url_with_mode(&item.external_id, allow_custom));
        let Some(html_url) = candidate else {
            item.needs_full_text = false;
            continue;
        };

        if max_inline.is_some_and(|cap| targets.len() >= cap) {
            item.needs_full_text = true;
            continue;
        }
        targets.push((idx, html_url, allow_custom));
    }

    if targets.is_empty() {
        return;
    }

    let sem = Arc::new(Semaphore::new(ARXIV_HTML_CONCURRENCY));
    let mut set = JoinSet::new();
    for (idx, html_url, allow_custom) in targets {
        let sem = Arc::clone(&sem);
        let client = client.clone();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await.ok();
            let res = fetch_arxiv_html_markdown_with_mode(&client, &html_url, allow_custom).await;
            (idx, html_url, res)
        });
    }

    while let Some(joined) = set.join_next().await {
        let Ok((idx, html_url, res)) = joined else {
            continue;
        };
        let item = &mut items[idx];
        match res {
            Ok(Some(markdown)) if !markdown.trim().is_empty() => {
                item.content = markdown;
                item.needs_full_text = false;
            }
            Ok(_) => {
                tracing::debug!(url = %html_url, "arXiv HTML version unavailable; keeping abstract");
                item.needs_full_text = false;
            }
            Err(err) => {
                tracing::warn!(url = %html_url, error = %err, "arXiv HTML fetch failed; falling back to abstract");
                item.needs_full_text = false;
            }
        }
    }
}

/// Converts an arXiv LaTeXML (`ltx_document`) HTML page into clean academic Markdown.
/// Returns `None` if `raw_html` does not contain an arXiv LaTeXML paper container.
pub fn arxiv_html_to_markdown(raw_html: &str, page_url: &str) -> Option<String> {
    let trimmed = raw_html.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parser = htmd::HtmlToMarkdown::new();
    let tree = parser.html_to_tree(trimmed).ok()?;
    let root = tree.root();

    let effective_base: Arc<str> = root
        .find(|n| n.tag_name() == Some("base"))
        .and_then(|n| n.attr("href").map(|s| s.to_string()))
        .and_then(|href| resolve_against_base(&href, Some(page_url)))
        .unwrap_or_else(|| page_url.to_string())
        .into();

    let article = root
        .find(|n| n.tag_name() == Some("article") && has_class(n, "ltx_document"))
        .or_else(|| {
            root.find(|n| {
                matches!(n.tag_name(), Some("article" | "div" | "main"))
                    && (has_class(n, "ltx_document") || has_class(n, "ltx_page_content"))
            })
        })?;

    let base_for_img = Arc::clone(&effective_base);
    let base_for_link = Arc::clone(&effective_base);

    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "head", "script", "style", "noscript", "iframe", "object", "embed", "svg", "nav",
            "button", "form", "footer",
        ])
        .add_handler(
            vec!["h1", "h2", "h3", "h4", "h5", "h6"],
            |handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                if is_ltx_error(element.node) {
                    return Some(String::new().into());
                }
                if element.tag == "h1" && has_class(element.node, "ltx_title_document") {
                    return Some(String::new().into());
                }
                if has_class(element.node, "ltx_title_abstract") {
                    return Some("\n\n## Abstract\n\n".into());
                }
                let text = normalize_inline_ws(
                    &handlers.walk_children_content(element.node, Context::INLINE),
                );
                if text.is_empty() {
                    return Some(String::new().into());
                }
                let level = match element.tag {
                    "h1" => "#",
                    "h2" => "##",
                    "h3" => "###",
                    "h4" => "####",
                    "h5" => "#####",
                    _ => "######",
                };
                Some(format!("\n\n{level} {text}\n\n").into())
            },
        )
        .add_handler(
            vec!["math"],
            |_handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                let tex = extract_math_tex(element.node);
                if tex.is_empty() {
                    return Some(String::new().into());
                }
                let is_block = element
                    .node
                    .attr("display")
                    .is_some_and(|d| d.eq_ignore_ascii_case("block"))
                    && !element.context.is_inline();
                if is_block {
                    Some(format!("\n\n$$\n{tex}\n$$\n\n").into())
                } else {
                    let inline = normalize_inline_ws(&tex);
                    Some(format!("${inline}$").into())
                }
            },
        )
        .add_handler(
            vec!["table"],
            |handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                if is_equation_table(element.node) {
                    return Some(render_equation_table(element.node).into());
                }
                Some(render_gfm_table(handlers, element.node).into())
            },
        )
        .add_handler(
            vec!["img"],
            move |_handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                let mut alt = element
                    .node
                    .attr("alt")
                    .map(|s| normalize_inline_ws(&s))
                    .unwrap_or_default();
                if alt == "[LOGO]" || has_class(element.node, "ltx_logo") {
                    return Some(String::new().into());
                }
                let width = element
                    .node
                    .attr("width")
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                let height = element
                    .node
                    .attr("height")
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                if matches!(width.as_str(), "0" | "1") || matches!(height.as_str(), "0" | "1") {
                    return Some(String::new().into());
                }

                let resolved = ["data-original", "data-src", "src"]
                    .into_iter()
                    .find_map(|attr| {
                        element
                            .node
                            .attr(attr)
                            .and_then(|u| resolve_against_base(&u, Some(&base_for_img)))
                    })
                    .filter(|u| !should_skip_image_url(u) && !u.contains("static.arxiv.org/"));

                let Some(url) = resolved else {
                    return Some(String::new().into());
                };

                if alt.eq_ignore_ascii_case("Refer to caption") {
                    alt.clear();
                } else {
                    alt = alt.replace(['[', ']'], "");
                }
                Some(format!("\n\n![{alt}]({url})\n\n").into())
            },
        )
        .add_handler(
            vec!["a"],
            move |handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                if is_ltx_error(element.node) {
                    return Some(String::new().into());
                }
                let label = normalize_inline_ws(
                    &handlers.walk_children_content(element.node, Context::INLINE),
                );
                if label.is_empty() {
                    return Some(String::new().into());
                }
                let Some(href) = element.node.attr("href") else {
                    return Some(label.into());
                };
                let href_trimmed = href.trim();
                if href_trimmed.is_empty() || href_trimmed.starts_with('#') {
                    return Some(label.into());
                }
                if let Some(resolved) = resolve_against_base(href_trimmed, Some(&base_for_link))
                    && (resolved.starts_with("http://") || resolved.starts_with("https://"))
                {
                    let clean_label = label.replace(['[', ']'], "");
                    let display = if clean_label.is_empty() {
                        &label
                    } else {
                        &clean_label
                    };
                    Some(format!("[{display}]({resolved})").into())
                } else {
                    Some(label.into())
                }
            },
        )
        .add_handler(
            vec!["span"],
            |handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                if is_ltx_error(element.node)
                    || has_class(element.node, "ltx_bib_cited")
                    || has_class(element.node, "ltx_page_footer")
                {
                    return Some(String::new().into());
                }
                if has_class(element.node, "ltx_role_footnote") {
                    let note = element
                        .node
                        .find(|n| has_class(n, "ltx_note_content"))
                        .map(|n| {
                            normalize_inline_ws(&handlers.walk_children_content(&n, Context::INLINE))
                        })
                        .unwrap_or_default();
                    return if note.is_empty() {
                        Some(String::new().into())
                    } else {
                        Some(format!(" ({note})").into())
                    };
                }
                if has_class(element.node, "ltx_author_notes") {
                    let inner = handlers
                        .walk_children_content(element.node, Context::BLOCK)
                        .trim()
                        .to_string();
                    return if inner.is_empty() {
                        Some(String::new().into())
                    } else {
                        Some(format!("\n\n{inner}\n\n").into())
                    };
                }
                if has_class(element.node, "ltx_font_bold") {
                    let raw = handlers.walk_children_content(element.node, element.context);
                    return Some(wrap_inline_marker(&raw, "**").into());
                }
                if has_class(element.node, "ltx_font_italic") {
                    let raw = handlers.walk_children_content(element.node, element.context);
                    return Some(wrap_inline_marker(&raw, "*").into());
                }
                if has_class(element.node, "ltx_font_typewriter") {
                    let raw = handlers.walk_children_content(element.node, element.context);
                    let trimmed_inner = raw.trim();
                    if !trimmed_inner.is_empty()
                        && !trimmed_inner.contains('`')
                        && !trimmed_inner.contains('\n')
                        && !trimmed_inner.contains("](")
                    {
                        return Some(wrap_inline_marker(&raw, "`").into());
                    }
                }
                handlers.fallback(element)
            },
        )
        .add_handler(
            vec!["figcaption"],
            |handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                if is_ltx_error(element.node) {
                    return Some(String::new().into());
                }
                let text = normalize_inline_ws(
                    &handlers.walk_children_content(element.node, Context::INLINE),
                );
                if text.is_empty() {
                    Some(String::new().into())
                } else {
                    Some(format!("\n\n*{text}*\n\n").into())
                }
            },
        )
        .add_handler(
            vec!["p", "li", "td", "th", "code", "pre", "em", "strong", "sub", "sup"],
            |handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                if is_ltx_error(element.node)
                    || (element.tag == "p" && is_preamble_error_leak(element.node))
                {
                    return Some(String::new().into());
                }
                handlers.fallback(element)
            },
        )
        .add_handler(
            vec!["div", "section", "article", "figure"],
            |handlers: &dyn Handlers, element: &htmd::Element<'_>| {
                if is_ltx_error(element.node)
                    || has_class(element.node, "ltx_page_footer")
                    || has_class(element.node, "ltx_dates")
                    || is_preamble_error_leak(element.node)
                {
                    return Some(String::new().into());
                }
                let content = handlers.walk_children_content(element.node, Context::BLOCK);
                let inner = content.trim_matches(['\n', '\r']);
                if inner.trim().is_empty() {
                    Some(String::new().into())
                } else {
                    Some(format!("\n\n{inner}\n\n").into())
                }
            },
        )
        .build();

    let md = converter.convert(&article).ok()?;
    let normalized = md.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned = re_multi_blank().replace_all(&normalized, "\n\n");
    let out = cleaned.trim().to_string();
    (!out.is_empty()).then_some(out)
}

fn has_class(node: &Node<'_>, target: &str) -> bool {
    node.attr("class").is_some_and(|cls| {
        cls.split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case(target))
    })
}

fn has_class_prefix(node: &Node<'_>, prefix: &str) -> bool {
    node.attr("class").is_some_and(|cls| {
        cls.split_ascii_whitespace()
            .any(|token| token.to_ascii_lowercase().starts_with(prefix))
    })
}

fn is_ltx_error(node: &Node<'_>) -> bool {
    has_class(node, "ltx_ERROR")
}

fn contains_ltx_error(node: &Node<'_>) -> bool {
    is_ltx_error(node) || node.find(is_ltx_error).is_some()
}

fn is_document_body_anchor(node: &Node<'_>) -> bool {
    has_class(node, "ltx_title_document")
        || has_class(node, "ltx_authors")
        || has_class(node, "ltx_abstract")
        || has_class(node, "ltx_section")
        || has_class(node, "ltx_chapter")
        || has_class(node, "ltx_part")
}

/// Returns true for LaTeX preamble macro-error blocks (e.g. `\setlist`, `\captionsetup`,
/// `\reportsetup`, `\hypersetup` and their leaked option arguments) emitted by LaTeXML
/// as top-level children of `ltx_document` / `ltx_page_content` before the paper's
/// first structural body anchor (`ltx_title_document`, `ltx_authors`, `ltx_abstract`, etc.).
fn is_preamble_error_leak(node: &Node<'_>) -> bool {
    if is_document_body_anchor(node) || !contains_ltx_error(node) {
        return false;
    }
    let Some(parent) = node.parent() else {
        return false;
    };
    if !(has_class(&parent, "ltx_document") || has_class(&parent, "ltx_page_content")) {
        return false;
    }

    let mut prev = node.prev_sibling();
    while let Some(sib) = prev {
        if sib.node_type() == NodeType::Element && is_document_body_anchor(&sib) {
            return false;
        }
        prev = sib.prev_sibling();
    }

    let mut next = node.next_sibling();
    while let Some(sib) = next {
        if sib.node_type() == NodeType::Element && is_document_body_anchor(&sib) {
            return true;
        }
        next = sib.next_sibling();
    }
    false
}

fn is_equation_table(node: &Node<'_>) -> bool {
    has_class(node, "ltx_equation")
        || has_class(node, "ltx_equationgroup")
        || has_class_prefix(node, "ltx_eqn")
}

fn normalize_inline_ws(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn wrap_inline_marker(raw: &str, marker: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return raw.to_string();
    }
    let leading = if raw.starts_with(char::is_whitespace) {
        " "
    } else {
        ""
    };
    let trailing = if raw.ends_with(char::is_whitespace) {
        " "
    } else {
        ""
    };
    format!("{leading}{marker}{trimmed}{marker}{trailing}")
}

fn collect_plain_text(node: &Node<'_>, skip_annotations: bool, out: &mut String) {
    match node.node_type() {
        NodeType::Text => {
            if let Some(t) = node.text() {
                out.push_str(&t);
            }
        }
        NodeType::Element => {
            if is_ltx_error(node) {
                return;
            }
            if skip_annotations
                && matches!(
                    node.tag_name(),
                    Some("annotation" | "annotation-xml")
                )
            {
                return;
            }
            for child in &node.children() {
                collect_plain_text(&child, skip_annotations, out);
            }
        }
        _ => {}
    }
}

fn extract_math_tex(math_node: &Node<'_>) -> String {
    if let Some(alt) = math_node.attr("alttext") {
        let trimmed = alt.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    if let Some(ann) = math_node.find(|n| {
        n.tag_name() == Some("annotation")
            && n.attr("encoding")
                .is_none_or(|e| e.to_ascii_lowercase().contains("tex"))
    }) {
        let mut buf = String::new();
        collect_plain_text(&ann, false, &mut buf);
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    let mut fallback = String::new();
    collect_plain_text(math_node, true, &mut fallback);
    fallback.trim().to_string()
}

fn collect_rendered_eqn_rows(node: &Node<'_>, rendered_lines: &mut Vec<String>) {
    for child in &node.children() {
        if child.node_type() != NodeType::Element {
            continue;
        }
        if child.tag_name() == Some("tr") && has_class(&child, "ltx_eqn_row") {
            let mut has_nested = false;
            for c in &child.children() {
                if c.find(|d| d.tag_name() == Some("tr") && has_class(d, "ltx_eqn_row"))
                    .is_some()
                {
                    has_nested = true;
                    break;
                }
            }
            if !has_nested {
                let mut parts = Vec::new();
                collect_math_in_subtree(&child, &mut parts);
                if !parts.is_empty() {
                    let joined = parts.join(" ");
                    let eqno = extract_eqn_number(&child);
                    if eqno.is_empty() {
                        rendered_lines.push(joined);
                    } else {
                        rendered_lines.push(format!("{joined} \\quad {eqno}"));
                    }
                }
                continue;
            }
        }
        collect_rendered_eqn_rows(&child, rendered_lines);
    }
}

fn collect_math_in_subtree(node: &Node<'_>, out: &mut Vec<String>) {
    if node.tag_name() == Some("math") {
        let tex = extract_math_tex(node);
        if !tex.is_empty() {
            out.push(tex);
        }
        return;
    }
    for child in &node.children() {
        if child.node_type() == NodeType::Element {
            collect_math_in_subtree(&child, out);
        }
    }
}

fn extract_eqn_number(row: &Node<'_>) -> String {
    if let Some(tag_node) = row.find(|n| {
        has_class(n, "ltx_tag_equation")
            || has_class(n, "ltx_eqn_eqno")
    }) {
        let mut buf = String::new();
        collect_plain_text(&tag_node, true, &mut buf);
        return normalize_inline_ws(&buf);
    }
    String::new()
}

fn render_equation_table(table_node: &Node<'_>) -> String {
    let mut rendered_lines = Vec::new();
    collect_rendered_eqn_rows(table_node, &mut rendered_lines);

    if rendered_lines.is_empty() {
        let mut parts = Vec::new();
        collect_math_in_subtree(table_node, &mut parts);
        if !parts.is_empty() {
            let joined = parts.join(" ");
            let eqno = extract_eqn_number(table_node);
            if eqno.is_empty() {
                rendered_lines.push(joined);
            } else {
                rendered_lines.push(format!("{joined} \\quad {eqno}"));
            }
        }
    }

    if rendered_lines.is_empty() {
        String::new()
    } else {
        format!("\n\n$$\n{}\n$$\n\n", rendered_lines.join(" \\\\\n"))
    }
}

fn collect_rendered_table_rows(
    handlers: &dyn Handlers,
    node: &Node<'_>,
    is_root_table: bool,
    matrix: &mut Vec<Vec<String>>,
) {
    for child in &node.children() {
        if child.node_type() != NodeType::Element {
            continue;
        }
        match child.tag_name() {
            Some("table") if !is_root_table => continue,
            Some("tr") => {
                let mut row_cells = Vec::new();
                for cell in &child.children() {
                    if !matches!(cell.tag_name(), Some("td" | "th")) {
                        continue;
                    }
                    let raw = handlers.walk_children_content(&cell, Context::INLINE);
                    let clean = normalize_inline_ws(&raw).replace('|', "\\|");
                    let colspan = cell
                        .attr("colspan")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, 32);
                    row_cells.push(clean);
                    for _ in 1..colspan {
                        row_cells.push(String::new());
                    }
                }
                if row_cells.iter().any(|c| !c.is_empty()) {
                    matrix.push(row_cells);
                }
            }
            _ => collect_rendered_table_rows(handlers, &child, false, matrix),
        }
    }
}

fn render_gfm_table(handlers: &dyn Handlers, table_node: &Node<'_>) -> String {
    let mut matrix: Vec<Vec<String>> = Vec::new();
    collect_rendered_table_rows(handlers, table_node, true, &mut matrix);

    let num_cols = matrix.iter().map(Vec::len).max().unwrap_or(0);
    if matrix.is_empty() || num_cols == 0 {
        return String::new();
    }

    let mut out = String::from("\n\n");
    for (ri, row) in matrix.iter().enumerate() {
        out.push('|');
        for ci in 0..num_cols {
            let cell = row.get(ci).map_or("", String::as_str);
            out.push(' ');
            out.push_str(cell);
            out.push_str(" |");
        }
        out.push('\n');
        if ri == 0 {
            out.push('|');
            for _ in 0..num_cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out.push('\n');
    out
}
