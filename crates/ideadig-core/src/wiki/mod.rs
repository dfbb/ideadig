//! AI-only LLM Wiki engine wrapping `llm-wiki-engine` + embedded `git2` and a serialized `WikiUpdater`.

mod diff;
mod patch;
mod schema;
mod store;
mod updater;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use schema::extract_section_body;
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
