//! AI-only LLM Wiki engine wrapping `llm-wiki-engine` + embedded `git2` and a serialized `WikiUpdater`.

mod consolidate;
mod diff;
mod patch;
mod schema;
mod store;
mod updater;
#[cfg(test)]
mod tests;

pub use consolidate::{
    WikiConsolidationPlan, WikiMergeGroup, WikiMergeReason, WikiRepairKind, WikiSemanticStatus,
    WikiStructuralRepair,
};

pub use store::{
    WikiGraphSnapshot, WikiHistoryCommit, WikiPage, WikiPageSummary, WikiSearchHit, WikiStore,
};
pub use updater::{
    WikiAppendSections, WikiCommitReport, WikiEvolveJob, WikiPatchOperation, WikiPatchPlan,
    WikiProfileSuggestion, WikiSourcePayload, WikiTriggerKind, WikiUpdater,
};

pub const DEFAULT_WIKI_NAME: &str = "ideadig";
pub const WIKI_PAGES_SUBDIR: &str = "pages";
pub const WIKI_PAGE_TYPES: [&str; 6] = [
    "direction",
    "concept",
    "claim",
    "digest",
    "contradiction",
    "opportunity",
];

/// Maps a canonical Wiki page `type` to its required subdirectory prefix.
pub fn type_dir(page_type: &str) -> Option<&'static str> {
    match page_type {
        "direction" => Some("directions"),
        "concept" => Some("concepts"),
        "claim" => Some("claims"),
        "digest" => Some("digests"),
        "contradiction" => Some("contradictions"),
        "opportunity" => Some("opportunities"),
        _ => None,
    }
}

/// Returns true iff `slug` begins with `<type_dir(page_type)>/` followed by a non-empty tail.
pub fn slug_matches_type(slug: &str, page_type: &str) -> bool {
    let Some(dir) = type_dir(page_type) else {
        return false;
    };
    slug.strip_prefix(dir)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|tail| !tail.trim().is_empty())
}

pub const SECTION_FACT: &str = "## 客观事实 [FACT]";
pub const SECTION_EXT_VIEW: &str = "## 外部观点 [EXT_VIEW]";
pub const SECTION_MY_STANCE: &str = "## 个人立场 [MY_STANCE]";
pub const SECTION_AI_INFERENCE: &str = "## AI 方法论推论 [AI_INFERENCE]";
pub const SECTION_EVOLUTION: &str = "## 观点演化记录";
pub const EMPTY_STANCE_PLACEHOLDER: &str = "（尚无已确认个人立场）";

const REQUIRED_SECTIONS: [&str; 5] = [
    SECTION_FACT,
    SECTION_EXT_VIEW,
    SECTION_MY_STANCE,
    SECTION_AI_INFERENCE,
    SECTION_EVOLUTION,
];

const SCHEMA_DESCRIPTIONS: [(&str, &str); 6] = [
    ("direction", "Macro focus direction overview page"),
    ("concept", "Synthesized domain concept or mental model"),
    ("claim", "User-anchored thesis or claim with Bayesian confidence"),
    ("digest", "Objective digest of high-signal source or personal document"),
    ("contradiction", "Explicit cognitive tension or falsification audit page"),
    ("opportunity", "Cross-domain combinatorial innovation or topic opportunity"),
];
