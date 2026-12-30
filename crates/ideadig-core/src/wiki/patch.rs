//! Atomic Wiki patch validation, append-section materialization, snapshots, and git commit.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use llm_wiki_engine::frontmatter::{self, ParsedPage};
use llm_wiki_engine::ops::content_commit;
use regex::Regex;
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
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE,
};
use crate::config::write_file_atomic;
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

fn merge_json_sources(target: &mut Vec<Value>, additions: &[Value]) {
    let mut seen_refs: HashSet<String> = target
        .iter()
        .filter_map(|v| v.get("ref_id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for src in additions {
        if let Some(ref_id) = src.get("ref_id").and_then(Value::as_str)
            && !ref_id.trim().is_empty()
            && seen_refs.insert(ref_id.to_owned())
        {
            target.push(src.clone());
        }
    }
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

fn format_append_line(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        Some(trimmed.to_owned())
    } else {
        Some(format!("- {trimmed}"))
    }
}

/// Deterministically appends bullet lines to the end of a specific `## ...` section in `body_md`,
/// preserving every existing line verbatim. When appending to `[MY_STANCE]`, replaces the empty
/// placeholder line if present.
fn append_lines_to_section(body_md: &str, section_header: &str, lines: &[String]) -> String {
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

    for raw_line in body_md.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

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

    let Some((_, body_start)) = found else {
        let mut out = body_md.trim_end().to_owned();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(section_header);
        out.push('\n');
        out.push_str(&additions.join("\n"));
        out.push('\n');
        return out;
    };

    let prefix = &body_md[..body_start];
    let existing_section = &body_md[body_start..section_end];
    let suffix = &body_md[section_end..];

    let trimmed_existing = existing_section.trim();
    let keep_existing = if match_stance && is_empty_or_placeholder_stance(&normalize_section_text(trimmed_existing)) {
        ""
    } else {
        trimmed_existing
    };

    let mut merged_section = String::new();
    if !keep_existing.is_empty() {
        merged_section.push_str(keep_existing);
        merged_section.push('\n');
    }
    merged_section.push_str(&additions.join("\n"));
    merged_section.push('\n');
    if !suffix.is_empty() {
        merged_section.push('\n');
    }

    format!("{prefix}{merged_section}{suffix}")
}

/// Materializes incremental `action: "append"` operations onto their real on-disk pages so
/// subsequent `validate_patch_plan` and `write_and_commit_operations` run with full guarantees.
pub(super) fn materialize_append_operations(
    plan: &mut WikiPatchPlan,
    existing_pages: &HashMap<String, ParsedPage>,
    timestamp: &str,
) {
    for op in &mut plan.operations {
        let is_append = op.action.eq_ignore_ascii_case("append")
            || (op.body_md.trim().is_empty() && op.append_sections.is_some());
        if !is_append {
            continue;
        }
        let Some(existing) = existing_pages.get(&op.slug) else {
            continue;
        };

        let mut fm = serde_json::to_value(&existing.frontmatter).unwrap_or_else(|_| json!({}));
        if let Some(obj) = fm.as_object_mut() {
            // Merge any explicit scalar frontmatter overrides if provided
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
                merge_json_sources(arr, &op.add_sources);
            }

            let links = obj.entry("links".to_owned()).or_insert_with(|| json!([]));
            if let Some(arr) = links.as_array_mut() {
                merge_json_links(arr, &op.add_links);
            }
        }

        let mut body = existing.body.clone();
        if let Some(ref sec) = op.append_sections {
            body = append_lines_to_section(&body, SECTION_FACT, &sec.fact);
            body = append_lines_to_section(&body, SECTION_EXT_VIEW, &sec.ext_view);
            body = append_lines_to_section(&body, SECTION_MY_STANCE, &sec.my_stance);
            body = append_lines_to_section(&body, SECTION_AI_INFERENCE, &sec.ai_inference);
            body = append_lines_to_section(&body, SECTION_EVOLUTION, &sec.evolution_log);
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

    let cite_re = Regex::new(r"\[(S\d+)\]").expect("valid citation regex");

    for op in &plan.operations {
        if op.slug.trim().is_empty() || op.slug.contains("..") || op.slug.starts_with('/') {
            errors.push(format!("invalid wiki slug `{}`", op.slug));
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

        // Verify `[Sn]` citations in body exist in `frontmatter.sources[*].ref_id`.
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

        for cap in cite_re.captures_iter(&op.body_md) {
            let ref_id = &cap[1];
            if !defined_refs.contains(ref_id) {
                errors.push(format!(
                    "slug `{}` cites `[{ref_id}]` not defined in frontmatter.sources",
                    op.slug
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
        let body_with_links = project_frontmatter_links_to_wikilinks(&op.frontmatter, &op.body_md);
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

/// Projects `frontmatter.links[*].target` into Markdown `[[target]]` wikilinks so
/// `llm-wiki-engine`'s `graph_build` extracts every link edge reliably.
fn project_frontmatter_links_to_wikilinks(frontmatter: &Value, body_md: &str) -> String {
    let Some(links) = frontmatter.get("links").and_then(Value::as_array) else {
        return body_md.to_owned();
    };

    let mut missing_targets: Vec<String> = Vec::new();
    for link in links {
        if let Some(target) = link.get("target").and_then(Value::as_str) {
            let clean = target.trim();
            if clean.is_empty() {
                continue;
            }
            let wikilink = format!("[[{clean}]]");
            if !body_md.contains(&wikilink) && !missing_targets.contains(&clean.to_owned()) {
                missing_targets.push(clean.to_owned());
            }
        }
    }

    if missing_targets.is_empty() {
        return body_md.to_owned();
    }

    let mut out = body_md.trim_end().to_owned();
    out.push_str("\n\n### 关联页面\n");
    for target in missing_targets {
        out.push_str(&format!("- [[{target}]]\n"));
    }
    out
}

fn snapshot_target_pages(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
) -> Result<Vec<(PathBuf, Option<Vec<u8>>)>> {
    let mut snapshots = Vec::new();
    let mut seen_paths = HashSet::new();
    for op in ops {
        let page_path = store.wiki_root().join(format!("{}.md", op.slug));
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

fn restore_page_snapshots(snapshots: &[(PathBuf, Option<Vec<u8>>)]) {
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
    let snapshots = snapshot_target_pages(store, ops)?;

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

    store
        .engine()
        .refresh_index(&wiki_name)
        .map_err(|e| CoreError::Wiki(format!("refresh_index failed: {e}")))?;

    Ok((touched_slugs, commit_hash))
}

