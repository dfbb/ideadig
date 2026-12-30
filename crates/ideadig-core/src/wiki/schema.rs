//! Wiki config/schema initialization, frontmatter conversion, and Markdown section parsing.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use llm_wiki_engine::config::{Tokenizer, load_global, save_global};
use serde_json::{Value, json};

use super::{
    DEFAULT_WIKI_NAME, EMPTY_STANCE_PLACEHOLDER, REQUIRED_SECTIONS, SCHEMA_DESCRIPTIONS,
    SECTION_MY_STANCE, WIKI_PAGE_TYPES,
};
use crate::config::write_file_atomic;
use crate::error::{CoreError, Result};

// ---------------------------------------------------------------------------
// Schema, config, diff, and section helpers
// ---------------------------------------------------------------------------

fn normalize_wiki_compare_path(path: &Path) -> PathBuf {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        resolved
    }
}

pub(super) fn ensure_jieba_global_config(config_path: &Path, raw_repo_root: &Path) -> Result<bool> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }

    if !config_path.exists() {
        write_file_atomic(
            config_path,
            "[index]\ntokenizer = \"jieba\"\n\n[graph]\nsnapshot = false\n",
        )?;
        return Ok(false);
    }

    let mut cfg = load_global(config_path)
        .map_err(|e| CoreError::Wiki(format!("failed to load llm-wiki config: {e}")))?;
    let mut dirty = false;
    let mut rebound = false;

    let target_root = normalize_wiki_compare_path(raw_repo_root);
    let before_len = cfg.wikis.len();
    cfg.wikis.retain(|entry| {
        if entry.name != DEFAULT_WIKI_NAME {
            return true;
        }
        normalize_wiki_compare_path(&entry.path) == target_root
    });
    if cfg.wikis.len() != before_len {
        rebound = true;
        dirty = true;
    }

    if cfg.index.tokenizer != Tokenizer::Jieba || cfg.graph.snapshot {
        cfg.index.tokenizer = Tokenizer::Jieba;
        cfg.graph.snapshot = false;
        dirty = true;
    }

    if dirty {
        save_global(&cfg, config_path)
            .map_err(|e| CoreError::Wiki(format!("failed to save llm-wiki config: {e}")))?;
    }
    Ok(rebound)
}

pub(super) fn ensure_ideadig_schemas(repo_root: &Path) -> Result<bool> {
    let schemas_dir = repo_root.join("schemas");
    fs::create_dir_all(&schemas_dir)?;
    let mut changed = false;

    for (type_name, desc) in SCHEMA_DESCRIPTIONS {
        let schema_path = schemas_dir.join(format!("{type_name}.json"));
        let schema_json = build_page_schema(type_name, desc);
        let serialized = serde_json::to_string_pretty(&schema_json)?;
        let needs_write = match fs::read_to_string(&schema_path) {
            Ok(existing) => existing != serialized,
            Err(_) => true,
        };
        if needs_write {
            write_file_atomic(&schema_path, &serialized)?;
            changed = true;
        }
    }

    Ok(changed)
}

fn build_page_schema(type_name: &str, description: &str) -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": format!("IdeaDig {type_name} page"),
        "description": description,
        "type": "object",
        "required": [
            "id",
            "type",
            "title",
            "directions",
            "confidence",
            "updated_at",
            "methodologies_applied",
            "sources",
            "links"
        ],
        "properties": {
            "id": { "type": "string", "minLength": 1 },
            "type": { "type": "string", "const": type_name, "x-keyword": true },
            "title": { "type": "string", "minLength": 1 },
            "directions": {
                "type": "array",
                "items": { "type": "string" },
                "x-keyword": true
            },
            "confidence": {
                "type": "number",
                "minimum": 0.0,
                "maximum": 1.0
            },
            "updated_at": { "type": "string", "minLength": 1 },
            "methodologies_applied": {
                "type": "array",
                "items": { "type": "string" }
            },
            "sources": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["ref_id", "kind", "title", "locator", "captured_at"],
                    "properties": {
                        "ref_id": { "type": "string", "minLength": 1 },
                        "kind": { "type": "string", "minLength": 1 },
                        "title": { "type": "string" },
                        "locator": { "type": "string", "minLength": 1 },
                        "captured_at": { "type": "string", "minLength": 1 }
                    },
                    "additionalProperties": true
                }
            },
            "links": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["target", "relation"],
                    "properties": {
                        "target": { "type": "string", "minLength": 1 },
                        "relation": {
                            "type": "string",
                            "enum": ["builds_on", "supports", "contradicts", "inspires"]
                        }
                    },
                    "additionalProperties": true
                }
            }
        },
        "x-wiki-types": {
            type_name: description
        },
        "additionalProperties": true
    })
}

pub(super) fn schema_summary_json() -> String {
    json!({
        "allowed_types": WIKI_PAGE_TYPES,
        "required_frontmatter_fields": [
            "id", "type", "title", "directions", "confidence (0.0..=1.0)",
            "updated_at", "methodologies_applied", "sources[{ref_id,kind,title,locator,captured_at}]",
            "links[{target,relation in builds_on|supports|contradicts|inspires}]"
        ],
        "required_body_sections": REQUIRED_SECTIONS,
    })
    .to_string()
}

pub(super) fn json_frontmatter_to_yaml_map(val: &Value) -> Result<BTreeMap<String, serde_yaml::Value>> {
    let obj = val
        .as_object()
        .ok_or_else(|| CoreError::Wiki("frontmatter must be a JSON object".to_owned()))?;
    let mut map = BTreeMap::new();
    for (k, v) in obj {
        let yaml_v: serde_yaml::Value = serde_yaml::to_value(v)?;
        map.insert(k.clone(), yaml_v);
    }
    Ok(map)
}

pub(super) fn parse_markdown_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    Some((hashes, rest.trim()))
}

pub(super) fn is_stance_heading_title(title: &str) -> bool {
    title.to_ascii_uppercase().contains("[MY_STANCE]") || title.contains("个人立场")
}

pub(super) fn count_stance_headings(body_md: &str) -> usize {
    body_md
        .lines()
        .filter_map(parse_markdown_heading)
        .filter(|(_, title)| is_stance_heading_title(title))
        .count()
}

pub(super) fn has_section_heading(body_md: &str, section_header: &str) -> bool {
    let Some((target_level, target_title)) = parse_markdown_heading(section_header) else {
        return false;
    };
    body_md
        .lines()
        .filter_map(parse_markdown_heading)
        .any(|(level, title)| level == target_level && title.eq_ignore_ascii_case(target_title))
}

pub(super) fn extract_section_body<'a>(body_md: &'a str, section_header: &str) -> &'a str {
    let Some((target_level, target_title)) = parse_markdown_heading(section_header) else {
        return "";
    };
    let match_stance = section_header == SECTION_MY_STANCE;

    let mut offset = 0usize;
    let mut found: Option<(usize, usize)> = None;

    for raw_line in body_md.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if let Some((level, title)) = parse_markdown_heading(line) {
            if let Some((found_level, body_start)) = found {
                if level <= found_level {
                    return &body_md[body_start..line_start];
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

    match found {
        Some((_, body_start)) => &body_md[body_start..],
        None => "",
    }
}

pub(super) fn normalize_section_text(section: &str) -> String {
    section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn is_empty_or_placeholder_stance(normalized: &str) -> bool {
    if normalized.is_empty() {
        return true;
    }
    let stripped = normalized
        .trim_start_matches('-')
        .trim_start_matches('*')
        .trim();
    stripped == EMPTY_STANCE_PLACEHOLDER || stripped == "尚无已确认个人立场"
}

