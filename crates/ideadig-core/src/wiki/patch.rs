//! Atomic Wiki patch validation, append-section materialization, snapshots, and git commit.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use llm_wiki_engine::frontmatter::{self, ParsedPage};
use llm_wiki_engine::ops::content_commit;
use serde_json::{Value, json};
use tracing::warn;

use super::schema::{
    count_stance_headings, extract_section_body, has_section_heading,
    is_empty_or_placeholder_stance, is_stance_heading_title, json_frontmatter_to_yaml_map,
    normalize_section_text, parse_markdown_heading,
};
use super::store::WikiStore;
use super::updater::{WikiPatchOperation, WikiPatchPlan, WikiTriggerKind};
use super::{
    EMPTY_STANCE_PLACEHOLDER, REQUIRED_SECTIONS, SECTION_AI_INFERENCE, SECTION_EVOLUTION,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, slug_matches_type, type_dir,
};
use crate::config::write_file_atomic;
use crate::dedupe::canonicalize_url;
use crate::error::{CoreError, Result};

// ---------------------------------------------------------------------------
// Validation, wikilink projection, atomic write, commit + refresh
// ---------------------------------------------------------------------------

pub(super) fn load_target_existing_pages(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
    existing: &mut HashMap<String, ParsedPage>,
) {
    for op in ops {
        if !existing.contains_key(&op.slug)
            && let Ok(raw) = store.read_raw(&op.slug)
        {
            existing.insert(op.slug.clone(), frontmatter::parse(&raw, None));
        }
    }
}

fn merge_unique_strings(target: &mut Vec<Value>, additions: &[String]) {
    let mut existing: HashSet<String> = target
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    for item in additions {
        let trimmed = item.trim();
        if !trimmed.is_empty() && existing.insert(trimmed.to_owned()) {
            target.push(Value::String(trimmed.to_owned()));
        }
    }
}

pub(super) fn is_append_op(op: &WikiPatchOperation) -> bool {
    op.action.eq_ignore_ascii_case("append")
        || (op.body_md.trim().is_empty() && op.append_sections.is_some())
}

