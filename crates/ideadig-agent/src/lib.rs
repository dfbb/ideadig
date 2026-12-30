#![recursion_limit = "256"]

//! Embedded Pi Agent host, Skills registry, and sandboxed StudioPptx runtime for IdeaDig.

pub mod backend;
pub mod config_sync;
pub mod error;
pub mod host;
pub mod sandbox;
pub mod skills;
pub mod tools;

pub use backend::{
    CorpusSearchParams, FeedQueryParams, IdeaDigToolBackend, ProfileReadParams, SocialReadParams,
    SocialSearchParams, StudioCreateBlueprintParams, TurnContext, TurnPermitScope, WikiGraphParams,
    WikiHistoryParams, WikiListParams, WikiProposeEvolutionParams, WikiReadParams,
    WikiSearchParams,
};
pub use config_sync::{
    FREE_PROVIDER_ID_PREFIX, LOCAL_PROVIDER_ID, OPENAI_COMPLETIONS_API, OPENROUTER_PROVIDER_ID,
    PiStaticProviderEntry, configure_pi_process_env, free_provider_id, pi_env_test_lock,
    sync_pi_models_json, sync_pi_models_manifest,
};
pub use error::AgentError;
pub use host::{
    ApprovalCallback, ApprovalPrompt, ChatTurnRequest, PiAgentHost, PiHistoryMessage,
    PiProviderConfig, PiStreamEvent, set_debug_llm_log_path,
};
pub use sandbox::{SandboxExecResult, run_sandboxed_pptx_python};
pub use skills::{LoadedSkills, SkillSummary, install_builtin_skills};
pub use tools::{
    AgentMode, IdeaDigToolFactory, KNOWN_IDEADIG_TOOLS, SkillReadTool, StudioPptxPhase,
    StudioReadTool, StudioRunPptxPythonTool, build_read_only_tools, build_tool_registry,
};
