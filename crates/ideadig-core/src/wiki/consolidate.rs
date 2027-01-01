//! Two-phase Wiki consolidation engine: read-only scan, atomic apply, reference rewrite, and git2 commit.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use git2::{IndexEntry, Oid, Repository, Signature};
use llm_wiki_engine::frontmatter::{self, ParsedPage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tracing::warn;

use super::patch::{
    advance_fence, extract_citations, locator_key, map_citations, normalize_line,
    normalize_locator, normalize_related_block, restore_page_snapshots, rewrite_citations,
    snapshot_target_pages, strip_related_blocks,
};
use super::schema::{
    count_stance_headings, extract_section_body, has_section_heading,
    is_empty_or_placeholder_stance, is_stance_heading_title, json_frontmatter_to_yaml_map,
    normalize_section_text, parse_markdown_heading,
};
use super::store::WikiStore;
use super::updater::{WikiCommitReport, truncate_wiki_body_for_prompt};
use super::{
    EMPTY_STANCE_PLACEHOLDER, REQUIRED_SECTIONS, SECTION_AI_INFERENCE, SECTION_EVOLUTION,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, WIKI_PAGE_TYPES, slug_matches_type,
    type_dir,
};
use crate::config::write_file_atomic;
use crate::db::Database;
use crate::error::{CoreError, Result};
use crate::llm::{LlmClient, LlmPriority, with_llm_priority};
use crate::local_ranker::{EmbedCacheItem, TextEncoder, embed_title_body_cached};
use crate::prompts::p29_wiki_consolidation_verify;
use crate::ranking::cosine_similarity;

const CONSOLIDATION_COSINE_THRESHOLD: f64 = 0.50;
const CONSOLIDATION_MAX_CLUSTER_SIZE: usize = 8;
const P29_BODY_CHAR_BUDGET: usize = 1_500;
const STALE_PLAN_ERROR: &str = "知识库在扫描后已更新，请重新扫描";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiConsolidationPlan {
    pub page_hashes: BTreeMap<String, String>,
    pub structural_repairs: Vec<WikiStructuralRepair>,
    pub merge_groups: Vec<WikiMergeGroup>,
    pub semantic_status: WikiSemanticStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiStructuralRepair {
    pub repair_id: String,
    pub kind: WikiRepairKind,
    pub slug: String,
    pub target_slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiMergeGroup {
    pub group_id: String,
    pub reason: WikiMergeReason,
    pub canonical_slug: String,
    pub merge_slugs: Vec<String>,
    pub rationale: String,
    pub preview_summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiRepairKind {
    MoveSlug,
    RelatedBlock,
    DuplicateLocator,
}

impl WikiRepairKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::MoveSlug => "move_slug",
            Self::RelatedBlock => "related_block",
            Self::DuplicateLocator => "duplicate_locator",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiMergeReason {
    SlugCollision,
    Semantic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiSemanticStatus {
    Complete,
    EmbedderUnavailable,
    LlmFailed,
}

#[derive(Debug, Deserialize)]
struct P29Response {
    #[serde(default)]
    groups: Vec<P29Group>,
}

#[derive(Debug, Deserialize)]
struct P29Group {
    #[serde(default)]
    slugs: Vec<String>,
    #[serde(default)]
    rationale: String,
    #[serde(default)]
    preview_summary: String,
}

struct LoadedPage {
    slug: String,
    page_type: String,
    title: String,
    hash: String,
    raw: String,
    parsed: ParsedPage,
    fm: Value,
}

struct WorkingPage {
    title: String,
    fm: Value,
    body: String,
    orig_raw: String,
    orig_slug: String,
    did_relocate: bool,
}

struct GitRollbackState {
    repo_root: PathBuf,
    old_head: Option<Oid>,
    orig_index_entries: Vec<(PathBuf, Option<IndexEntry>)>,
    index_updated: bool,
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn compute_move_target(slug: &str, page_type: &str) -> Option<String> {
    let dir = type_dir(page_type)?;
    let tail = slug.split_once('/').map(|(_, rest)| rest).unwrap_or(slug);
    let tail = tail.trim();
    if tail.is_empty() {
        return None;
    }
    Some(format!("{dir}/{tail}"))
}

fn has_related_block_issue(body: &str) -> bool {
    let mut fence: Option<(char, usize)> = None;
    let mut block_count = 0usize;
    let mut in_block = false;

    for raw_line in body.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if advance_fence(&mut fence, line) {
            if in_block {
                return true;
            }
            continue;
        }
        if matches!(parse_markdown_heading(line), Some((3, "关联页面"))) {
            block_count += 1;
            if block_count >= 2 {
                return true;
            }
            in_block = true;
            continue;
        }
        if in_block {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if t.strip_prefix("- [[").and_then(|s| s.strip_suffix("]]")).is_some() {
                continue;
            }
            return true;
        }
    }
    false
}

fn has_duplicate_locator_issue(fm: &Value) -> bool {
    let Some(sources) = fm.get("sources").and_then(Value::as_array) else {
        return false;
    };
    let mut seen: HashSet<String> = HashSet::new();
    for src in sources {
        if let Some(loc) = src.get("locator").and_then(Value::as_str) {
            let norm = normalize_locator(loc);
            if !norm.is_empty() && !seen.insert(norm) {
                return true;
            }
        }
    }
    false
}

fn check_same_page_ref_conflict(slug: &str, fm: &Value) -> Result<()> {
    let Some(sources) = fm.get("sources").and_then(Value::as_array) else {
        return Ok(());
    };
    let mut ref_to_loc: HashMap<String, String> = HashMap::new();
    for src in sources {
        let Some(ref_id) = src.get("ref_id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if ref_id.is_empty() {
            continue;
        }
        let loc = src
            .get("locator")
            .and_then(Value::as_str)
            .map(locator_key)
            .unwrap_or_default();
        if let Some(prev_loc) = ref_to_loc.get(ref_id) {
            if *prev_loc != loc {
                return Err(CoreError::Wiki(format!(
                    "page `{slug}` has conflicting locators for ref_id `{ref_id}` (`{prev_loc}` vs `{loc}`)"
                )));
            }
        } else {
            ref_to_loc.insert(ref_id.to_owned(), loc);
        }
    }
    Ok(())
}

struct UnionFind {
    parent: Vec<usize>,
    size: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            size: vec![1; n],
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union_capped(&mut self, a: usize, b: usize, max_size: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb || self.size[ra] + self.size[rb] > max_size {
            return;
        }
        if self.size[ra] < self.size[rb] {
            self.parent[ra] = rb;
            self.size[rb] += self.size[ra];
        } else {
            self.parent[rb] = ra;
            self.size[ra] += self.size[rb];
        }
    }
}

fn source_count(fm: &Value) -> usize {
    fm.get("sources")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0)
}

fn truncate_for_p29(body: &str, max_chars: usize) -> String {
    if body.chars().count() <= max_chars {
        return body.to_owned();
    }
    let stance_raw = extract_section_body(body, SECTION_MY_STANCE).trim();
    if stance_raw.is_empty() {
        return truncate_wiki_body_for_prompt(body, max_chars);
    }
    let stance_block = format!("{SECTION_MY_STANCE}\n{stance_raw}");
    if stance_block.chars().count() >= max_chars {
        return stance_block.chars().take(max_chars).collect();
    }
    let parsed_secs = split_level2_sections(body);
    let mut non_stance_parts = Vec::new();
    if !parsed_secs.preamble.trim().is_empty() {
        non_stance_parts.push(parsed_secs.preamble.trim().to_owned());
    }
    for (heading, content) in parsed_secs.sections {
        if section_bucket(&heading) != SECTION_MY_STANCE {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                non_stance_parts.push(heading);
            } else {
                non_stance_parts.push(format!("{heading}\n{trimmed}"));
            }
        }
    }
    let non_stance = non_stance_parts.join("\n\n");
    let remaining = max_chars.saturating_sub(stance_block.chars().count() + 2);
    if remaining == 0 || non_stance.is_empty() {
        return stance_block;
    }
    format!(
        "{}\n\n{stance_block}",
        truncate_wiki_body_for_prompt(&non_stance, remaining)
    )
}

/// Read-only scan producing deterministic structural repairs and optional P29-verified semantic
/// merge groups. Only `text_embeddings` cache may be written; Markdown and Git are untouched.
pub(super) async fn scan_consolidation(
    store: &WikiStore,
    db: &Database,
    llm: &LlmClient,
    encoder: Option<&dyn TextEncoder>,
) -> Result<WikiConsolidationPlan> {
    let page_total = store.page_count()?;
    let summaries = if page_total == 0 {
        Vec::new()
    } else {
        store.list(None, 1, page_total as usize)?
    };

    let mut pages: BTreeMap<String, LoadedPage> = BTreeMap::new();
    for summary in summaries {
        let Ok(raw) = store.read_raw(&summary.slug) else {
            continue;
        };
        let hash = sha256_hex(&raw);
        let parsed = frontmatter::parse(&raw, None);
        let page_type = parsed.page_type().unwrap_or("").to_owned();
        if !WIKI_PAGE_TYPES.contains(&page_type.as_str()) {
            continue;
        }
        let fm = serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({}));
        let title = fm
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&summary.title)
            .to_owned();
        pages.insert(
            summary.slug.clone(),
            LoadedPage {
                slug: summary.slug,
                page_type,
                title,
                hash,
                raw,
                parsed,
                fm,
            },
        );
    }

    let mut structural_repairs: Vec<WikiStructuralRepair> = Vec::new();
    let mut merge_groups: Vec<WikiMergeGroup> = Vec::new();
    let mut move_targets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut collision_excluded: HashSet<String> = HashSet::new();

    for page in pages.values() {
        if !slug_matches_type(&page.slug, &page.page_type)
            && let Some(target) = compute_move_target(&page.slug, &page.page_type)
        {
            move_targets
                .entry(target)
                .or_default()
                .push(page.slug.clone());
        }
        if has_related_block_issue(&page.parsed.body) {
            structural_repairs.push(WikiStructuralRepair {
                repair_id: format!("{}:{}", WikiRepairKind::RelatedBlock.as_str(), page.slug),
                kind: WikiRepairKind::RelatedBlock,
                slug: page.slug.clone(),
                target_slug: None,
            });
        }
        if has_duplicate_locator_issue(&page.fm) {
            structural_repairs.push(WikiStructuralRepair {
                repair_id: format!(
                    "{}:{}",
                    WikiRepairKind::DuplicateLocator.as_str(),
                    page.slug
                ),
                kind: WikiRepairKind::DuplicateLocator,
                slug: page.slug.clone(),
                target_slug: None,
            });
        }
    }

    for (target, mut slugs) in move_targets {
        slugs.sort();
        if let Some(existing_target) = pages.get(&target) {
            let same_type: Vec<String> = slugs
                .into_iter()
                .filter(|s| pages.get(s).is_some_and(|p| p.page_type == existing_target.page_type))
                .collect();
            if !same_type.is_empty() {
                collision_excluded.insert(target.clone());
                for s in &same_type {
                    collision_excluded.insert(s.clone());
                }
                merge_groups.push(WikiMergeGroup {
                    group_id: format!("merge:{target}"),
                    reason: WikiMergeReason::SlugCollision,
                    canonical_slug: target,
                    merge_slugs: same_type,
                    rationale: String::new(),
                    preview_summary: String::new(),
                });
            }
        } else if let Some(first) = slugs.into_iter().next() {
            structural_repairs.push(WikiStructuralRepair {
                repair_id: format!("{}:{}", WikiRepairKind::MoveSlug.as_str(), first),
                kind: WikiRepairKind::MoveSlug,
                slug: first,
                target_slug: Some(target),
            });
        }
    }

    // Semantic clustering + P29 verification.
    let mut semantic_status = WikiSemanticStatus::Complete;
    let semantic_candidates: Vec<&LoadedPage> = pages
        .values()
        .filter(|p| !collision_excluded.contains(&p.slug))
        .collect();

    if encoder.is_none() {
        semantic_status = WikiSemanticStatus::EmbedderUnavailable;
    } else if semantic_candidates.len() >= 2 {
        let Some(enc) = encoder else {
            unreachable!();
        };
        let items: Vec<EmbedCacheItem> = semantic_candidates
                    .iter()
                    .map(|p| EmbedCacheItem::wiki_page(&p.slug, &p.title, &p.parsed.body))
                    .collect();
                match embed_title_body_cached(enc, db, &items) {
                    Err(err) => {
                        warn!("consolidation scan embedding cache failed: {err}");
                        semantic_status = WikiSemanticStatus::EmbedderUnavailable;
                    }
                    Ok(vecs) => {
                        let mut edges: Vec<(f64, usize, usize)> = Vec::new();
                        for i in 0..semantic_candidates.len() {
                            for j in (i + 1)..semantic_candidates.len() {
                                if semantic_candidates[i].page_type
                                    != semantic_candidates[j].page_type
                                {
                                    continue;
                                }
                                let sim = cosine_similarity(&vecs[i], &vecs[j]);
                                if sim.is_finite() && sim >= CONSOLIDATION_COSINE_THRESHOLD {
                                    edges.push((sim, i, j));
                                }
                            }
                        }
                        edges.sort_by(|a, b| {
                            b.0.total_cmp(&a.0)
                                .then_with(|| {
                                    semantic_candidates[a.1]
                                        .slug
                                        .cmp(&semantic_candidates[b.1].slug)
                                })
                                .then_with(|| {
                                    semantic_candidates[a.2]
                                        .slug
                                        .cmp(&semantic_candidates[b.2].slug)
                                })
                        });

                        let mut uf = UnionFind::new(semantic_candidates.len());
                        for (_, i, j) in edges {
                            uf.union_capped(i, j, CONSOLIDATION_MAX_CLUSTER_SIZE);
                        }

                        let mut by_root: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                        for i in 0..semantic_candidates.len() {
                            by_root.entry(uf.find(i)).or_default().push(i);
                        }
                        let mut clusters: Vec<Vec<usize>> = by_root
                            .into_values()
                            .filter(|c| c.len() >= 2)
                            .collect();
                        clusters.sort_by(|a, b| {
                            semantic_candidates[a[0]]
                                .slug
                                .cmp(&semantic_candidates[b[0]].slug)
                        });

                        for cluster in clusters {
                            let cluster_slugs: HashSet<&str> = cluster
                                .iter()
                                .map(|&i| semantic_candidates[i].slug.as_str())
                                .collect();
                            let payload: Vec<Value> = cluster
                                .iter()
                                .map(|&i| {
                                    let p = semantic_candidates[i];
                                    json!({
                                        "slug": p.slug,
                                        "type": p.page_type,
                                        "title": p.title,
                                        "links": p.fm.get("links").cloned().unwrap_or_else(|| json!([])),
                                        "body_md": truncate_for_p29(&p.parsed.body, P29_BODY_CHAR_BUDGET),
                                    })
                                })
                                .collect();
                            let pages_json = serde_json::to_string_pretty(&payload)
                                .unwrap_or_else(|_| "[]".to_owned());
                            let prompt = p29_wiki_consolidation_verify(&pages_json);
                            let resp: Result<P29Response> = with_llm_priority(
                                LlmPriority::Foreground,
                                llm.chat_json(&prompt.system, &prompt.user),
                            )
                            .await;
                            match resp {
                                Err(err) => {
                                    warn!("P29 consolidation verify failed for cluster: {err}");
                                    semantic_status = WikiSemanticStatus::LlmFailed;
                                }
                                Ok(parsed_resp) => {
                                    let mut used_in_cluster: HashSet<String> = HashSet::new();
                                    for group in parsed_resp.groups {
                                        let mut deduped: Vec<String> = Vec::new();
                                        let mut seen_local: HashSet<String> = HashSet::new();
                                        let mut valid = true;
                                        for slug in group.slugs {
                                            let s = slug.trim().to_owned();
                                            if !cluster_slugs.contains(s.as_str()) {
                                                valid = false;
                                                break;
                                            }
                                            if seen_local.insert(s.clone()) {
                                                deduped.push(s);
                                            }
                                        }
                                        if !valid || deduped.len() < 2 {
                                            continue;
                                        }
                                        if deduped.iter().any(|s| used_in_cluster.contains(s)) {
                                            continue;
                                        }
                                        deduped.sort_by(|a, b| {
                                            let pa = &pages[a];
                                            let pb = &pages[b];
                                            let a_ok = slug_matches_type(&pa.slug, &pa.page_type);
                                            let b_ok = slug_matches_type(&pb.slug, &pb.page_type);
                                            b_ok.cmp(&a_ok)
                                                .then_with(|| {
                                                    source_count(&pb.fm).cmp(&source_count(&pa.fm))
                                                })
                                                .then_with(|| pa.slug.cmp(&pb.slug))
                                        });
                                        let canonical = deduped.remove(0);
                                        deduped.sort();
                                        used_in_cluster.insert(canonical.clone());
                                        for s in &deduped {
                                            used_in_cluster.insert(s.clone());
                                        }
                                        merge_groups.push(WikiMergeGroup {
                                            group_id: format!("merge:{canonical}"),
                                            reason: WikiMergeReason::Semantic,
                                            canonical_slug: canonical,
                                            merge_slugs: deduped,
                                            rationale: group.rationale.trim().to_owned(),
                                            preview_summary: group
                                                .preview_summary
                                                .trim()
                                                .to_owned(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
    }

    structural_repairs.sort_by(|a, b| a.repair_id.cmp(&b.repair_id));
    merge_groups.sort_by(|a, b| a.group_id.cmp(&b.group_id));

    let mut page_hashes: BTreeMap<String, String> = BTreeMap::new();
    for r in &structural_repairs {
        if let Some(p) = pages.get(&r.slug) {
            page_hashes.insert(p.slug.clone(), p.hash.clone());
        }
    }
    for g in &merge_groups {
        if let Some(p) = pages.get(&g.canonical_slug) {
            page_hashes.insert(p.slug.clone(), p.hash.clone());
        }
        for s in &g.merge_slugs {
            if let Some(p) = pages.get(s) {
                page_hashes.insert(p.slug.clone(), p.hash.clone());
            }
        }
    }

    Ok(WikiConsolidationPlan {
        page_hashes,
        structural_repairs,
        merge_groups,
        semantic_status,
    })
}

fn slug_dir(slug: &str) -> &str {
    slug.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn resolve_rel_path(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|p| !p.is_empty()).collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn strip_wiki_target_wrappers(raw: &str) -> (&str, &str, &str) {
    let (w_prefix, after_w) = match raw.strip_prefix("W:") {
        Some(rest) => ("W:", rest),
        None => ("", raw),
    };
    let (p_prefix, after_p) = match after_w.strip_prefix("pages/") {
        Some(rest) => ("pages/", rest),
        None => ("", after_w),
    };
    let (core, md_suffix) = match after_p.strip_suffix(".md") {
        Some(rest) => (rest, ".md"),
        None => (after_p, ""),
    };
    // Pack prefixes/suffix via caller; helper below uses exact slices.
    let _ = (w_prefix, p_prefix, md_suffix);
    (p_prefix, core, md_suffix)
}

fn normalize_wiki_target(raw: &str) -> String {
    let trimmed = raw.trim();
    let s = trimmed.strip_prefix("W:").unwrap_or(trimmed);
    let s = s.strip_prefix("pages/").unwrap_or(s);
    let s = s.strip_suffix(".md").unwrap_or(s);
    s.to_owned()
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

fn is_external_or_anchor(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || url.starts_with("//")
        || url.starts_with('#')
}

fn is_bare_w_slug_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-')
}

fn resolve_md_link_target(url_path: &str, base_dir: &str) -> Option<String> {
    if url_path.starts_with("./") || url_path.starts_with("../") {
        resolve_rel_path(base_dir, url_path)
            .map(|p| normalize_wiki_target(&p))
    } else {
        Some(normalize_wiki_target(url_path))
    }
}

fn is_wiki_page_md_link(url_path: &str) -> bool {
    let lower = url_path.to_ascii_lowercase();
    if lower.ends_with(".md") {
        return true;
    }
    let last_seg = url_path.rsplit('/').next().unwrap_or(url_path);
    !last_seg.contains('.')
}

fn rewrite_local_md_links_to_slug(text: &str, orig_dir: &str) -> String {
    map_outside_code(text, |para| {
        let bytes = para.as_bytes();
        let mut out = String::with_capacity(para.len());
        let mut i = 0usize;
        while i < bytes.len() {
            let is_image = i > 0 && bytes[i - 1] == b'!';
            if !is_image
                && bytes[i] == b'['
                && let Some(label_end) = para[i + 1..].find("](").map(|p| i + 1 + p)
                && !para[i + 1..label_end].contains('\n')
                && !para[i + 1..label_end].contains('[')
                && let Some(url_end) = para[label_end + 2..].find(')').map(|p| label_end + 2 + p)
                && !para[label_end + 2..url_end].contains('\n')
            {
                let label = &para[i + 1..label_end];
                let url = &para[label_end + 2..url_end];
                if !is_external_or_anchor(url) {
                    let (url_path, anchor) = match url.find('#') {
                        Some(pos) => (&url[..pos], &url[pos..]),
                        None => (url, ""),
                    };
                    if (url_path.starts_with("./") || url_path.starts_with("../"))
                        && is_wiki_page_md_link(url_path)
                        && let Some(resolved) = resolve_md_link_target(url_path, orig_dir)
                    {
                        out.push_str(&format!("[{label}]({resolved}.md{anchor})"));
                        i = url_end + 1;
                        continue;
                    }
                }
            }
            let ch = para[i..].chars().next().expect("utf8");
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    })
}

fn map_outside_code(text: &str, mut transform_para: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut para = String::new();
    let mut fence: Option<(char, usize)> = None;

    let flush_para = |para: &mut String, out: &mut String, transform: &mut dyn FnMut(&str) -> String| {
        if para.is_empty() {
            return;
        }
        let bytes = para.as_bytes();
        let mut plain_start = 0usize;
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let mut end = i;
                while end < bytes.len() && bytes[end] == b'`' {
                    end += 1;
                }
                let run_len = end - i;
                if let Some(close_start) = find_closing_backticks(bytes, end, run_len) {
                    if plain_start < i {
                        out.push_str(&transform(&para[plain_start..i]));
                    }
                    let close_end = close_start + run_len;
                    out.push_str(&para[i..close_end]);
                    i = close_end;
                    plain_start = i;
                    continue;
                }
                i = end;
            } else {
                i += 1;
            }
        }
        if plain_start < para.len() {
            out.push_str(&transform(&para[plain_start..]));
        }
        para.clear();
    };

    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if advance_fence(&mut fence, line) {
            flush_para(&mut para, &mut out, &mut transform_para);
            out.push_str(raw_line);
        } else if line.trim().is_empty() {
            flush_para(&mut para, &mut out, &mut transform_para);
            out.push_str(raw_line);
        } else {
            para.push_str(raw_line);
        }
    }
    flush_para(&mut para, &mut out, &mut transform_para);
    out
}

fn rewrite_inline_refs_segment(
    seg: &str,
    self_slug: &str,
    self_title: &str,
    base_dir: &str,
    renames: &BTreeMap<String, String>,
) -> (String, bool) {
    let bytes = seg.as_bytes();
    let mut out = String::with_capacity(seg.len());
    let mut hit_rename = false;
    let mut i = 0usize;
    while i < bytes.len() {
        // 1. [[target]] or [[target|label]] or [[pages/target.md]]
        if bytes[i] == b'[' && bytes.get(i + 1) == Some(&b'[')
            && let Some(close) = seg[i + 2..].find("]]").map(|p| i + 2 + p)
        {
            let inner = &seg[i + 2..close];
            if !inner.contains('\n') && !inner.contains("[[") {
                let (raw_target, label) = match inner.split_once('|') {
                    Some((t, l)) => (t.trim(), Some(l)),
                    None => (inner.trim(), None),
                };
                let (p_prefix, core, md_suffix) = strip_wiki_target_wrappers(raw_target);
                let norm = core.to_owned();
                if let Some(new_slug) = renames.get(&norm) {
                    hit_rename = true;
                    if new_slug == self_slug {
                        out.push_str(label.unwrap_or(self_title));
                    } else if let Some(lbl) = label {
                        out.push_str(&format!("[[{p_prefix}{new_slug}{md_suffix}|{lbl}]]"));
                    } else {
                        out.push_str(&format!("[[{p_prefix}{new_slug}{md_suffix}]]"));
                    }
                    i = close + 2;
                    continue;
                }
            }
        }
        // 2. [W:target]
        if bytes[i] == b'[' && seg[i..].starts_with("[W:")
            && let Some(close) = seg[i + 3..].find(']').map(|p| i + 3 + p)
        {
            let raw_target = &seg[i + 3..close];
            let norm = normalize_wiki_target(raw_target);
            if let Some(new_slug) = renames.get(&norm) {
                hit_rename = true;
                if new_slug == self_slug {
                    out.push_str(self_title);
                } else {
                    out.push_str(&format!("[W:{new_slug}]"));
                }
                i = close + 1;
                continue;
            }
        }
        // 3. Local Markdown link [text](url) (exclude image syntax)
        let is_image = i > 0 && bytes[i - 1] == b'!';
        if !is_image
            && bytes[i] == b'['
            && let Some(label_end) = seg[i + 1..].find("](").map(|p| i + 1 + p)
            && !seg[i + 1..label_end].contains('\n')
            && !seg[i + 1..label_end].contains('[')
            && let Some(url_end) = seg[label_end + 2..].find(')').map(|p| label_end + 2 + p)
            && !seg[label_end + 2..url_end].contains('\n')
        {
            let label = &seg[i + 1..label_end];
            let url = &seg[label_end + 2..url_end];
            if !is_external_or_anchor(url) {
                let (url_path, anchor) = match url.find('#') {
                    Some(pos) => (&url[..pos], &url[pos..]),
                    None => (url, ""),
                };
                if is_wiki_page_md_link(url_path)
                    && let Some(norm) = resolve_md_link_target(url_path, base_dir)
                    && let Some(new_slug) = renames.get(&norm)
                {
                    hit_rename = true;
                    if new_slug == self_slug {
                        out.push_str(label);
                    } else {
                        out.push_str(&format!("[{label}]({new_slug}.md{anchor})"));
                    }
                    i = url_end + 1;
                    continue;
                }
            }
        }
        // 4. Bare W:target
        if seg[i..].starts_with("W:") {
            let valid_prev = i == 0
                || !matches!(bytes[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b':' | b'[');
            if valid_prev {
                let mut end = i + 2;
                while end < bytes.len() && is_bare_w_slug_char(bytes[end]) {
                    end += 1;
                }
                while end > i + 2 && bytes[end - 1] == b'.' {
                    end -= 1;
                }
                if end > i + 2 {
                    let raw_target = &seg[i + 2..end];
                    let norm = normalize_wiki_target(raw_target);
                    if let Some(new_slug) = renames.get(&norm) {
                        hit_rename = true;
                        if new_slug == self_slug {
                            out.push_str(self_title);
                        } else {
                            out.push_str("W:");
                            out.push_str(new_slug);
                        }
                        i = end;
                        continue;
                    }
                }
            }
        }

        let ch = seg[i..].chars().next().expect("utf8");
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, hit_rename)
}

fn rewrite_body_refs(
    body: &str,
    self_slug: &str,
    self_title: &str,
    base_dir: &str,
    renames: &BTreeMap<String, String>,
) -> (String, bool) {
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut out = String::with_capacity(body.len());
    let mut fence: Option<(char, usize)> = None;
    let mut in_rel_block = false;
    let mut seen_rel_targets: HashSet<String> = HashSet::new();
    let mut normal_chunk = String::new();
    let mut hit_rename = false;

    let flush_normal = |chunk: &mut String, out: &mut String, hit_rename: &mut bool| {
        if chunk.is_empty() {
            return;
        }
        let rewritten = map_outside_code(chunk, |seg| {
            let (s, hit) = rewrite_inline_refs_segment(seg, self_slug, self_title, base_dir, renames);
            if hit {
                *hit_rename = true;
            }
            s
        });
        out.push_str(&rewritten);
        chunk.clear();
    };

    for raw_line in lines {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if advance_fence(&mut fence, line) {
            in_rel_block = false;
            normal_chunk.push_str(raw_line);
            continue;
        }
        if matches!(parse_markdown_heading(line), Some((3, "关联页面"))) {
            flush_normal(&mut normal_chunk, &mut out, &mut hit_rename);
            in_rel_block = true;
            seen_rel_targets.clear();
            out.push_str(raw_line);
            continue;
        }
        if in_rel_block {
            let t = line.trim();
            if t.is_empty() {
                out.push_str(raw_line);
                continue;
            }
            if let Some(inner) = t.strip_prefix("- [[").and_then(|s| s.strip_suffix("]]"))
                && !inner.contains("[[")
                && !inner.contains("]]")
            {
                let (raw_target, _) = match inner.split_once('|') {
                    Some((tgt, lbl)) => (tgt.trim(), Some(lbl)),
                    None => (inner.trim(), None),
                };
                let norm = normalize_wiki_target(raw_target);
                if let Some(new_target) = renames.get(&norm) {
                    hit_rename = true;
                    if new_target == self_slug || !seen_rel_targets.insert(new_target.clone()) {
                        continue;
                    }
                    let eol = &raw_line[line.len()..];
                    out.push_str(&format!("- [[{new_target}]]{eol}"));
                } else {
                    // Preserve unmatched related-block lines verbatim (including any |label or prefix/suffix).
                    seen_rel_targets.insert(norm);
                    out.push_str(raw_line);
                }
                continue;
            }
            in_rel_block = false;
        }
        normal_chunk.push_str(raw_line);
    }
    flush_normal(&mut normal_chunk, &mut out, &mut hit_rename);
    (out, hit_rename)
}

fn rewrite_frontmatter_links(fm: &mut Value, self_slug: &str, renames: &BTreeMap<String, String>) -> bool {
    let Some(arr) = fm.get_mut("links").and_then(Value::as_array_mut) else {
        return false;
    };
    let any_hit = arr.iter().any(|link| {
        link.get("target")
            .and_then(Value::as_str)
            .is_some_and(|raw| renames.contains_key(&normalize_wiki_target(raw)))
    });
    if !any_hit {
        return false;
    }
    let mut new_links: Vec<Value> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for mut link in arr.drain(..) {
        let Some(raw_target) = link.get("target").and_then(Value::as_str).map(str::to_owned) else {
            new_links.push(link);
            continue;
        };
        let norm = normalize_wiki_target(&raw_target);
        let mapped = renames.get(&norm).cloned().unwrap_or(raw_target);
        if normalize_wiki_target(&mapped) == self_slug {
            continue;
        }
        let relation = link
            .get("relation")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if seen.insert((normalize_wiki_target(&mapped), relation)) {
            if let Some(obj) = link.as_object_mut() {
                obj.insert("target".to_owned(), Value::String(mapped));
            }
            new_links.push(link);
        }
    }
    *arr = new_links;
    true
}

fn dedup_single_page_sources(fm: &mut Value, body: &str) -> Result<String> {
    let Some(arr) = fm.get("sources").and_then(Value::as_array).cloned() else {
        return Ok(body.to_owned());
    };
    let mut kept: Vec<Value> = Vec::new();
    let mut norm_loc_to_ref: HashMap<String, String> = HashMap::new();
    let mut ref_map: HashMap<String, String> = HashMap::new();
    for src in arr {
        let ref_id = src
            .get("ref_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let norm = src
            .get("locator")
            .and_then(Value::as_str)
            .map(normalize_locator)
            .unwrap_or_default();
        if !norm.is_empty()
            && let Some(existing_ref) = norm_loc_to_ref.get(&norm)
        {
            if !ref_id.is_empty() {
                ref_map.insert(ref_id, existing_ref.clone());
            }
            continue;
        }
        if !norm.is_empty() && !ref_id.is_empty() {
            norm_loc_to_ref.insert(norm, ref_id);
        }
        kept.push(src);
    }
    if let Some(obj) = fm.as_object_mut() {
        obj.insert("sources".to_owned(), Value::Array(kept));
    }
    Ok(rewrite_citations(body, &ref_map))
}

struct ParsedSections {
    preamble: String,
    sections: Vec<(String, String)>, // (raw_heading_line, body)
}

fn split_level2_sections(body: &str) -> ParsedSections {
    let mut fence: Option<(char, usize)> = None;
    let mut preamble = String::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current: Option<(String, String)> = None;

    for raw_line in body.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let in_fence = advance_fence(&mut fence, line);
        if !in_fence && let Some((2, _)) = parse_markdown_heading(line) {
            if let Some(prev) = current.take() {
                sections.push(prev);
            }
            current = Some((line.to_owned(), String::new()));
            continue;
        }
        if let Some((_, ref mut buf)) = current {
            buf.push_str(raw_line);
        } else {
            preamble.push_str(raw_line);
        }
    }
    if let Some(prev) = current {
        sections.push(prev);
    }
    ParsedSections { preamble, sections }
}

fn strip_leading_h1(preamble: &str) -> String {
    let mut out = String::new();
    let mut skipped_h1 = false;
    for raw_line in preamble.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if !skipped_h1 && line.trim().is_empty() {
            continue;
        }
        if !skipped_h1 && matches!(parse_markdown_heading(line), Some((1, _))) {
            skipped_h1 = true;
            continue;
        }
        skipped_h1 = true;
        out.push_str(raw_line);
    }
    out
}

fn is_bullet_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    if let Some(first) = trimmed.chars().next() {
        if matches!(first, '-' | '*' | '+') {
            return trimmed[first.len_utf8()..].starts_with(char::is_whitespace);
        }
        let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0
            && trimmed.as_bytes().get(digits) == Some(&b'.')
            && trimmed[digits + 1..].starts_with(char::is_whitespace)
        {
            return true;
        }
    }
    false
}

fn merge_epistemic_blocks(blocks: &[String], is_stance: bool) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    let mut single_bullet_idx: HashMap<String, usize> = HashMap::new();

    for block in blocks {
        let trimmed = block.trim_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        if is_stance && is_empty_or_placeholder_stance(&normalize_section_text(trimmed)) {
            continue;
        }
        let lines: Vec<&str> = trimmed.lines().collect();
        let mut fence: Option<(char, usize)> = None;
        let mut i = 0usize;
        while i < lines.len() {
            let line = lines[i];
            let in_fence = advance_fence(&mut fence, line);
            if in_fence {
                out_lines.push(line.to_owned());
                i += 1;
                continue;
            }
            if is_stance && is_empty_or_placeholder_stance(&normalize_section_text(line)) {
                i += 1;
                continue;
            }
            let has_indented_cont = lines
                .get(i + 1)
                .is_some_and(|next| {
                    !next.trim().is_empty()
                        && (next.starts_with(' ') || next.starts_with('\t'))
                });
            let is_top_level_single = !line.starts_with(' ')
                && !line.starts_with('\t')
                && is_bullet_start(line)
                && !has_indented_cont;
            if is_top_level_single {
                let key = normalize_line(line);
                if !key.is_empty() {
                    if let Some(&idx) = single_bullet_idx.get(&key) {
                        let mut existing_cites: HashSet<String> =
                            extract_citations(&out_lines[idx]).into_iter().collect();
                        for cite in extract_citations(line) {
                            if existing_cites.insert(cite.clone()) {
                                out_lines[idx].push(' ');
                                out_lines[idx].push('[');
                                out_lines[idx].push_str(&cite);
                                out_lines[idx].push(']');
                            }
                        }
                        i += 1;
                        continue;
                    }
                    single_bullet_idx.insert(key, out_lines.len());
                }
            }
            out_lines.push(line.to_owned());
            i += 1;
        }
    }

    if is_stance && out_lines.iter().all(|l| l.trim().is_empty()) {
        EMPTY_STANCE_PLACEHOLDER.to_owned()
    } else {
        out_lines.join("\n")
    }
}

fn extract_leading_date(item_text: &str) -> Option<String> {
    let mut s = item_text.trim_start();
    if let Some(first) = s.chars().next()
        && matches!(first, '-' | '*' | '+')
        && s[first.len_utf8()..].starts_with(char::is_whitespace)
    {
        s = s[first.len_utf8()..].trim_start();
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        Some(s[..10].to_owned())
    } else {
        None
    }
}

fn merge_evolution_blocks(blocks: &[String], merged_slugs: &[String], today: &str) -> String {
    let mut entries: Vec<(String, usize, String)> = Vec::new();
    let mut order = 0usize;

    for block in blocks {
        let mut fence: Option<(char, usize)> = None;
        let mut current_date = String::new();
        let mut current_lines: Vec<String> = Vec::new();
        let flush = |date: &str,
                     lines: &mut Vec<String>,
                     entries: &mut Vec<(String, usize, String)>,
                     order: &mut usize| {
            if !lines.is_empty() {
                entries.push((date.to_owned(), *order, lines.join("\n")));
                *order += 1;
                lines.clear();
            }
        };
        for line in block.lines() {
            if advance_fence(&mut fence, line) {
                current_lines.push(line.to_owned());
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let is_top_bullet = !line.starts_with(' ')
                && !line.starts_with('\t')
                && is_bullet_start(line);
            if is_top_bullet {
                flush(&current_date, &mut current_lines, &mut entries, &mut order);
                if let Some(d) = extract_leading_date(line) {
                    current_date = d;
                }
                current_lines.push(line.to_owned());
            } else if !current_lines.is_empty() {
                current_lines.push(line.to_owned());
            } else {
                if let Some(d) = extract_leading_date(line) {
                    current_date = d;
                }
                current_lines.push(line.to_owned());
            }
        }
        flush(&current_date, &mut current_lines, &mut entries, &mut order);
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut lines: Vec<String> = entries.into_iter().map(|(_, _, text)| text).collect();
    let joined = merged_slugs
        .iter()
        .map(|s| format!("`{s}`"))
        .collect::<Vec<_>>()
        .join("、");
    lines.push(format!("- {today}: 知识合并：并入 {joined}。"));
    lines.join("\n")
}

fn merge_string_union(pages: &[&Value], field: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for fm in pages {
        if let Some(arr) = fm.get(field).and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim)
                    && !s.is_empty()
                    && seen.insert(s.to_owned())
                {
                    out.push(Value::String(s.to_owned()));
                }
            }
        }
    }
    out
}

fn merge_link_union(pages: &[&Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for fm in pages {
        if let Some(arr) = fm.get("links").and_then(Value::as_array) {
            for v in arr {
                if let (Some(t), Some(r)) = (
                    v.get("target").and_then(Value::as_str).map(str::trim),
                    v.get("relation").and_then(Value::as_str).map(str::trim),
                ) && !t.is_empty()
                    && !r.is_empty()
                    && seen.insert((t.to_owned(), r.to_owned()))
                {
                    out.push(v.clone());
                }
            }
        }
    }
    out
}

fn section_bucket(heading_line: &str) -> &'static str {
    let Some((_, title)) = parse_markdown_heading(heading_line) else {
        return "other";
    };
    if is_stance_heading_title(title) {
        return SECTION_MY_STANCE;
    }
    if heading_line.eq_ignore_ascii_case(SECTION_FACT) {
        SECTION_FACT
    } else if heading_line.eq_ignore_ascii_case(SECTION_EXT_VIEW) {
        SECTION_EXT_VIEW
    } else if heading_line.eq_ignore_ascii_case(SECTION_AI_INFERENCE) {
        SECTION_AI_INFERENCE
    } else if heading_line.eq_ignore_ascii_case(SECTION_EVOLUTION) {
        SECTION_EVOLUTION
    } else {
        "other"
    }
}

fn collapse_renames(raw_renames: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for start in raw_renames.keys() {
        let mut cur = start.as_str();
        for _ in 0..raw_renames.len() + 1 {
            if let Some(next) = raw_renames.get(cur) {
                cur = next.as_str();
            } else {
                break;
            }
        }
        if cur != start.as_str() {
            out.insert(start.clone(), cur.to_owned());
        }
    }
    out
}

fn git2_consolidate_commit(
    store: &WikiStore,
    write_slugs: &[String],
    remove_slugs: &[String],
    commit_summary: &str,
    rollback: &mut GitRollbackState,
) -> Result<String> {
    let repo = Repository::open(store.repo_root())
        .map_err(|e| CoreError::Wiki(format!("git2 open failed: {e}")))?;
    let head_ref = repo
        .head()
        .map_err(|e| CoreError::Wiki(format!("git2 head failed: {e}")))?;
    let head_commit = head_ref
        .peel_to_commit()
        .map_err(|e| CoreError::Wiki(format!("git2 head commit failed: {e}")))?;
    let head_tree = head_commit
        .tree()
        .map_err(|e| CoreError::Wiki(format!("git2 head tree failed: {e}")))?;

    let to_rel = |slug: &str| -> Result<PathBuf> {
        let abs = store.wiki_root().join(format!("{slug}.md"));
        abs.strip_prefix(store.repo_root())
            .map(Path::to_path_buf)
            .map_err(|e| CoreError::Wiki(format!("failed to compute repo-relative path: {e}")))
    };

    let mut write_rels: Vec<(PathBuf, PathBuf)> = Vec::new();
    for s in write_slugs {
        let abs = store.wiki_root().join(format!("{s}.md"));
        let rel = to_rel(s)?;
        write_rels.push((rel, abs));
    }
    let mut remove_rels: Vec<PathBuf> = Vec::new();
    for s in remove_slugs {
        remove_rels.push(to_rel(s)?);
    }

    // Save original index entries before any commit or index update for atomic rollback.
    let mut index = repo
        .index()
        .map_err(|e| CoreError::Wiki(format!("git2 index failed: {e}")))?;
    rollback.orig_index_entries.clear();
    for (rel, _) in &write_rels {
        rollback
            .orig_index_entries
            .push((rel.clone(), index.get_path(rel, 0)));
    }
    for rel in &remove_rels {
        rollback
            .orig_index_entries
            .push((rel.clone(), index.get_path(rel, 0)));
    }

    let mut updater = git2::build::TreeUpdateBuilder::new();
    for (rel, abs) in &write_rels {
        let oid = repo
            .blob_path(abs)
            .map_err(|e| CoreError::Wiki(format!("git2 blob_path failed: {e}")))?;
        updater.upsert(rel, oid, git2::FileMode::Blob);
    }
    for rel in &remove_rels {
        if head_tree.get_path(rel).is_ok() {
            updater.remove(rel);
        }
    }
    let new_tree_oid = updater
        .create_updated(&repo, &head_tree)
        .map_err(|e| CoreError::Wiki(format!("git2 TreeUpdateBuilder failed: {e}")))?;
    let new_tree = repo
        .find_tree(new_tree_oid)
        .map_err(|e| CoreError::Wiki(format!("git2 find_tree failed: {e}")))?;

    let sig = repo
        .signature()
        .or_else(|_| Signature::now("llm-wiki", "llm-wiki@localhost"))
        .map_err(|e| CoreError::Wiki(format!("git2 signature failed: {e}")))?;
    let commit_oid = repo
        .commit(
            Some("HEAD"),
            &sig,
            &sig,
            commit_summary,
            &new_tree,
            &[&head_commit],
        )
        .map_err(|e| CoreError::Wiki(format!("git2 commit failed: {e}")))?;
    rollback.old_head = Some(head_commit.id());

    for (rel, _) in &write_rels {
        index
            .add_path(rel)
            .map_err(|e| CoreError::Wiki(format!("git2 index add_path failed: {e}")))?;
    }
    for rel in &remove_rels {
        if let Err(err) = index.remove_path(rel)
            && err.code() != git2::ErrorCode::NotFound
        {
            return Err(CoreError::Wiki(format!("git2 index remove_path failed: {err}")));
        }
    }
    index
        .write()
        .map_err(|e| CoreError::Wiki(format!("git2 index write failed: {e}")))?;
    rollback.index_updated = true;

    Ok(commit_oid.to_string())
}

fn rollback_git_state(state: &GitRollbackState) {
    let Ok(repo) = Repository::open(&state.repo_root) else {
        warn!("consolidate rollback failed to open git repository");
        return;
    };
    if let Some(old_oid) = state.old_head {
        match repo.head() {
            Ok(head_ref) if head_ref.is_branch() => {
                if let Err(err) = head_ref
                    .resolve()
                    .and_then(|mut r| r.set_target(old_oid, "consolidate rollback"))
                {
                    warn!("consolidate rollback failed to rewind branch HEAD: {err}");
                }
            }
            _ => {
                if let Err(err) = repo.set_head_detached(old_oid) {
                    warn!("consolidate rollback failed to rewind detached HEAD: {err}");
                }
            }
        }
    }
    if state.index_updated || !state.orig_index_entries.is_empty() {
        match repo.index() {
            Ok(mut index) => {
                for (rel, entry_opt) in &state.orig_index_entries {
                    match entry_opt {
                        Some(entry) => {
                            if let Err(err) = index.add(entry) {
                                warn!(path = %rel.display(), "consolidate rollback failed to restore index entry: {err}");
                            }
                        }
                        None => {
                            if let Err(err) = index.remove_path(rel)
                                && err.code() != git2::ErrorCode::NotFound
                            {
                                warn!(path = %rel.display(), "consolidate rollback failed to remove index entry: {err}");
                            }
                        }
                    }
                }
                if let Err(err) = index.write() {
                    warn!("consolidate rollback failed to write index: {err}");
                }
            }
            Err(err) => warn!("consolidate rollback failed to open index: {err}"),
        }
    }
}

/// Validates and atomically applies a user-selected consolidation plan inside the serialized
/// writer actor.
pub(super) fn apply_consolidation(
    store: &WikiStore,
    db: &Database,
    encoder: Option<&dyn TextEncoder>,
    plan: WikiConsolidationPlan,
) -> Result<WikiCommitReport> {
    if plan.structural_repairs.is_empty() && plan.merge_groups.is_empty() {
        return Err(CoreError::Wiki(
            "consolidation plan must contain at least one repair or merge group".to_owned(),
        ));
    }

    // Load all current indexed pages.
    let page_total = store.page_count()?;
    let summaries = if page_total == 0 {
        Vec::new()
    } else {
        store.list(None, 1, page_total as usize)?
    };
    let current_slugs: HashSet<String> = summaries.iter().map(|s| s.slug.clone()).collect();

    let mut referenced_slugs: BTreeSet<String> = BTreeSet::new();
    for r in &plan.structural_repairs {
        referenced_slugs.insert(r.slug.clone());
    }
    for g in &plan.merge_groups {
        referenced_slugs.insert(g.canonical_slug.clone());
        for s in &g.merge_slugs {
            referenced_slugs.insert(s.clone());
        }
    }

    // Reject path traversal / forged slugs and verify page_hashes match disk read_raw bytes.
    let mut loaded_ref: HashMap<String, LoadedPage> = HashMap::new();
    for slug in &referenced_slugs {
        if slug.trim().is_empty() || slug.contains("..") || slug.starts_with('/') {
            return Err(CoreError::Wiki(format!("invalid wiki slug `{slug}`")));
        }
        let expected_hash = plan.page_hashes.get(slug);
        if !current_slugs.contains(slug) {
            if expected_hash.is_some() {
                return Err(CoreError::Wiki(STALE_PLAN_ERROR.to_owned()));
            }
            return Err(CoreError::Wiki(format!("unknown wiki slug `{slug}`")));
        }
        let Some(expected) = expected_hash else {
            return Err(CoreError::Wiki(STALE_PLAN_ERROR.to_owned()));
        };
        let raw = store
            .read_raw(slug)
            .map_err(|_| CoreError::Wiki(STALE_PLAN_ERROR.to_owned()))?;
        let hash = sha256_hex(&raw);
        if &hash != expected {
            return Err(CoreError::Wiki(STALE_PLAN_ERROR.to_owned()));
        }
        let parsed = frontmatter::parse(&raw, None);
        let page_type = parsed.page_type().unwrap_or("").to_owned();
        let fm = serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({}));
        let title = fm
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(slug)
            .to_owned();
        loaded_ref.insert(
            slug.clone(),
            LoadedPage {
                slug: slug.clone(),
                page_type,
                title,
                hash,
                raw,
                parsed,
                fm,
            },
        );
    }

    // Validate merge groups: non-empty, same type, pairwise disjoint.
    let mut used_in_merges: HashSet<String> = HashSet::new();
    for g in &plan.merge_groups {
        if g.merge_slugs.is_empty() {
            return Err(CoreError::Wiki(format!(
                "merge group `{}` has empty merge_slugs",
                g.group_id
            )));
        }
        if g.merge_slugs.iter().any(|s| s == &g.canonical_slug) {
            return Err(CoreError::Wiki(format!(
                "merge group `{}` includes canonical_slug in merge_slugs",
                g.group_id
            )));
        }
        let canon = &loaded_ref[&g.canonical_slug];
        if !used_in_merges.insert(g.canonical_slug.clone()) {
            return Err(CoreError::Wiki(format!(
                "slug `{}` appears in multiple merge groups",
                g.canonical_slug
            )));
        }
        for s in &g.merge_slugs {
            if !used_in_merges.insert(s.clone()) {
                return Err(CoreError::Wiki(format!(
                    "slug `{s}` appears in multiple merge groups"
                )));
            }
            if loaded_ref[s].page_type != canon.page_type {
                return Err(CoreError::Wiki(format!(
                    "merge group `{}` mixes different page types (`{}` vs `{}`)",
                    g.group_id, canon.page_type, loaded_ref[s].page_type
                )));
            }
        }
    }

    // Validate move_slug repairs by recomputing target_slug.
    let mut validated_moves: BTreeMap<String, String> = BTreeMap::new();
    for r in &plan.structural_repairs {
        if r.kind == WikiRepairKind::MoveSlug {
            let p = &loaded_ref[&r.slug];
            if slug_matches_type(&r.slug, &p.page_type) {
                return Err(CoreError::Wiki(format!(
                    "slug `{}` already matches type `{}` directory",
                    r.slug, p.page_type
                )));
            }
            let expected = compute_move_target(&r.slug, &p.page_type).ok_or_else(|| {
                CoreError::Wiki(format!("cannot compute target directory for `{}`", r.slug))
            })?;
            if r.target_slug.as_deref() != Some(expected.as_str()) {
                return Err(CoreError::Wiki(format!(
                    "move_slug target mismatch for `{}`: expected `{expected}`, got `{:?}`",
                    r.slug, r.target_slug
                )));
            }
            if store.wiki_root().join(format!("{expected}.md")).exists() {
                return Err(CoreError::Wiki(format!(
                    "move_slug target `{expected}` already exists on disk"
                )));
            }
            validated_moves.insert(r.slug.clone(), expected);
        }
    }

    // Verify final paths are unique across all surviving pages.
    let merged_away: HashSet<String> = plan
        .merge_groups
        .iter()
        .flat_map(|g| g.merge_slugs.iter().cloned())
        .collect();
    let mut final_dests: HashSet<String> = HashSet::new();
    for slug in &current_slugs {
        if merged_away.contains(slug) {
            continue;
        }
        let dest = validated_moves.get(slug).unwrap_or(slug).clone();
        if !final_dests.insert(dest.clone()) {
            return Err(CoreError::Wiki(format!(
                "multiple surviving pages map to final slug `{dest}`"
            )));
        }
    }

    // Reuse verified contents for all referenced slugs; read remaining pages once.
    let mut working: BTreeMap<String, WorkingPage> = BTreeMap::new();
    for slug in &current_slugs {
        if let Some(verified) = loaded_ref.remove(slug) {
            working.insert(
                slug.clone(),
                WorkingPage {
                    title: verified.title,
                    fm: verified.fm,
                    body: verified.parsed.body,
                    orig_raw: verified.raw,
                    orig_slug: slug.clone(),
                    did_relocate: false,
                },
            );
            continue;
        }
        let raw = store
            .read_raw(slug)
            .map_err(|_| CoreError::Wiki(STALE_PLAN_ERROR.to_owned()))?;
        let parsed = frontmatter::parse(&raw, None);
        let fm = serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({}));
        let title = fm
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(slug)
            .to_owned();
        working.insert(
            slug.clone(),
            WorkingPage {
                title,
                fm,
                body: parsed.body,
                orig_raw: raw,
                orig_slug: slug.clone(),
                did_relocate: false,
            },
        );
    }

    let now = Utc::now();
    let timestamp = now.to_rfc3339();
    let today = now.format("%Y-%m-%d").to_string();
    let mut mutated_slugs: BTreeSet<String> = BTreeSet::new();
    let mut raw_renames: BTreeMap<String, String> = BTreeMap::new();
    let mut removed_slugs: BTreeSet<String> = BTreeSet::new();
    let mut applied_repair_count = 0usize;

    // Step 1: selected duplicate_locator repairs (skip merged-away pages).
    for r in &plan.structural_repairs {
        if r.kind != WikiRepairKind::DuplicateLocator || merged_away.contains(&r.slug) {
            continue;
        }
        if let Some(wp) = working.get_mut(&r.slug) {
            check_same_page_ref_conflict(&r.slug, &wp.fm)?;
            wp.body = dedup_single_page_sources(&mut wp.fm, &wp.body)?;
            mutated_slugs.insert(r.slug.clone());
            applied_repair_count += 1;
        }
    }

    // Step 2: merge groups (canonical first, then merge_slugs asc).
    let mut canonical_final_seeds: Vec<String> = Vec::new();
    let mut applied_group_count = 0usize;
    for g in &plan.merge_groups {
        let mut sorted_merges = g.merge_slugs.clone();
        sorted_merges.sort();
        let mut input_slugs = vec![g.canonical_slug.clone()];
        input_slugs.extend(sorted_merges.iter().cloned());

        for s in &input_slugs {
            if let Some(wp) = working.get(s) {
                check_same_page_ref_conflict(s, &wp.fm)?;
            }
        }

        let mut merged_sources: Vec<Value> = Vec::new();
        let mut norm_loc_to_new_ref: HashMap<String, String> = HashMap::new();
        let mut collected_rel_targets: Vec<String> = Vec::new();
        let mut seen_rel: HashSet<String> = HashSet::new();
        let mut input_fms: Vec<Value> = Vec::new();
        let mut preambles: Vec<String> = Vec::new();
        let mut fact_blocks: Vec<String> = Vec::new();
        let mut ext_blocks: Vec<String> = Vec::new();
        let mut stance_blocks: Vec<String> = Vec::new();
        let mut inf_blocks: Vec<String> = Vec::new();
        let mut evo_blocks: Vec<String> = Vec::new();
        let mut other_sections: Vec<(String, Vec<String>)> = Vec::new();

        for (idx, s) in input_slugs.iter().enumerate() {
            let wp = working.get(s).ok_or_else(|| {
                CoreError::Wiki(format!("missing page `{s}` during merge"))
            })?;
            let (body_no_rel, rel_targets) = strip_related_blocks(&wp.body);
            for t in rel_targets {
                let clean = t.trim().to_owned();
                if !clean.is_empty() && seen_rel.insert(clean.clone()) {
                    collected_rel_targets.push(clean);
                }
            }
            // Resolve relative Markdown wiki links only when directory changes during merge.
            let body_links_abs = if slug_dir(&wp.orig_slug) != slug_dir(&g.canonical_slug) {
                rewrite_local_md_links_to_slug(&body_no_rel, slug_dir(&wp.orig_slug))
            } else {
                body_no_rel
            };

            // Strip dangling `[Sn]` NOT defined in this page's own sources before renumbering.
            let own_sources = wp
                .fm
                .get("sources")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let own_refs: HashSet<String> = own_sources
                .iter()
                .filter_map(|src| src.get("ref_id").and_then(Value::as_str).map(str::trim))
                .filter(|r| !r.is_empty())
                .map(str::to_owned)
                .collect();
            let body_clean_cites = map_citations(&body_links_abs, |ref_id| {
                if own_refs.contains(ref_id) {
                    Some(ref_id.to_owned())
                } else {
                    None
                }
            });

            // Assign unified S1..Sn IDs across merged group.
            let mut page_ref_map: HashMap<String, String> = HashMap::new();
            for src in own_sources {
                let orig_ref = src
                    .get("ref_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                let norm = src
                    .get("locator")
                    .and_then(Value::as_str)
                    .map(normalize_locator)
                    .unwrap_or_default();
                let new_ref = if !norm.is_empty()
                    && let Some(existing) = norm_loc_to_new_ref.get(&norm)
                {
                    existing.clone()
                } else {
                    let assigned = format!("S{}", merged_sources.len() + 1);
                    let mut cloned = src.clone();
                    if let Some(obj) = cloned.as_object_mut() {
                        obj.insert("ref_id".to_owned(), Value::String(assigned.clone()));
                    }
                    if !norm.is_empty() {
                        norm_loc_to_new_ref.insert(norm, assigned.clone());
                    }
                    merged_sources.push(cloned);
                    assigned
                };
                if !orig_ref.is_empty() {
                    page_ref_map.insert(orig_ref, new_ref);
                }
            }
            let rewritten_body = rewrite_citations(&body_clean_cites, &page_ref_map);
            let parsed_secs = split_level2_sections(&rewritten_body);
            let pre = if idx == 0 {
                parsed_secs.preamble.trim_end().to_owned()
            } else {
                strip_leading_h1(&parsed_secs.preamble).trim().to_owned()
            };
            if !pre.is_empty() {
                preambles.push(pre);
            }
            for (heading, content) in parsed_secs.sections {
                match section_bucket(&heading) {
                    SECTION_FACT => fact_blocks.push(content),
                    SECTION_EXT_VIEW => ext_blocks.push(content),
                    SECTION_MY_STANCE => stance_blocks.push(content),
                    SECTION_AI_INFERENCE => inf_blocks.push(content),
                    SECTION_EVOLUTION => evo_blocks.push(content),
                    _ => {
                        if let Some((_, existing_blocks)) = other_sections
                            .iter_mut()
                            .find(|(h, _)| h.eq_ignore_ascii_case(&heading))
                        {
                            existing_blocks.push(content);
                        } else {
                            other_sections.push((heading, vec![content]));
                        }
                    }
                }
            }
            input_fms.push(wp.fm.clone());
        }

        let fm_refs: Vec<&Value> = input_fms.iter().collect();
        let mut merged_fm = input_fms[0].clone();
        if let Some(obj) = merged_fm.as_object_mut() {
            obj.insert("directions".to_owned(), Value::Array(merge_string_union(&fm_refs, "directions")));
            obj.insert(
                "methodologies_applied".to_owned(),
                Value::Array(merge_string_union(&fm_refs, "methodologies_applied")),
            );
            obj.insert("links".to_owned(), Value::Array(merge_link_union(&fm_refs)));
            obj.insert("sources".to_owned(), Value::Array(merged_sources));
        }

        let mut body_parts: Vec<String> = Vec::new();
        let preamble_joined = preambles.join("\n\n");
        if !preamble_joined.trim().is_empty() {
            body_parts.push(preamble_joined);
        }
        body_parts.push(format!("{SECTION_FACT}\n{}", merge_epistemic_blocks(&fact_blocks, false)));
        body_parts.push(format!("{SECTION_EXT_VIEW}\n{}", merge_epistemic_blocks(&ext_blocks, false)));
        body_parts.push(format!("{SECTION_MY_STANCE}\n{}", merge_epistemic_blocks(&stance_blocks, true)));
        body_parts.push(format!("{SECTION_AI_INFERENCE}\n{}", merge_epistemic_blocks(&inf_blocks, false)));
        for (heading, blocks) in other_sections {
            let joined = blocks
                .iter()
                .map(|b| b.trim_matches(['\r', '\n']))
                .filter(|b| !b.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            body_parts.push(format!("{heading}\n{joined}"));
        }
        body_parts.push(format!(
            "{SECTION_EVOLUTION}\n{}",
            merge_evolution_blocks(&evo_blocks, &sorted_merges, &today)
        ));
        let mut merged_body = body_parts.join("\n\n");
        merged_body.push('\n');
        if !collected_rel_targets.is_empty() {
            merged_body.push_str("\n### 关联页面\n");
            for t in collected_rel_targets {
                merged_body.push_str(&format!("- [[{t}]]\n"));
            }
        }

        if let Some(canon_wp) = working.get_mut(&g.canonical_slug) {
            canon_wp.fm = merged_fm;
            canon_wp.body = merged_body;
        }
        for s in sorted_merges {
            working.remove(&s);
            removed_slugs.insert(s.clone());
            raw_renames.insert(s, g.canonical_slug.clone());
        }
        mutated_slugs.insert(g.canonical_slug.clone());
        canonical_final_seeds.push(g.canonical_slug.clone());
        applied_group_count += 1;
    }

    // Step 3: selected move_slug repairs (skip if already merged away).
    let mut moved_final_slugs: Vec<String> = Vec::new();
    for (old_slug, new_slug) in validated_moves {
        if removed_slugs.contains(&old_slug) {
            continue;
        }
        let Some(mut wp) = working.remove(&old_slug) else {
            continue;
        };
        if !wp.did_relocate && slug_dir(&wp.orig_slug) != slug_dir(&new_slug) {
            wp.body = rewrite_local_md_links_to_slug(&wp.body, slug_dir(&wp.orig_slug));
            wp.did_relocate = true;
        }
        if let Some(obj) = wp.fm.as_object_mut() {
            obj.insert("id".to_owned(), Value::String(new_slug.clone()));
        }
        working.insert(new_slug.clone(), wp);
        removed_slugs.insert(old_slug.clone());
        raw_renames.insert(old_slug, new_slug.clone());
        mutated_slugs.insert(new_slug.clone());
        moved_final_slugs.push(new_slug);
        applied_repair_count += 1;
    }

    // Step 4: chain-collapsed rename table.
    let renames = collapse_renames(&raw_renames);
    let resolve_final = |slug: &str| -> String {
        renames.get(slug).cloned().unwrap_or_else(|| slug.to_owned())
    };
    let final_mutated: BTreeSet<String> = mutated_slugs
        .iter()
        .map(|s| resolve_final(s))
        .filter(|s| working.contains_key(s))
        .collect();
    let final_canonicals: BTreeSet<String> = canonical_final_seeds
        .iter()
        .map(|s| resolve_final(s))
        .filter(|s| working.contains_key(s))
        .collect();
    let mut related_repair_targets: BTreeSet<String> = BTreeSet::new();
    for r in &plan.structural_repairs {
        if r.kind == WikiRepairKind::RelatedBlock && !merged_away.contains(&r.slug) {
            let final_slug = resolve_final(&r.slug);
            if working.contains_key(&final_slug) {
                related_repair_targets.insert(final_slug);
                applied_repair_count += 1;
            }
        }
    }

    // Step 5: full-library reference rewrite (only mutate pages actually hitting `renames`).
    let mut dirty_slugs: BTreeSet<String> = final_mutated.clone();
    dirty_slugs.extend(related_repair_targets.iter().cloned());
    if !renames.is_empty() {
        let keys: Vec<String> = working.keys().cloned().collect();
        for slug in keys {
            if let Some(wp) = working.get_mut(&slug) {
                let links_hit = rewrite_frontmatter_links(&mut wp.fm, &slug, &renames);
                let base_dir = if wp.did_relocate { "" } else { slug_dir(&wp.orig_slug) };
                let (new_body, body_hit) =
                    rewrite_body_refs(&wp.body, &slug, &wp.title, base_dir, &renames);
                if body_hit {
                    wp.body = new_body;
                }
                if links_hit || body_hit {
                    dirty_slugs.insert(slug);
                }
            }
        }
    }

    // Step 6: normalize_related_block ONLY on merged canonical pages and selected related_block repairs.
    let mut norm_targets: BTreeSet<String> = final_canonicals.clone();
    norm_targets.extend(related_repair_targets.iter().cloned());
    for slug in norm_targets {
        if let Some(wp) = working.get_mut(&slug) {
            wp.body = normalize_related_block(&wp.fm, &wp.body);
            dirty_slugs.insert(slug);
        }
    }

    // Bump updated_at only for pages mutated by merge/move/repair (NOT reference-only rewrites).
    let mut all_touched_report: BTreeSet<String> = final_mutated.clone();
    all_touched_report.extend(related_repair_targets.iter().cloned());
    for slug in &all_touched_report {
        if let Some(wp) = working.get_mut(slug)
            && let Some(obj) = wp.fm.as_object_mut()
        {
            obj.insert("updated_at".to_owned(), Value::String(timestamp.clone()));
        }
    }

    // Step 7: strict schema, section, unique [MY_STANCE], and citation validation on merged canonicals.
    for slug in &final_canonicals {
        let wp = &working[slug];
        let fm_map = json_frontmatter_to_yaml_map(&wp.fm)?;
        if let Err(err) = store.validate_frontmatter_strict(&fm_map) {
            return Err(CoreError::Wiki(format!(
                "consolidated page `{slug}` schema validation failed: {err}"
            )));
        }
        for header in REQUIRED_SECTIONS {
            if !has_section_heading(&wp.body, header) {
                return Err(CoreError::Wiki(format!(
                    "consolidated page `{slug}` missing required section `{header}`"
                )));
            }
        }
        let stance_count = count_stance_headings(&wp.body);
        if stance_count > 1 {
            return Err(CoreError::Wiki(format!(
                "consolidated page `{slug}` contains {stance_count} duplicate `{SECTION_MY_STANCE}` headings"
            )));
        }
        let defined_refs: HashSet<&str> = wp
            .fm
            .get("sources")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.get("ref_id").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        for ref_id in extract_citations(&wp.body) {
            if !defined_refs.contains(ref_id.as_str()) {
                return Err(CoreError::Wiki(format!(
                    "consolidated page `{slug}` cites undefined `[{ref_id}]`"
                )));
            }
        }
    }

    // Serialize dirty pages.
    let mut writes: Vec<(String, String)> = Vec::new();
    for slug in &dirty_slugs {
        let Some(wp) = working.get(slug) else {
            continue;
        };
        let fm_map = json_frontmatter_to_yaml_map(&wp.fm)?;
        let clean_body = wp.body.trim_start_matches('\n');
        let serialized = frontmatter::write(&fm_map, clean_body)
            .map_err(|e| CoreError::Wiki(format!("frontmatter::write failed for `{slug}`: {e}")))?;
        if serialized != wp.orig_raw || wp.orig_slug != *slug {
            writes.push((slug.clone(), serialized));
        }
    }

    // Collect remove list (only slugs not overwritten in `writes`).
    let write_set: HashSet<&str> = writes.iter().map(|(s, _)| s.as_str()).collect();
    let removes: Vec<String> = removed_slugs
        .iter()
        .filter(|s| !write_set.contains(s.as_str()))
        .cloned()
        .collect();

    let mut snapshot_slugs: Vec<String> = writes.iter().map(|(s, _)| s.clone()).collect();
    snapshot_slugs.extend(removes.iter().cloned());
    let snapshots = snapshot_target_pages(store, &snapshot_slugs)?;

    // Atomic file writes then old-file deletions.
    for (slug, content) in &writes {
        let path = store.wiki_root().join(format!("{slug}.md"));
        if let Err(err) = write_file_atomic(&path, content) {
            restore_page_snapshots(&snapshots);
            return Err(err);
        }
    }
    for slug in &removes {
        let path = store.wiki_root().join(format!("{slug}.md"));
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            restore_page_snapshots(&snapshots);
            return Err(CoreError::Io(err));
        }
    }

    let commit_summary = format!(
        "wiki(consolidate): 合并 {applied_group_count} 组、修复 {applied_repair_count} 处"
    );
    let write_slugs: Vec<String> = writes.iter().map(|(s, _)| s.clone()).collect();
    let mut rollback_state = GitRollbackState {
        repo_root: store.repo_root().to_path_buf(),
        old_head: None,
        orig_index_entries: Vec::new(),
        index_updated: false,
    };

    let commit_hash = match db.rewrite_wiki_source_refs(&renames, || {
        git2_consolidate_commit(store, &write_slugs, &removes, &commit_summary, &mut rollback_state)
    }) {
        Ok(hash) => hash,
        Err(err) => {
            restore_page_snapshots(&snapshots);
            rollback_git_state(&rollback_state);
            return Err(err);
        }
    };

    // Post-commit cache rebuilds (soft-fail with warnings only).
    if let Err(err) = store.engine().rebuild_index(store.wiki_name()) {
        warn!("consolidation rebuild_index failed after commit: {err}");
    }
    let old_vec_keys: Vec<String> = removes.iter().map(|s| format!("wiki:{s}")).collect();
    if let Err(err) = db.delete_text_embeddings_by_keys(&old_vec_keys) {
        warn!("consolidation failed to delete stale wiki embeddings: {err}");
    }
    if let Some(enc) = encoder {
        let mut refresh_slugs: BTreeSet<String> = final_canonicals;
        for m in moved_final_slugs {
            refresh_slugs.insert(resolve_final(&m));
        }
        let refresh_items: Vec<EmbedCacheItem> = refresh_slugs
            .iter()
            .filter_map(|s| {
                let wp = working.get(s)?;
                Some(EmbedCacheItem::wiki_page(s, &wp.title, &wp.body))
            })
            .collect();
        if !refresh_items.is_empty()
            && let Err(err) = embed_title_body_cached(enc, db, &refresh_items)
        {
            warn!("consolidation failed to refresh wiki embeddings: {err}");
        }
    }

    Ok(WikiCommitReport {
        commit_hash,
        commit_summary,
        touched_slugs: all_touched_report.into_iter().collect(),
        methodologies_used: Vec::new(),
        profile_suggestions_added: 0,
        repaired_via_p08: false,
        skipped: false,
    })
}