pub(super) fn normalize_locator(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        canonicalize_url(trimmed)
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn locator_key(raw: &str) -> String {
    let norm = normalize_locator(raw);
    if norm.is_empty() {
        raw.trim().to_owned()
    } else {
        norm
    }
}

pub(super) fn fence_marker(line: &str) -> Option<(char, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    let first = rest.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = rest.bytes().take_while(|&b| b == first as u8).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

pub(super) fn advance_fence(fence: &mut Option<(char, usize)>, line: &str) -> bool {
    match *fence {
        None => {
            if let Some((ch, count)) = fence_marker(line) {
                let leading = line.bytes().take_while(|&b| b == b' ').count();
                let info = &line[leading + count..];
                if ch == '~' || !info.contains('`') {
                    *fence = Some((ch, count));
                    return true;
                }
            }
            false
        }
        Some((fc, fl)) => {
            if let Some((ch, count)) = fence_marker(line) {
                let leading = line.bytes().take_while(|&b| b == b' ').count();
                let tail = &line[leading + count..];
                if ch == fc && count >= fl && tail.trim().is_empty() {
                    *fence = None;
                }
            }
            true
        }
    }
}

fn find_closing_backticks(bytes: &[u8], start: usize, run_len: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut end = i;
            while end < bytes.len() && bytes[end] == b'`' {
                end += 1;
            }
            if end - i == run_len {
                return Some(i);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

fn match_citation_at(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) != Some(&b'[') || bytes.get(i + 1) != Some(&b'S') {
        return None;
    }
    let mut j = i + 2;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j == i + 2 || bytes.get(j) != Some(&b']') {
        return None;
    }
    if bytes.get(j + 1) == Some(&b'(') {
        return None;
    }
    Some(j)
}

fn map_citations_in_paragraph(para: &str, f: &mut impl FnMut(&str) -> Option<String>) -> String {
    let bytes = para.as_bytes();
    let mut out = String::with_capacity(para.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut end = i;
            while end < bytes.len() && bytes[end] == b'`' {
                end += 1;
            }
            let run_len = end - i;
            if let Some(close_start) = find_closing_backticks(bytes, end, run_len) {
                let close_end = close_start + run_len;
                out.push_str(&para[i..close_end]);
                i = close_end;
            } else {
                out.push_str(&para[i..end]);
                i = end;
            }
        } else if let Some(close_idx) = match_citation_at(bytes, i) {
            let ref_id = &para[i + 1..close_idx];
            if let Some(replacement) = f(ref_id) {
                out.push('[');
                out.push_str(&replacement);
                out.push(']');
            }
            i = close_idx + 1;
        } else {
            let ch = para[i..].chars().next().expect("valid utf8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Single-pass `[S\d+]` citation scanner skipping fenced code blocks, matching inline code spans
/// within the same paragraph, and `[Sn](...)` Markdown links.
pub(super) fn map_citations(text: &str, mut f: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut para = String::new();
    let mut fence: Option<(char, usize)> = None;

    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if advance_fence(&mut fence, line) {
            if !para.is_empty() {
                out.push_str(&map_citations_in_paragraph(&para, &mut f));
                para.clear();
            }
            out.push_str(raw_line);
        } else if line.trim().is_empty() {
            if !para.is_empty() {
                out.push_str(&map_citations_in_paragraph(&para, &mut f));
                para.clear();
            }
            out.push_str(raw_line);
        } else {
            para.push_str(raw_line);
        }
    }
    if !para.is_empty() {
        out.push_str(&map_citations_in_paragraph(&para, &mut f));
    }
    out
}

pub(super) fn extract_citations(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let _ = map_citations(text, |ref_id| {
        out.push(ref_id.to_owned());
        Some(ref_id.to_owned())
    });
    out
}

pub(super) fn rewrite_citations(text: &str, map: &HashMap<String, String>) -> String {
    if map.is_empty() {
        return text.to_owned();
    }
    map_citations(text, |ref_id| {
        Some(map.get(ref_id).map_or(ref_id, String::as_str).to_owned())
    })
}

pub(super) fn normalize_line(line: &str) -> String {
    let trimmed = line.trim();
    let s = strip_one_list_marker(trimmed).unwrap_or(trimmed);
    let without_cites = map_citations(s, |_| None);
    without_cites.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_s_ref_number(ref_id: &str) -> Option<usize> {
    let rest = ref_id.strip_prefix('S')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<usize>().ok()
}

pub(super) fn merge_json_sources(
    target: &mut Vec<Value>,
    additions: &[Value],
) -> HashMap<String, String> {
    let mut mapping = HashMap::new();
    let mut used_refs: HashSet<String> = HashSet::new();
    let mut norm_loc_to_ref: HashMap<String, String> = HashMap::new();
    let mut max_num = 0usize;

    for existing in target.iter() {
        if let Some(ref_id) = existing.get("ref_id").and_then(Value::as_str).map(str::trim)
            && !ref_id.is_empty()
        {
            if let Some(n) = parse_s_ref_number(ref_id) {
                max_num = max_num.max(n);
            }
            used_refs.insert(ref_id.to_owned());
            if let Some(loc) = existing.get("locator").and_then(Value::as_str) {
                let norm = normalize_locator(loc);
                if !norm.is_empty() {
                    norm_loc_to_ref
                        .entry(norm)
                        .or_insert_with(|| ref_id.to_owned());
                }
            }
        }
    }

    for src in additions {
        let Some(orig_ref) = src.get("ref_id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if orig_ref.is_empty() {
            continue;
        }
        let norm_loc = src
            .get("locator")
            .and_then(Value::as_str)
            .map(normalize_locator)
            .unwrap_or_default();

        if !norm_loc.is_empty()
            && let Some(existing_ref) = norm_loc_to_ref.get(&norm_loc)
        {
            mapping.insert(orig_ref.to_owned(), existing_ref.clone());
            continue;
        }

        let final_ref = if !used_refs.contains(orig_ref) {
            if let Some(n) = parse_s_ref_number(orig_ref) {
                max_num = max_num.max(n);
            }
            orig_ref.to_owned()
        } else {
            max_num += 1;
            format!("S{max_num}")
        };

        let mut cloned = src.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.insert("ref_id".to_owned(), Value::String(final_ref.clone()));
        }
        used_refs.insert(final_ref.clone());
        if !norm_loc.is_empty() {
            norm_loc_to_ref.insert(norm_loc, final_ref.clone());
        }
        mapping.insert(orig_ref.to_owned(), final_ref);
        target.push(cloned);
    }

    mapping
}

fn collect_input_sources(op: &WikiPatchOperation) -> &[Value] {
    if is_append_op(op) {
        &op.add_sources
    } else {
        op.frontmatter
            .get("sources")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// Checks batch-level and per-operation source/slug conflicts before append expansion so
/// conflicting operations stay unexpanded for P08 repair.
pub(super) fn operation_conflicts(
    ops: &[WikiPatchOperation],
    existing_pages: &HashMap<String, ParsedPage>,
) -> HashMap<usize, Vec<String>> {
    let mut conflicts: HashMap<usize, Vec<String>> = HashMap::new();

    let mut slug_counts: HashMap<&str, usize> = HashMap::new();
    for op in ops {
        if !op.slug.trim().is_empty() {
            *slug_counts.entry(op.slug.as_str()).or_insert(0) += 1;
        }
    }

    for (idx, op) in ops.iter().enumerate() {
        if slug_counts.get(op.slug.as_str()).copied().unwrap_or(0) > 1 {
            conflicts.entry(idx).or_default().push(format!(
                "duplicate operation for slug `{}` in the same batch (fold into a single operation)",
                op.slug
            ));
        }

        let input_sources = collect_input_sources(op);
        let mut seen_in_input: HashMap<String, String> = HashMap::new();
        for src in input_sources {
            let Some(ref_id) = src
                .get("ref_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                conflicts.entry(idx).or_default().push(format!(
                    "slug `{}` contains a source entry with missing or empty ref_id",
                    op.slug
                ));
                continue;
            };
            let loc = src
                .get("locator")
                .and_then(Value::as_str)
                .map(locator_key)
                .unwrap_or_default();
            if let Some(prev_loc) = seen_in_input.get(ref_id) {
                if *prev_loc != loc {
                    conflicts.entry(idx).or_default().push(format!(
                        "slug `{}` maps ref_id `{ref_id}` to multiple different locators (`{prev_loc}` vs `{loc}`)",
                        op.slug
                    ));
                }
            } else {
                seen_in_input.insert(ref_id.to_owned(), loc);
            }
        }

        if !is_append_op(op)
            && let Some(prev) = existing_pages.get(&op.slug)
        {
            let prev_fm = serde_json::to_value(&prev.frontmatter).unwrap_or_else(|_| json!({}));
            let mut disk_locs: HashMap<String, HashSet<String>> = HashMap::new();
            if let Some(arr) = prev_fm.get("sources").and_then(Value::as_array) {
                for src in arr {
                    if let Some(ref_id) = src.get("ref_id").and_then(Value::as_str).map(str::trim)
                        && !ref_id.is_empty()
                    {
                        let loc = src
                            .get("locator")
                            .and_then(Value::as_str)
                            .map(locator_key)
                            .unwrap_or_default();
                        disk_locs.entry(ref_id.to_owned()).or_default().insert(loc);
                    }
                }
            }
            for src in input_sources {
                let Some(ref_id) = src.get("ref_id").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                if ref_id.is_empty() {
                    continue;
                }
                if let Some(existing_locs) = disk_locs.get(ref_id) {
                    let loc = src
                        .get("locator")
                        .and_then(Value::as_str)
                        .map(locator_key)
                        .unwrap_or_default();
                    if !existing_locs.contains(&loc) {
                        conflicts.entry(idx).or_default().push(format!(
                            "slug `{}` rebinds existing ref_id `{ref_id}` to a different locator (`{loc}`)",
                            op.slug
                        ));
                    }
                }
            }
        }
    }

    conflicts
}

fn merge_json_links(target: &mut Vec<Value>, additions: &[Value]) {
    let mut seen: HashSet<(String, String)> = target
        .iter()
        .filter_map(|v| {
            let t = v.get("target").and_then(Value::as_str)?;
            let r = v.get("relation").and_then(Value::as_str)?;
            Some((t.to_owned(), r.to_owned()))
        })
        .collect();
    for link in additions {
        if let (Some(t), Some(r)) = (
            link.get("target").and_then(Value::as_str),
            link.get("relation").and_then(Value::as_str),
        ) && !t.trim().is_empty()
            && !r.trim().is_empty()
            && seen.insert((t.to_owned(), r.to_owned()))
        {
            target.push(link.clone());
        }
    }
}

fn strip_one_list_marker(s: &str) -> Option<&str> {
    if let Some(first) = s.chars().next() {
        if matches!(first, '-' | '*' | '+') {
            let rest = &s[first.len_utf8()..];
            if rest.starts_with(char::is_whitespace) {
                return Some(rest.trim_start());
            }
        } else {
            let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 && s.as_bytes().get(digits) == Some(&b'.') {
                let rest = &s[digits + 1..];
                if rest.starts_with(char::is_whitespace) {
                    return Some(rest.trim_start());
                }
            }
        }
    }
    None
}

fn format_append_line(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if strip_one_list_marker(trimmed).is_some() {
        Some(trimmed.to_owned())
    } else {
        Some(format!("- {trimmed}"))
    }
}

/// Deterministically appends bullet lines to the end of a specific `## ...` section in `body_md`,
/// deduplicating exact normalized lines outside fenced code blocks and merging unique `[Sn]` cites
/// onto retained lines. When appending to `[MY_STANCE]`, replaces the empty placeholder line.
pub(super) fn append_lines_to_section(
    body_md: &str,
    section_header: &str,
    lines: &[String],
) -> String {
    let additions: Vec<String> = lines.iter().filter_map(|l| format_append_line(l)).collect();
    if additions.is_empty() {
        return body_md.to_owned();
    }
    let Some((target_level, target_title)) = parse_markdown_heading(section_header) else {
        return body_md.to_owned();
    };
    let match_stance = section_header == SECTION_MY_STANCE;

    let mut offset = 0usize;
    let mut found: Option<(usize, usize)> = None;
    let mut section_end = body_md.len();
    let mut fence: Option<(char, usize)> = None;

    for raw_line in body_md.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if advance_fence(&mut fence, line) {
            continue;
        }
        if let Some((level, title)) = parse_markdown_heading(line) {
            if let Some((found_level, _)) = found {
                if level <= found_level {
                    section_end = line_start;
                    break;
                }
            } else {
                let is_match = if match_stance {
                    is_stance_heading_title(title)
                } else {
                    level == target_level && title.eq_ignore_ascii_case(target_title)
                };
                if is_match {
                    found = Some((level, offset));
                }
            }
        }
    }

    let push_deduped = |merged_lines: &mut Vec<String>,
                        key_to_idx: &mut HashMap<String, usize>,
                        candidate: String| {
        let key = normalize_line(&candidate);
        if key.is_empty() {
            return;
        }
        if let Some(&idx) = key_to_idx.get(&key) {
            let existing_cites: HashSet<String> =
                extract_citations(&merged_lines[idx]).into_iter().collect();
            let mut seen_extra = existing_cites;
            for cite in extract_citations(&candidate) {
                if seen_extra.insert(cite.clone()) {
                    merged_lines[idx].push(' ');
                    merged_lines[idx].push('[');
                    merged_lines[idx].push_str(&cite);
                    merged_lines[idx].push(']');
                }
            }
        } else {
            key_to_idx.insert(key, merged_lines.len());
            merged_lines.push(candidate);
        }
    };

    let Some((_, body_start)) = found else {
        let mut merged_lines: Vec<String> = Vec::new();
        let mut key_to_idx: HashMap<String, usize> = HashMap::new();
        for add in additions {
            push_deduped(&mut merged_lines, &mut key_to_idx, add);
        }
        if merged_lines.is_empty() {
            return body_md.to_owned();
        }
        let mut out = body_md.trim_end().to_owned();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(section_header);
        out.push('\n');
        out.push_str(&merged_lines.join("\n"));
        out.push('\n');
        return out;
    };

    let prefix = &body_md[..body_start];
    let existing_section = &body_md[body_start..section_end];
    let suffix = &body_md[section_end..];

    let trimmed_existing = existing_section.trim();
    let keep_existing = if match_stance
        && is_empty_or_placeholder_stance(&normalize_section_text(trimmed_existing))
    {
        ""
    } else {
        trimmed_existing
    };

    let mut merged_lines: Vec<String> = Vec::new();
    let mut key_to_idx: HashMap<String, usize> = HashMap::new();
    if !keep_existing.is_empty() {
        let mut sec_fence: Option<(char, usize)> = None;
        for line in keep_existing.lines() {
            let in_fence = advance_fence(&mut sec_fence, line);
            if !in_fence {
                let key = normalize_line(line);
                if !key.is_empty() {
                    key_to_idx.entry(key).or_insert(merged_lines.len());
                }
            }
            merged_lines.push(line.to_owned());
        }
    }

    for add in additions {
        push_deduped(&mut merged_lines, &mut key_to_idx, add);
    }

    let mut merged_section = merged_lines.join("\n");
    if !merged_section.is_empty() {
        merged_section.push('\n');
    }
    if !suffix.is_empty() {
        merged_section.push('\n');
    }

    format!("{prefix}{merged_section}{suffix}")
}

fn rewrite_lines(lines: &[String], map: &HashMap<String, String>) -> Vec<String> {
    if map.is_empty() {
        return lines.to_vec();
    }
    lines.iter().map(|l| rewrite_citations(l, map)).collect()
}

/// Materializes incremental `action: "append"` operations onto their real on-disk pages and
/// deduplicates non-conflicting `upsert` sources, leaving conflicting operations untouched so
/// P08 receives the unmodified original plan.
pub(super) fn materialize_append_operations(
    plan: &mut WikiPatchPlan,
    existing_pages: &HashMap<String, ParsedPage>,
    timestamp: &str,
) {
    let conflicts = operation_conflicts(&plan.operations, existing_pages);

    for (idx, op) in plan.operations.iter_mut().enumerate() {
        if conflicts.contains_key(&idx) {
            continue;
        }
        if !is_append_op(op) {
            if let Some(arr) = op
                .frontmatter
                .get("sources")
                .and_then(Value::as_array)
                .cloned()
            {
                let mut kept = Vec::new();
                let mut additions = Vec::new();
                if let Some(prev) = existing_pages.get(&op.slug) {
                    let prev_fm =
                        serde_json::to_value(&prev.frontmatter).unwrap_or_else(|_| json!({}));
                    let disk_pairs: HashSet<(String, String)> = prev_fm
                        .get("sources")
                        .and_then(Value::as_array)
                        .map(|disk_arr| {
                            disk_arr
                                .iter()
                                .filter_map(|s| {
                                    let ref_id = s.get("ref_id")?.as_str()?.trim();
                                    if ref_id.is_empty() {
                                        return None;
                                    }
                                    let loc = s
                                        .get("locator")
                                        .and_then(Value::as_str)
                                        .map(locator_key)
                                        .unwrap_or_default();
                                    Some((ref_id.to_owned(), loc))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    for src in arr {
                        let pair = src
                            .get("ref_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|r| !r.is_empty())
                            .map(|r| {
                                let loc = src
                                    .get("locator")
                                    .and_then(Value::as_str)
                                    .map(locator_key)
                                    .unwrap_or_default();
                                (r.to_owned(), loc)
                            });
                        if let Some(p) = pair
                            && disk_pairs.contains(&p)
                        {
                            kept.push(src);
                        } else {
                            additions.push(src);
                        }
                    }
                } else {
                    additions = arr;
                }
                let ref_map = merge_json_sources(&mut kept, &additions);
                if let Some(obj) = op.frontmatter.as_object_mut() {
                    obj.insert("sources".to_owned(), Value::Array(kept));
                }
                op.body_md = rewrite_citations(&op.body_md, &ref_map);
            }
            continue;
        }
        let Some(existing) = existing_pages.get(&op.slug) else {
            continue;
        };

        let mut ref_map = HashMap::new();
        let mut fm = serde_json::to_value(&existing.frontmatter).unwrap_or_else(|_| json!({}));
        if let Some(obj) = fm.as_object_mut() {
            if let Some(op_fm) = op.frontmatter.as_object() {
                if let Some(conf) = op_fm.get("confidence").and_then(Value::as_f64) {
                    obj.insert("confidence".to_owned(), json!(conf));
                }
                if let Some(title) = op_fm.get("title").and_then(Value::as_str)
                    && !title.trim().is_empty()
                {
                    obj.insert("title".to_owned(), json!(title));
                }
            }
            if let Some(conf) = op.confidence {
                obj.insert("confidence".to_owned(), json!(conf));
            }
            obj.insert("updated_at".to_owned(), json!(timestamp));

            let dirs = obj
                .entry("directions".to_owned())
                .or_insert_with(|| json!([]));
            if let Some(arr) = dirs.as_array_mut() {
                merge_unique_strings(arr, &op.add_directions);
            }

            let methods = obj
                .entry("methodologies_applied".to_owned())
                .or_insert_with(|| json!([]));
            if let Some(arr) = methods.as_array_mut() {
                merge_unique_strings(arr, &op.add_methodologies);
            }

            let sources = obj
                .entry("sources".to_owned())
                .or_insert_with(|| json!([]));
            if let Some(arr) = sources.as_array_mut() {
                ref_map = merge_json_sources(arr, &op.add_sources);
            }

            let links = obj.entry("links".to_owned()).or_insert_with(|| json!([]));
            if let Some(arr) = links.as_array_mut() {
                merge_json_links(arr, &op.add_links);
            }
        }

        let mut body = existing.body.clone();
        if let Some(ref sec) = op.append_sections {
            body = append_lines_to_section(&body, SECTION_FACT, &rewrite_lines(&sec.fact, &ref_map));
            body = append_lines_to_section(
                &body,
                SECTION_EXT_VIEW,
                &rewrite_lines(&sec.ext_view, &ref_map),
            );
            body = append_lines_to_section(
                &body,
                SECTION_MY_STANCE,
                &rewrite_lines(&sec.my_stance, &ref_map),
            );
            body = append_lines_to_section(
                &body,
                SECTION_AI_INFERENCE,
                &rewrite_lines(&sec.ai_inference, &ref_map),
            );
            body = append_lines_to_section(
                &body,
                SECTION_EVOLUTION,
                &rewrite_lines(&sec.evolution_log, &ref_map),
            );
        }

        op.action = "upsert".to_owned();
        op.frontmatter = fm;
        op.body_md = body;
        op.confidence = None;
        op.add_directions.clear();
        op.add_methodologies.clear();
        op.add_sources.clear();
        op.add_links.clear();
        op.append_sections = None;
    }
}

fn slug_tail_token_set(slug: &str) -> BTreeSet<String> {
    let tail = slug.rsplit('/').next().unwrap_or(slug).to_lowercase();
    tail.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(|tok| {
            if tok.chars().count() > 3 && tok.ends_with('s') {
                tok[..tok.len() - 1].to_owned()
            } else {
                tok.to_owned()
            }
        })
        .collect()
}

fn normalized_title_key(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

pub(super) fn validate_patch_plan(
    store: &WikiStore,
    plan: &WikiPatchPlan,
    trigger_kind: WikiTriggerKind,
    existing_pages: &HashMap<String, ParsedPage>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if plan.operations.is_empty() {
        errors.push("operations array must not be empty".to_owned());
        return errors;
    }

    if !trigger_kind.allows_my_stance_edit() {
        for suggestion in &plan.profile_suggestions {
            if matches!(suggestion.kind.as_str(), "stance_add" | "stance_update") {
                errors.push(format!(
                    "trigger `{}` forbids profile suggestion kind `{}`",
                    trigger_kind.as_str(),
                    suggestion.kind
                ));
            }
        }
    }

    let conflicts = operation_conflicts(&plan.operations, existing_pages);
    let mut new_pages: BTreeMap<String, String> = BTreeMap::new();

    for (idx, op) in plan.operations.iter().enumerate() {
        let op_conflicts = conflicts.get(&idx);
        if let Some(msgs) = op_conflicts {
            errors.extend(msgs.iter().cloned());
        }

        if op.slug.trim().is_empty() || op.slug.contains("..") || op.slug.starts_with('/') {
            errors.push(format!("invalid wiki slug `{}`", op.slug));
            continue;
        }

        if !existing_pages.contains_key(&op.slug) {
            let title = op
                .frontmatter
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            new_pages.entry(op.slug.clone()).or_insert(title);
        }

        // Unexpanded append operations with conflicts only report conflict errors.
        if is_append_op(op) && op_conflicts.is_some() {
            continue;
        }

        // Strict JSON Schema validation via llm-wiki-engine's SpaceTypeRegistry.
        match json_frontmatter_to_yaml_map(&op.frontmatter) {
            Ok(fm_map) => {
                if let Err(e) = store.validate_frontmatter_strict(&fm_map) {
                    errors.push(format!("slug `{}` schema validation failed: {e}", op.slug));
                }
            }
            Err(e) => errors.push(format!("slug `{}` invalid frontmatter: {e}", op.slug)),
        }

        // Enforce directory prefix matching `type` with zero exemption (both existing disk type and incoming type).
        if let Some(prev) = existing_pages.get(&op.slug)
            && let Some(disk_type) = prev.page_type()
            && !slug_matches_type(&op.slug, disk_type)
        {
            let expected = type_dir(disk_type).unwrap_or("<type_dir>");
            errors.push(format!(
                "slug `{}` does not match existing page type `{disk_type}` directory prefix `{expected}/`；已有页面要先通过「整理重复」移动到正确目录",
                op.slug
            ));
        } else if let Some(page_type) = op.frontmatter.get("type").and_then(Value::as_str)
            && !slug_matches_type(&op.slug, page_type)
        {
            let expected = type_dir(page_type).unwrap_or("<type_dir>");
            let hint = if existing_pages.contains_key(&op.slug) {
                "；已有页面要先通过「整理重复」移动到正确目录"
            } else {
                ""
            };
            errors.push(format!(
                "slug `{}` does not match type `{page_type}` directory prefix `{expected}/`{hint}",
                op.slug
            ));
        }

        // 5 required epistemic section headers (must be actual Markdown heading lines).
        for header in REQUIRED_SECTIONS {
            if !has_section_heading(&op.body_md, header) {
                errors.push(format!(
                    "slug `{}` missing required section header `{header}`",
                    op.slug
                ));
            }
        }

        // Reject duplicate `[MY_STANCE]` / `个人立场` headings to prevent section-bypass attacks.
        let stance_count = count_stance_headings(&op.body_md);
        if stance_count > 1 {
            errors.push(format!(
                "slug `{}` contains {stance_count} duplicate `{SECTION_MY_STANCE}` headings (at most 1 allowed)",
                op.slug
            ));
        }

        // HARD-BLOCK `[MY_STANCE]` edits for external bookmarks & passive reads.
        if !trigger_kind.allows_my_stance_edit() {
            let new_stance = normalize_section_text(extract_section_body(
                &op.body_md,
                SECTION_MY_STANCE,
            ));
            if let Some(prev) = existing_pages.get(&op.slug) {
                let prev_stance = normalize_section_text(extract_section_body(
                    &prev.body,
                    SECTION_MY_STANCE,
                ));
                if new_stance != prev_stance {
                    errors.push(format!(
                        "slug `{}` trigger `{}` is strictly forbidden from modifying `{SECTION_MY_STANCE}`",
                        op.slug,
                        trigger_kind.as_str()
                    ));
                }
            } else if !is_empty_or_placeholder_stance(&new_stance) {
                errors.push(format!(
                    "slug `{}` trigger `{}` is strictly forbidden from writing `{SECTION_MY_STANCE}` on new page (must be `{EMPTY_STANCE_PLACEHOLDER}`)",
                    op.slug,
                    trigger_kind.as_str()
                ));
            }
        }

        // Verify `[Sn]` citations outside code blocks exist in `frontmatter.sources[*].ref_id`.
        let defined_refs: HashSet<&str> = op
            .frontmatter
            .get("sources")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.get("ref_id").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();

        for ref_id in extract_citations(&op.body_md) {
            if !defined_refs.contains(ref_id.as_str()) {
                errors.push(format!(
                    "slug `{}` cites `[{ref_id}]` not defined in frontmatter.sources",
                    op.slug
                ));
            }
        }
    }

    // New-page cap check across distinct new slugs.
    let max_new = trigger_kind.max_new_pages();
    if new_pages.len() > max_new {
        errors.push(format!(
            "trigger `{}` allows at most {max_new} new wiki page(s) per batch, got {}",
            trigger_kind.as_str(),
            new_pages.len()
        ));
    }

    // Same-batch near-duplicate check across new pages regardless of type.
    let new_entries: Vec<(&String, &String)> = new_pages.iter().collect();
    for i in 0..new_entries.len() {
        let (slug_a, title_a) = new_entries[i];
        let tail_a = slug_tail_token_set(slug_a);
        let tkey_a = normalized_title_key(title_a);
        for (slug_b, title_b) in new_entries.iter().skip(i + 1) {
            let tail_b = slug_tail_token_set(slug_b);
            let tkey_b = normalized_title_key(title_b);
            let same_tail = !tail_a.is_empty() && tail_a == tail_b;
            let same_title = !tkey_a.is_empty() && tkey_a == tkey_b;
            if same_tail || same_title {
                errors.push(format!(
                    "new wiki pages `{slug_a}` and `{slug_b}` are near-duplicates in the same batch (fold into one page)"
                ));
            }
        }
    }

    errors
}

fn write_operations_atomically(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
) -> Result<Vec<String>> {
    let mut touched_slugs = Vec::with_capacity(ops.len());
    let mut seen = HashSet::new();

    for op in ops {
        let fm_map = json_frontmatter_to_yaml_map(&op.frontmatter)?;
        let body_with_links = normalize_related_block(&op.frontmatter, &op.body_md);
        let serialized = frontmatter::write(&fm_map, &body_with_links)
            .map_err(|e| CoreError::Wiki(format!("frontmatter::write failed: {e}")))?;

        let page_path = store.wiki_root().join(format!("{}.md", op.slug));
        write_file_atomic(&page_path, &serialized)?;

        if seen.insert(op.slug.clone()) {
            touched_slugs.push(op.slug.clone());
        }
    }

    Ok(touched_slugs)
}

/// Removes all `### 关联页面` blocks outside fenced code blocks, preserving following evolution
/// entries and ensuring a blank line if the next line after a removed block is a heading.
pub(super) fn strip_related_blocks(body: &str) -> (String, Vec<String>) {
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut out_lines: Vec<&str> = Vec::new();
    let mut targets: Vec<String> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut i = 0usize;

    while i < lines.len() {
        let raw = lines[i];
        let line = raw.trim_end_matches(['\r', '\n']);
        if advance_fence(&mut fence, line) {
            out_lines.push(raw);
            i += 1;
            continue;
        }
        if matches!(parse_markdown_heading(line), Some((3, "关联页面"))) {
            while out_lines.last().is_some_and(|l| l.trim().is_empty()) {
                out_lines.pop();
            }
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                if t.is_empty() {
                    i += 1;
                } else if let Some(inner) = t
                    .strip_prefix("- [[")
                    .and_then(|s| s.strip_suffix("]]"))
                    && !inner.contains("[[")
                    && !inner.contains("]]")
                {
                    let clean = inner.trim();
                    if !clean.is_empty() {
                        targets.push(clean.to_owned());
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            if i < lines.len() && !out_lines.is_empty() {
                let next_line = lines[i].trim_end_matches(['\r', '\n']);
                if parse_markdown_heading(next_line).is_some() {
                    if !out_lines.last().is_some_and(|l| l.ends_with('\n')) {
                        out_lines.push("\n");
                    }
                    out_lines.push("\n");
                }
            }
        } else {
            out_lines.push(raw);
            i += 1;
        }
    }

    (out_lines.concat(), targets)
}

/// Replaces all `### 关联页面` blocks with a single canonical trailing block containing
/// deduplicated `frontmatter.links[*].target` + previously stripped targets not already linked
/// inline via `[[target]]` elsewhere in the body.
pub(super) fn normalize_related_block(frontmatter: &Value, body_md: &str) -> String {
    let (remaining, stripped_targets) = strip_related_blocks(body_md);

    let mut ordered_targets: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_target = |raw: &str| {
        let clean = raw.trim();
        if clean.is_empty() {
            return;
        }
        let wikilink = format!("[[{clean}]]");
        if !remaining.contains(&wikilink) && seen.insert(clean.to_owned()) {
            ordered_targets.push(clean.to_owned());
        }
    };

    if let Some(links) = frontmatter.get("links").and_then(Value::as_array) {
        for link in links {
            if let Some(target) = link.get("target").and_then(Value::as_str) {
                push_target(target);
            }
        }
    }
    for target in stripped_targets {
        push_target(&target);
    }

    if ordered_targets.is_empty() {
        return remaining;
    }

    let mut out = remaining.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str("### 关联页面\n");
    for target in ordered_targets {
        out.push_str(&format!("- [[{target}]]\n"));
    }
    out
}

pub(super) fn snapshot_target_pages(
    store: &WikiStore,
    slugs: &[String],
) -> Result<Vec<(PathBuf, Option<Vec<u8>>)>> {
    let mut snapshots = Vec::new();
    let mut seen_paths = HashSet::new();
    for slug in slugs {
        let page_path = store.wiki_root().join(format!("{slug}.md"));
        if seen_paths.insert(page_path.clone()) {
            let original = match fs::read(&page_path) {
                Ok(bytes) => Some(bytes),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => return Err(CoreError::Io(err)),
            };
            snapshots.push((page_path, original));
        }
    }
    Ok(snapshots)
}

pub(super) fn restore_page_snapshots(snapshots: &[(PathBuf, Option<Vec<u8>>)]) {
    for (path, original) in snapshots {
        match original {
            Some(bytes) => {
                if let Err(err) = fs::write(path, bytes) {
                    warn!(path = %path.display(), "wiki rollback failed to restore page: {err}");
                }
            }
            None => {
                if let Err(err) = fs::remove_file(path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    warn!(
                        path = %path.display(),
                        "wiki rollback failed to remove newly created page: {err}"
                    );
                }
            }
        }
    }
}

/// Writes all page patches and runs `content_commit` BEFORE `engine.refresh_index`,
/// rolling back all modified/created files if any write or `content_commit` fails.
pub(super) fn write_and_commit_operations(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
    commit_summary: &str,
) -> Result<(Vec<String>, String)> {
    let slugs: Vec<String> = ops.iter().map(|op| op.slug.clone()).collect();
    let snapshots = snapshot_target_pages(store, &slugs)?;

    let touched_slugs = match write_operations_atomically(store, ops) {
        Ok(slugs) => slugs,
        Err(err) => {
            restore_page_snapshots(&snapshots);
            return Err(err);
        }
    };

    let wiki_name = store.wiki_name().to_owned();
    let commit_hash = match store.engine().with_state(|state| {
        content_commit(state, &wiki_name, &touched_slugs, false, Some(commit_summary))
    }) {
        Ok(hash) => hash,
        Err(err) => {
            restore_page_snapshots(&snapshots);
            return Err(CoreError::Wiki(format!("content_commit failed: {err}")));
        }
    };

    if let Err(e) = store.engine().refresh_index(&wiki_name) {
        warn!(wiki = %wiki_name, "refresh_index failed after git commit (will recover later): {e}");
    }

    Ok((touched_slugs, commit_hash))
}

