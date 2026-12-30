//! `WikiStore` wrapper around `llm-wiki-engine` and embedded `git2` history/search/read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use git2::{Repository, Sort};
use llm_wiki_engine::WikiEngine;
use llm_wiki_engine::config::TypeStrictness;
use llm_wiki_engine::frontmatter;
use llm_wiki_engine::git as wiki_git;
use llm_wiki_engine::ops::{
    ContentReadResult, GraphParams, GraphRenderFormat, ListParams, SearchParams, content_read,
    graph_build, list as wiki_list, search as wiki_search, spaces_create,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use super::diff::compute_tree_diff_for_path;
use super::schema::{ensure_ideadig_schemas, ensure_jieba_global_config};
use super::{DEFAULT_WIKI_NAME, WIKI_PAGES_SUBDIR};
use crate::error::{CoreError, Result};
use crate::paths::AppPaths;

// ---------------------------------------------------------------------------
// Public read/query DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSearchHit {
    pub slug: String,
    pub uri: String,
    pub title: String,
    pub score: f32,
    pub confidence: f32,
    pub excerpt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPageSummary {
    pub slug: String,
    pub uri: String,
    pub title: String,
    pub page_type: String,
    pub status: String,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPage {
    pub slug: String,
    pub title: String,
    pub page_type: String,
    pub frontmatter: Value,
    pub body_md: String,
    pub raw_markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiGraphSnapshot {
    pub node_count: usize,
    pub edge_count: usize,
    pub rendered_json: String,
    pub graph: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiHistoryCommit {
    pub hash: String,
    pub date: String,
    pub message: String,
    pub author: String,
    pub diff: String,
}

// ---------------------------------------------------------------------------
// WikiStore (read/query + embedded llm-wiki-engine & git2)
// ---------------------------------------------------------------------------

/// Read/query facade over an in-process `llm_wiki_engine::WikiEngine` and embedded `git2`.
pub struct WikiStore {
    engine: Arc<WikiEngine>,
    repo_root: PathBuf,
    wiki_root: PathBuf,
    config_path: PathBuf,
    wiki_name: String,
}

impl WikiStore {
    /// Initializes (or opens) the IdeaDig LLM Wiki space under `<data_dir>/wiki`,
    /// writing `<data_dir>/cache/llm-wiki/config.toml` with `[index]\ntokenizer = "jieba"`,
    /// installing the 6 typed JSON schemas, and mounting the Tantivy index.
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let config_path = paths.wiki_config_path();
        let raw_repo_root = paths.wiki_dir();

        let rebound = ensure_jieba_global_config(&config_path, &raw_repo_root)?;

        spaces_create(
            &raw_repo_root,
            DEFAULT_WIKI_NAME,
            Some("IdeaDig Personal LLM Wiki"),
            false,
            true,
            &config_path,
            None,
            Some(WIKI_PAGES_SUBDIR),
        )
        .map_err(|e| CoreError::Wiki(format!("spaces_create failed: {e}")))?;

        let schemas_written = ensure_ideadig_schemas(&raw_repo_root)?;
        if schemas_written {
            let _ = wiki_git::commit(&raw_repo_root, "chore(wiki): initialize IdeaDig schemas");
        }

        let engine = WikiEngine::build(&config_path)
            .map_err(|e| CoreError::Wiki(format!("WikiEngine::build failed: {e}")))?;

        // Ensure index exists and matches the custom IdeaDig schemas + jieba tokenizer.
        if schemas_written || rebound {
            engine
                .rebuild_index(DEFAULT_WIKI_NAME)
                .map_err(|e| CoreError::Wiki(format!("rebuild_index failed: {e}")))?;
        } else if let Err(err) = engine.schema_rebuild(DEFAULT_WIKI_NAME) {
            warn!("schema_rebuild fell back to full rebuild_index: {err}");
            engine
                .rebuild_index(DEFAULT_WIKI_NAME)
                .map_err(|e| CoreError::Wiki(format!("rebuild_index failed: {e}")))?;
        }

        let (repo_root, wiki_root) = engine
            .with_state(|state| {
                let space = state.space(DEFAULT_WIKI_NAME)?;
                Ok((space.repo_root.clone(), space.wiki_root.clone()))
            })
            .map_err(|e| CoreError::Wiki(format!("failed to inspect mounted wiki space: {e}")))?;

        Ok(Self {
            engine: Arc::new(engine),
            repo_root,
            wiki_root,
            config_path,
            wiki_name: DEFAULT_WIKI_NAME.to_owned(),
        })
    }

    pub fn engine(&self) -> &Arc<WikiEngine> {
        &self.engine
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    pub fn wiki_root(&self) -> &Path {
        &self.wiki_root
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn wiki_name(&self) -> &str {
        &self.wiki_name
    }

    /// Executes BM25 full-text search via `llm-wiki-engine` (with `jieba` tokenizer).
    pub fn search(
        &self,
        query: &str,
        type_filter: Option<&str>,
        top_k: usize,
    ) -> Result<Vec<WikiSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        let wiki_name = self.wiki_name.clone();
        let params = SearchParams {
            query: trimmed,
            type_filter,
            no_excerpt: false,
            top_k: Some(top_k),
            include_sections: false,
            cross_wiki: false,
            status: None,
            tags: Vec::new(),
            tags_mode: None,
            min_confidence: None,
        };

        let result = self
            .engine
            .with_state(|state| wiki_search(state, &wiki_name, &params))
            .map_err(|e| CoreError::Wiki(format!("wiki search failed: {e}")))?;

        Ok(result
            .results
            .into_iter()
            .map(|r| WikiSearchHit {
                slug: r.slug.to_string(),
                uri: r.uri,
                title: r.title,
                score: r.score,
                confidence: r.confidence,
                excerpt: r.excerpt,
            })
            .collect())
    }

    /// Reads the raw Markdown file (including YAML frontmatter) for a page slug.
    pub fn read_raw(&self, slug: &str) -> Result<String> {
        let wiki_name = self.wiki_name.clone();
        let res = self
            .engine
            .with_state(|state| content_read(state, slug, Some(&wiki_name), false, false))
            .map_err(|e| CoreError::NotFound(format!("wiki page `{slug}`: {e}")))?;

        match res {
            ContentReadResult::Page(raw) => Ok(raw),
            ContentReadResult::Assets(_) | ContentReadResult::Binary => {
                Err(CoreError::Wiki(format!("wiki slug `{slug}` is not a Markdown page")))
            }
        }
    }

    /// Reads and parses a Wiki page into structured frontmatter + Markdown body.
    pub fn read(&self, slug: &str) -> Result<WikiPage> {
        let raw = self.read_raw(slug)?;
        let parsed = frontmatter::parse(&raw, None);
        let title = parsed.title().unwrap_or(slug).to_owned();
        let page_type = parsed.page_type().unwrap_or("digest").to_owned();
        let fm_json = serde_json::to_value(&parsed.frontmatter)?;

        Ok(WikiPage {
            slug: slug.to_owned(),
            title,
            page_type,
            frontmatter: fm_json,
            body_md: parsed.body,
            raw_markdown: raw,
        })
    }

    pub fn page_count(&self) -> Result<u32> {
        self.engine
            .with_state(|state| {
                let space = state.space(&self.wiki_name)?;
                Ok(space.index_manager.searcher()?.num_docs() as u32)
            })
            .map_err(|e| CoreError::Wiki(format!("wiki count failed: {e}")))
    }

    /// Lists indexed Wiki pages, optionally filtered by page type.
    pub fn list(
        &self,
        type_filter: Option<&str>,
        page: usize,
        page_size: usize,
    ) -> Result<Vec<WikiPageSummary>> {
        let wiki_name = self.wiki_name.clone();
        let params = ListParams {
            type_filter,
            status: None,
            tags: Vec::new(),
            tags_mode: None,
            min_confidence: None,
            sort: Some("slug"),
            order: Some("asc"),
            page: page.max(1),
            page_size: Some(page_size.max(1)),
        };

        let listed = self
            .engine
            .with_state(|state| wiki_list(state, &wiki_name, &params))
            .map_err(|e| CoreError::Wiki(format!("wiki list failed: {e}")))?;

        Ok(listed
            .pages
            .into_iter()
            .map(|p| WikiPageSummary {
                slug: p.slug.to_string(),
                uri: p.uri,
                title: p.title,
                page_type: p.r#type,
                status: p.status,
                confidence: p.confidence,
            })
            .collect())
    }

    /// Builds the concept graph (or subgraph around `root`) in structured JSON format.
    pub fn graph(&self, root: Option<&str>, depth: Option<usize>) -> Result<WikiGraphSnapshot> {
        let wiki_name = self.wiki_name.clone();
        let params = GraphParams {
            format: Some(GraphRenderFormat::Json),
            root: root.map(str::to_owned),
            depth,
            type_filter: None,
            relation: None,
            output: None,
            cross_wiki: false,
            limit: None,
        };

        let res = self
            .engine
            .with_state(|state| graph_build(state, &wiki_name, &params))
            .map_err(|e| CoreError::Wiki(format!("wiki graph failed: {e}")))?;

        let graph_val = serde_json::from_str(&res.rendered).unwrap_or_else(|_| json!({}));
        Ok(WikiGraphSnapshot {
            node_count: res.report.nodes,
            edge_count: res.report.edges,
            rendered_json: res.rendered,
            graph: graph_val,
        })
    }

    /// Returns embedded `git2` commit history AND unified per-commit diffs for a page slug
    /// (zero external `git` CLI invocation).
    pub fn history(&self, slug: &str, limit: usize) -> Result<Vec<WikiHistoryCommit>> {
        let rel_path = format!("{WIKI_PAGES_SUBDIR}/{slug}.md");
        let repo = Repository::open(&self.repo_root)
            .map_err(|e| CoreError::Wiki(format!("git2 open failed: {e}")))?;

        let mut revwalk = repo
            .revwalk()
            .map_err(|e| CoreError::Wiki(format!("git2 revwalk failed: {e}")))?;
        if revwalk.push_head().is_err() {
            return Ok(Vec::new());
        }
        let _ = revwalk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME);

        let max_entries = limit.max(1);
        let mut commits = Vec::new();

        for oid_res in revwalk {
            let oid =
                oid_res.map_err(|e| CoreError::Wiki(format!("git2 revwalk entry failed: {e}")))?;
            let commit = repo
                .find_commit(oid)
                .map_err(|e| CoreError::Wiki(format!("git2 find_commit failed: {e}")))?;
            let tree = commit
                .tree()
                .map_err(|e| CoreError::Wiki(format!("git2 commit tree failed: {e}")))?;
            let parent_tree = if commit.parent_count() > 0 {
                Some(
                    commit
                        .parent(0)
                        .and_then(|p| p.tree())
                        .map_err(|e| CoreError::Wiki(format!("git2 parent tree failed: {e}")))?,
                )
            } else {
                None
            };

            let curr_blob = tree.get_path(Path::new(&rel_path)).ok().map(|e| e.id());
            let prev_blob = parent_tree
                .as_ref()
                .and_then(|pt| pt.get_path(Path::new(&rel_path)).ok())
                .map(|e| e.id());

            // Skip commits that did not add, modify, or delete this exact page path.
            if curr_blob == prev_blob {
                continue;
            }

            let diff = compute_tree_diff_for_path(&repo, parent_tree.as_ref(), &tree, &rel_path)?;
            let sig = commit.author();
            let author = sig.name().unwrap_or("llm-wiki").to_owned();
            let date = chrono::DateTime::from_timestamp(sig.when().seconds(), 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();
            let message = commit.summary().ok().flatten().unwrap_or("").to_owned();

            commits.push(WikiHistoryCommit {
                hash: oid.to_string(),
                date,
                message,
                author,
                diff,
            });

            if commits.len() >= max_entries {
                break;
            }
        }

        Ok(commits)
    }

    /// Estimates normalized `[0.0, 1.0]` similarity against existing Wiki pages using top-1 BM25 score.
    pub fn max_bm25_similarity(&self, query_text: &str) -> f64 {
        let query: String = query_text
            .split_whitespace()
            .take(24)
            .collect::<Vec<_>>()
            .join(" ");
        if query.trim().is_empty() {
            return 0.0;
        }
        match self.search(&query, None, 1) {
            Ok(hits) => hits
                .first()
                .map(|hit| {
                    let s = f64::from(hit.score).max(0.0);
                    (s / (s + 5.0)).clamp(0.0, 1.0)
                })
                .unwrap_or(0.0),
            Err(_) => 0.0,
        }
    }

    pub(super) fn validate_frontmatter_strict(&self, fm: &BTreeMap<String, serde_yaml::Value>) -> Result<()> {
        let wiki_name = self.wiki_name.clone();
        self.engine
            .with_state(|state| {
                let space = state.space(&wiki_name)?;
                let _warnings = space.type_registry.validate(fm, TypeStrictness::Strict)?;
                Ok(())
            })
            .map_err(|e| CoreError::Wiki(e.to_string()))
    }
}

