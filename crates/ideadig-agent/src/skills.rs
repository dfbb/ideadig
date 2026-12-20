use std::fs;
use std::path::{Path, PathBuf};

use pi::resources::{
    ExtensionResourcePaths, LoadSkillsOptions, ResourceLoader, Skill, format_skills_for_prompt,
    load_skills,
};
use serde::{Deserialize, Serialize};

use crate::error::AgentError;

const SKILL_PPTX: &str = include_str!("../skills/pptx/SKILL.md");
const SKILL_METHODOLOGY_DEEP_DIVE: &str =
    include_str!("../skills/methodology-deep-dive/SKILL.md");
const SKILL_CONTRADICTION_AUDIT: &str = include_str!("../skills/contradiction-audit/SKILL.md");
const SKILL_TOPIC_RESEARCH: &str = include_str!("../skills/topic-research/SKILL.md");
const SKILL_WRITING_COACH: &str = include_str!("../skills/writing-coach/SKILL.md");

const BUILTIN_SKILLS: &[(&str, &str)] = &[
    ("pptx", SKILL_PPTX),
    ("methodology-deep-dive", SKILL_METHODOLOGY_DEEP_DIVE),
    ("contradiction-audit", SKILL_CONTRADICTION_AUDIT),
    ("topic-research", SKILL_TOPIC_RESEARCH),
    ("writing-coach", SKILL_WRITING_COACH),
];

/// Metadata summary of a discovered Pi Skill.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub file_path: PathBuf,
    pub base_dir: PathBuf,
    pub source: String,
}

impl From<&Skill> for SkillSummary {
    fn from(skill: &Skill) -> Self {
        Self {
            name: skill.name.clone(),
            description: skill.description.clone(),
            file_path: skill.file_path.clone(),
            base_dir: skill.base_dir.clone(),
            source: skill.source.clone(),
        }
    }
}

/// Loaded skill registry backed by `pi::resources`.
#[derive(Debug, Clone)]
pub struct LoadedSkills {
    loader: ResourceLoader,
    skills: Vec<Skill>,
    skills_prompt: String,
    allowed_roots: Vec<PathBuf>,
}

impl LoadedSkills {
    /// Loads skills from `skills_dir` and any `extra_skill_dirs` via `pi::resources`.
    pub fn load(skills_dir: &Path, extra_skill_dirs: &[PathBuf]) -> Result<Self, AgentError> {
        let mut skill_paths = Vec::with_capacity(1 + extra_skill_dirs.len());
        let mut allowed_roots = Vec::with_capacity(1 + extra_skill_dirs.len());

        for dir in std::iter::once(skills_dir).chain(extra_skill_dirs.iter().map(PathBuf::as_path))
        {
            if dir.exists() {
                let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
                if !allowed_roots.contains(&canonical) {
                    allowed_roots.push(canonical.clone());
                }
                if !skill_paths.contains(&canonical) {
                    skill_paths.push(canonical);
                }
            }
        }

        let load_result = load_skills(LoadSkillsOptions {
            cwd: skills_dir.to_path_buf(),
            agent_dir: skills_dir.to_path_buf(),
            home_dir: None,
            skill_paths: skill_paths.clone(),
            include_defaults: false,
        });

        let mut loader = ResourceLoader::empty(true);
        if !skill_paths.is_empty() {
            let paths = ExtensionResourcePaths {
                skill_paths,
                prompt_paths: Vec::new(),
                theme_paths: Vec::new(),
            };
            loader
                .extend_with_paths(skills_dir, &paths)
                .map_err(|err| AgentError::Pi(format!("Failed to load skills: {err}")))?;
        }

        let skills = if loader.skills().is_empty() {
            load_result.skills
        } else {
            loader.skills().to_vec()
        };
        let skills_prompt = format_skills_for_prompt(&skills);

        Ok(Self {
            loader,
            skills,
            skills_prompt,
            allowed_roots,
        })
    }

    pub fn skills(&self) -> &[Skill] {
        &self.skills
    }

    pub fn summaries(&self) -> Vec<SkillSummary> {
        self.skills.iter().map(SkillSummary::from).collect()
    }

    pub fn skills_prompt(&self) -> &str {
        &self.skills_prompt
    }

    pub fn allowed_roots(&self) -> &[PathBuf] {
        &self.allowed_roots
    }

    /// Expands `/skill:<name> ...` commands via `pi::resources::ResourceLoader::expand_input`.
    pub fn expand_input(&self, input: &str) -> String {
        self.loader.expand_input(input)
    }

    /// Returns the full `/skill:pptx` instructions (preferring the installed/edited file on disk).
    pub fn pptx_skill_instructions(&self) -> String {
        if let Some(pptx) = self.skills.iter().find(|s| s.name == "pptx")
            && let Ok(content) = fs::read_to_string(&pptx.file_path)
            && !content.trim().is_empty()
        {
            return content;
        }
        SKILL_PPTX.to_string()
    }
}

/// Installs the 5 built-in IdeaDig skills into `skills_dir` if missing or empty.
///
/// Existing non-empty user-edited skill files are never overwritten.
pub fn install_builtin_skills(skills_dir: &Path) -> Result<Vec<PathBuf>, AgentError> {
    fs::create_dir_all(skills_dir)?;
    let mut paths = Vec::with_capacity(BUILTIN_SKILLS.len());

    for &(name, content) in BUILTIN_SKILLS {
        let dir = skills_dir.join(name);
        fs::create_dir_all(&dir)?;
        let file_path = dir.join("SKILL.md");

        let should_write = match fs::read_to_string(&file_path) {
            Ok(existing) => existing.trim().is_empty(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
            Err(err) => return Err(AgentError::Io(err)),
        };

        if should_write {
            fs::write(&file_path, content)?;
        }
        paths.push(file_path);
    }

    Ok(paths)
}
