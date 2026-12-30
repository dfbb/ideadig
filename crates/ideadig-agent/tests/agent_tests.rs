#![recursion_limit = "256"]

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use ideadig_agent::{
    AgentError, AgentMode, ApprovalCallback, ChatTurnRequest, CorpusSearchParams, FeedQueryParams,
    IdeaDigToolBackend, LoadedSkills, PiAgentHost, PiProviderConfig, PiStreamEvent,
    ProfileReadParams, SkillReadTool, SocialReadParams, SocialSearchParams,
    StudioCreateBlueprintParams, StudioPptxPhase, StudioReadTool, TurnContext, WikiGraphParams,
    WikiHistoryParams, WikiListParams, WikiProposeEvolutionParams, WikiReadParams,
    WikiSearchParams, build_read_only_tools, build_tool_registry, configure_pi_process_env,
    install_builtin_skills, pi_env_test_lock, run_sandboxed_pptx_python, sync_pi_models_json,
    sync_pi_models_manifest, free_provider_id, LOCAL_PROVIDER_ID, OPENAI_COMPLETIONS_API,
    OPENROUTER_PROVIDER_ID, PiStaticProviderEntry,
};
use pi::sdk::Tool;
use pi::tools::ToolEffects;
use serde_json::{Value, json};
use tempfile::tempdir;

#[derive(Default)]
struct MockBackend {
    wiki_search_queries: Mutex<Vec<String>>,
    recorded_proposals: Mutex<Vec<(TurnContext, WikiProposeEvolutionParams)>>,
}

#[async_trait]
impl IdeaDigToolBackend for MockBackend {
    async fn wiki_search(&self, req: WikiSearchParams) -> Result<Value, AgentError> {
        self.wiki_search_queries
            .lock()
            .unwrap()
            .push(req.query.clone());
        Ok(json!({
            "hits": [
                {
                    "slug": "claims/local-first-agents",
                    "title": "Local-First Agents Keep Secrets Off Disk",
                    "snippet": "Verified local-first agent architecture claim.",
                    "score": 9.8
                }
            ]
        }))
    }

    async fn wiki_read(&self, req: WikiReadParams) -> Result<Value, AgentError> {
        Ok(json!({ "slug": req.slug, "body": "[FACT] Local-first verification." }))
    }

    async fn wiki_graph(&self, req: WikiGraphParams) -> Result<Value, AgentError> {
        Ok(json!({ "center": req.slug, "nodes": [], "edges": [] }))
    }

    async fn wiki_history(&self, req: WikiHistoryParams) -> Result<Value, AgentError> {
        Ok(json!({ "slug": req.slug, "commits": [] }))
    }

    async fn wiki_list(&self, _req: WikiListParams) -> Result<Value, AgentError> {
        Ok(json!({ "pages": [] }))
    }

    async fn corpus_search(&self, req: CorpusSearchParams) -> Result<Value, AgentError> {
        Ok(json!({ "query": req.query, "matches": [] }))
    }

    async fn feed_query(&self, _req: FeedQueryParams) -> Result<Value, AgentError> {
        Ok(json!({ "items": [] }))
    }

    async fn profile_read(&self, _req: ProfileReadParams) -> Result<Value, AgentError> {
        Ok(json!({ "profile": "concise engineer", "methodology": "first principles" }))
    }

    async fn social_search(&self, req: SocialSearchParams) -> Result<Value, AgentError> {
        Ok(json!({ "query": req.query, "results": [] }))
    }

    async fn social_read(&self, req: SocialReadParams) -> Result<Value, AgentError> {
        Ok(json!({ "url": req.url, "content": "" }))
    }

    async fn wiki_propose_evolution(
        &self,
        ctx: TurnContext,
        req: WikiProposeEvolutionParams,
    ) -> Result<Value, AgentError> {
        self.recorded_proposals
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((ctx, req.clone()));
        Ok(json!({ "status": "pending_confirmation", "target_slug": req.target_slug }))
    }

    async fn studio_create_blueprint(
        &self,
        req: StudioCreateBlueprintParams,
    ) -> Result<Value, AgentError> {
        Ok(json!({ "status": "created", "topic": req.topic, "output_kind": req.output_kind }))
    }
}

fn auto_deny_approval() -> ApprovalCallback {
    Arc::new(|_prompt| Box::pin(async { false }))
}

#[test]
fn installs_five_builtin_skills_and_expands_slash_skill() {
    let dir = tempdir().expect("tempdir");
    let skills_dir = dir.path().join("skills");

    let installed = install_builtin_skills(&skills_dir).expect("install built-in skills");
    assert_eq!(installed.len(), 5);

    // Non-empty user-edited skill must not be overwritten on subsequent install calls.
    let coach_path = skills_dir.join("writing-coach").join("SKILL.md");
    let original = fs::read_to_string(&coach_path).expect("read writing-coach");
    let edited = format!("{original}\n<!-- user custom note -->\n");
    fs::write(&coach_path, &edited).expect("write edited skill");
    install_builtin_skills(&skills_dir).expect("reinstall should preserve edited skill");
    assert!(
        fs::read_to_string(&coach_path)
            .expect("re-read")
            .contains("user custom note")
    );

    let loaded = LoadedSkills::load(&skills_dir, &[]).expect("load skills via pi::resources");
    let mut names: Vec<String> = loaded.summaries().into_iter().map(|s| s.name).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "contradiction-audit",
            "methodology-deep-dive",
            "pptx",
            "topic-research",
            "writing-coach",
        ]
    );

    assert!(loaded.skills_prompt().contains("<available_skills>"));
    assert!(loaded.skills_prompt().contains("<name>pptx</name>"));

    let expanded = loaded.expand_input("/skill:pptx 本地优先 Agent 架构演进");
    assert!(
        expanded.contains("<skill name=\"pptx\""),
        "expected expanded skill block, got: {expanded}"
    );
    assert!(expanded.contains("本地优先 Agent 架构演进"));
    assert!(expanded.contains("studio_run_pptx_python"));
}

#[test]
fn sync_models_json_sets_base_url_and_model_overrides_without_api_key() {
    let dir = tempdir().expect("tempdir");
    let pi_agent_dir = dir.path().join("pi-agent");

    let path = sync_pi_models_json(
        &pi_agent_dir,
        "https://openrouter.ai/api/v1",
        "qwen/qwen4-35b-a3b",
    )
    .expect("sync models.json");

    assert_eq!(path, pi_agent_dir.join("models.json"));
    let raw = fs::read_to_string(&path).expect("read models.json");
    assert!(
        !raw.contains("apiKey"),
        "models.json must never contain apiKey: {raw}"
    );
    assert!(
        !raw.contains("sk-"),
        "models.json must never contain API keys: {raw}"
    );

    let parsed: Value = serde_json::from_str(&raw).expect("valid json");
    assert_eq!(
        parsed["providers"]["openrouter"]["baseUrl"],
        json!("https://openrouter.ai/api/v1")
    );
    assert_eq!(
        parsed["providers"]["openrouter"]["modelOverrides"]["qwen/qwen4-35b-a3b"],
        json!({})
    );
}

#[test]
fn sync_pi_models_manifest_writes_static_cloud_local_and_free_providers_without_secrets() {
    let dir = tempdir().expect("tempdir");
    let pi_agent_dir = dir.path().join("pi-agent");

    let custom_providers = vec![
        PiStaticProviderEntry {
            provider_id: LOCAL_PROVIDER_ID.to_string(),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: true,
            models: vec!["qwen3:14b".to_string(), "qwen3:14b".to_string()],
        },
        PiStaticProviderEntry {
            provider_id: free_provider_id("free_ai"),
            base_url: "https://api.free.ai:443/v1".to_string(),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: false,
            models: vec!["auto".to_string(), "qwen3-8b".to_string()],
        },
        PiStaticProviderEntry {
            provider_id: free_provider_id("grexlabs"),
            base_url: "https://www.grexlabs.in:443/api/v1".to_string(),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: false,
            models: vec!["auto:free".to_string()],
        },
        PiStaticProviderEntry {
            provider_id: free_provider_id("kilo_gateway"),
            base_url: "https://ai-gateway.kilo.ai:443/api/v1".to_string(),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: false,
            models: vec!["kilo-auto/free".to_string()],
        },
        PiStaticProviderEntry {
            provider_id: free_provider_id("blockrun"),
            base_url: "https://blockrun.ai:443/api/v1".to_string(),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: false,
            models: vec!["nvidia/nemotron-3.5-lightning".to_string()],
        },
    ];

    let path = sync_pi_models_manifest(
        &pi_agent_dir,
        "https://openrouter.ai/api/v1",
        "qwen/qwen4-35b-a3b",
        &custom_providers,
    )
    .expect("sync manifest");

    let raw = fs::read_to_string(&path).expect("read models.json");
    assert!(!raw.contains("apiKey"), "models.json must never contain apiKey: {raw}");
    assert!(!raw.contains("sk-"), "models.json must never contain secrets: {raw}");

    let parsed: Value = serde_json::from_str(&raw).expect("valid json");
    let providers = parsed["providers"].as_object().expect("providers map");
    assert_eq!(providers.len(), 6);

    assert_eq!(
        providers[OPENROUTER_PROVIDER_ID]["baseUrl"],
        json!("https://openrouter.ai/api/v1")
    );
    assert_eq!(
        providers[OPENROUTER_PROVIDER_ID]["modelOverrides"]["qwen/qwen4-35b-a3b"],
        json!({})
    );

    assert_eq!(providers["ideadig-local"]["baseUrl"], json!("http://127.0.0.1:11434/v1"));
    assert_eq!(providers["ideadig-local"]["api"], json!("openai-completions"));
    assert_eq!(providers["ideadig-local"]["authHeader"], json!(true));
    assert_eq!(
        providers["ideadig-local"]["models"],
        json!([{ "id": "qwen3:14b" }])
    );

    for (pid, url, first_model) in [
        ("ideadig-free-free_ai", "https://api.free.ai:443/v1", "auto"),
        ("ideadig-free-grexlabs", "https://www.grexlabs.in:443/api/v1", "auto:free"),
        ("ideadig-free-kilo_gateway", "https://ai-gateway.kilo.ai:443/api/v1", "kilo-auto/free"),
        ("ideadig-free-blockrun", "https://blockrun.ai:443/api/v1", "nvidia/nemotron-3.5-lightning"),
    ] {
        assert_eq!(providers[pid]["baseUrl"], json!(url));
        assert_eq!(providers[pid]["api"], json!("openai-completions"));
        assert_eq!(providers[pid]["authHeader"], json!(false));
        assert_eq!(providers[pid]["models"][0]["id"], json!(first_model));
    }

    // Reject reserving/clobbering openrouter or duplicate provider IDs or empty models.
    let err_reserved = sync_pi_models_manifest(
        &pi_agent_dir,
        "https://openrouter.ai/api/v1",
        "qwen/qwen4-35b-a3b",
        &[PiStaticProviderEntry {
            provider_id: OPENROUTER_PROVIDER_ID.to_string(),
            base_url: "http://127.0.0.1:1/v1".to_string(),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: false,
            models: vec!["x".to_string()],
        }],
    );
    assert!(matches!(err_reserved, Err(AgentError::Config(_))));

    let err_dup = sync_pi_models_manifest(
        &pi_agent_dir,
        "https://openrouter.ai/api/v1",
        "qwen/qwen4-35b-a3b",
        &[
            custom_providers[0].clone(),
            custom_providers[0].clone(),
        ],
    );
    assert!(matches!(err_dup, Err(AgentError::Config(_))));

    let err_empty_models = sync_pi_models_manifest(
        &pi_agent_dir,
        "https://openrouter.ai/api/v1",
        "qwen/qwen4-35b-a3b",
        &[PiStaticProviderEntry {
            provider_id: LOCAL_PROVIDER_ID.to_string(),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: false,
            models: vec!["   ".to_string()],
        }],
    );
    assert!(matches!(err_empty_models, Err(AgentError::Config(_))));
}

#[tokio::test]
async fn domain_tools_declare_read_effects_and_skill_read_blocks_traversal() {
    let dir = tempdir().expect("tempdir");
    let skills_dir = dir.path().join("skills");
    let config_dir = dir.path().join("config");
    fs::create_dir_all(&config_dir).expect("mkdir config");
    fs::write(config_dir.join("settings.toml"), "secret = 'do-not-read'").expect("write secret");
    install_builtin_skills(&skills_dir).expect("install skills");

    let backend: Arc<dyn IdeaDigToolBackend> = Arc::new(MockBackend::default());
    let tools = build_read_only_tools(
        backend,
        tokio::runtime::Handle::current(),
        vec![skills_dir.clone()],
    );

    assert_eq!(tools.len(), 11, "10 read-only domain tools + skill_read");
    for tool in &tools {
        assert_eq!(
            tool.effects(),
            ToolEffects::read(),
            "read-only tool '{}' must declare ToolEffects::read()",
            tool.name()
        );
    }

    let studio_read = StudioReadTool::new(dir.path());
    assert_eq!(studio_read.effects(), ToolEffects::read());

    let skill_read = SkillReadTool::new(vec![skills_dir.clone()]);

    // Path traversal must be rejected.
    let traversal = skill_read
        .execute("call-1", json!({ "path": "../config/settings.toml" }), None)
        .await;
    assert!(
        traversal.is_err(),
        "skill_read must reject ../ traversal outside skills dir"
    );

    // Symlink escape outside skills dir must also be rejected.
    #[cfg(unix)]
    {
        let link_path = skills_dir.join("pptx").join("escape.md");
        std::os::unix::fs::symlink(config_dir.join("settings.toml"), &link_path)
            .expect("create escape symlink");
        let symlink_res = skill_read
            .execute("call-2", json!({ "path": "pptx/escape.md" }), None)
            .await;
        assert!(
            symlink_res.is_err(),
            "skill_read must reject symlinks escaping allowed skills roots"
        );
    }

    // Valid skill read inside allowed root must succeed.
    let ok = skill_read
        .execute("call-3", json!({ "path": "pptx/SKILL.md" }), None)
        .await
        .expect("skill_read('pptx/SKILL.md') should succeed");
    assert!(!ok.is_error);
    let text = match &ok.content[0] {
        pi::sdk::ContentBlock::Text(t) => t.text.as_str(),
        other => panic!("unexpected content block: {other:?}"),
    };
    assert!(text.contains("/skill:pptx"));
}

#[test]
fn sandbox_pptx_python_blocks_escape_network_and_leaked_env() {
    let _env_guard = pi_env_test_lock();
    // SAFETY: Protected by process-wide `pi_env_test_lock`.
    unsafe {
        std::env::set_var("OPENROUTER_TOKEN", "secret_test_value");
    }

    let parent = tempdir().expect("tempdir");
    let studio_dir = parent.path().join("studio-test-01");
    fs::create_dir_all(&studio_dir).expect("create studio_dir");

    // (c) Traversal path and symlink escape must be rejected immediately before spawn.
    let evil_outside = parent.path().join("evil.py");
    fs::write(&evil_outside, "print('should not execute')\n").expect("write evil.py");
    let err_traversal =
        run_sandboxed_pptx_python(&studio_dir, "../evil.py", None, Duration::from_secs(10))
            .expect_err("must reject ../evil.py");
    assert!(
        matches!(err_traversal, AgentError::SandboxRejected(_)),
        "expected SandboxRejected, got: {err_traversal:?}"
    );

    #[cfg(unix)]
    {
        let escape_link = studio_dir.join("link_evil.py");
        std::os::unix::fs::symlink(&evil_outside, &escape_link).expect("symlink evil.py");
        let err_symlink =
            run_sandboxed_pptx_python(&studio_dir, "link_evil.py", None, Duration::from_secs(10))
                .expect_err("must reject symlink escaping studio_dir");
        assert!(
            matches!(err_symlink, AgentError::SandboxRejected(_)),
            "expected SandboxRejected for symlink escape, got: {err_symlink:?}"
        );
    }

    // (a) & (b): Check cleared env, denied sibling write, and denied network.
    let sibling_target = fs::canonicalize(parent.path())
        .expect("canonical parent")
        .join("outside_escape.txt");
    let security_script = format!(
        r#"
import os, socket
print("OPENROUTER_TOKEN=" + repr(os.environ.get("OPENROUTER_TOKEN")))
try:
    with open({target:?}, "w") as f:
        f.write("escaped")
    print("SIBLING_WRITE=ALLOWED")
except PermissionError:
    print("SIBLING_WRITE=PERMISSION_ERROR")
except OSError as e:
    print("SIBLING_WRITE=OSERROR:" + str(e.errno))

try:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(1.0)
    s.connect(("1.1.1.1", 80))
    s.close()
    print("NETWORK=ALLOWED")
except OSError as e:
    print("NETWORK=DENIED:" + type(e).__name__)
"#,
        target = sibling_target.display().to_string()
    );
    fs::write(studio_dir.join("check_sandbox.py"), security_script)
        .expect("write check_sandbox.py");

    let sec_res = run_sandboxed_pptx_python(
        &studio_dir,
        "check_sandbox.py",
        None,
        Duration::from_secs(15),
    )
    .expect("run check_sandbox.py");

    assert_eq!(
        sec_res.exit_code, 0,
        "check_sandbox.py failed: stdout={}, stderr={}",
        sec_res.stdout, sec_res.stderr
    );
    assert!(
        sec_res.stdout.contains("OPENROUTER_TOKEN=None"),
        "OPENROUTER_TOKEN leaked! stdout={}",
        sec_res.stdout
    );
    assert!(
        !sec_res.stdout.contains("secret_test_value"),
        "secret token leaked into stdout"
    );

    #[cfg(target_os = "macos")]
    {
        assert!(
            sec_res.stdout.contains("SIBLING_WRITE=PERMISSION_ERROR"),
            "expected macOS sandbox-exec PermissionError on sibling write, got stdout={}, stderr={}",
            sec_res.stdout,
            sec_res.stderr
        );
        assert!(
            !sibling_target.exists(),
            "sibling file outside studio_dir must not be created"
        );
        assert!(
            sec_res.stdout.contains("NETWORK=DENIED:"),
            "expected network to be denied under macOS sandbox-exec, got stdout={}",
            sec_res.stdout
        );
    }

    // (d) Valid python-pptx script produces a real valid ZIP deck.pptx inside studio_dir.
    let build_pptx_script = r#"
from pptx import Presentation

prs = Presentation()
slide_layout = prs.slide_layouts[0]
slide = prs.slides.add_slide(slide_layout)
slide.shapes.title.text = "IdeaDig Sandbox Verification"
slide.placeholders[1].text = "Generated inside isolated macOS sandbox-exec"
prs.save("deck.pptx")
print("DECK_WRITTEN=OK")
"#;
    fs::write(studio_dir.join("build_deck.py"), build_pptx_script).expect("write build_deck.py");

    let pptx_res =
        run_sandboxed_pptx_python(&studio_dir, "build_deck.py", None, Duration::from_secs(30))
            .expect("run build_deck.py");

    assert_eq!(
        pptx_res.exit_code, 0,
        "build_deck.py failed: stdout={}, stderr={}",
        pptx_res.stdout, pptx_res.stderr
    );
    assert!(pptx_res.stdout.contains("DECK_WRITTEN=OK"));

    let pptx_artifact = pptx_res
        .artifacts
        .iter()
        .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("deck.pptx"))
        .expect("deck.pptx must be returned in artifacts");
    assert!(pptx_artifact.exists());

    let file = fs::File::open(pptx_artifact).expect("open deck.pptx");
    let mut archive = zip::ZipArchive::new(file).expect("deck.pptx must be a valid ZIP archive");
    assert!(
        archive.by_name("ppt/presentation.xml").is_ok(),
        "deck.pptx must contain ppt/presentation.xml"
    );
    assert!(
        archive.by_name("ppt/slides/slide1.xml").is_ok(),
        "deck.pptx must contain ppt/slides/slide1.xml"
    );

    // SAFETY: Protected by process-wide `pi_env_test_lock`.
    unsafe {
        std::env::remove_var("OPENROUTER_TOKEN");
    }
}

#[tokio::test]
async fn wiki_chat_and_studio_modes_enforce_tool_gates() {
    let dir = tempdir().expect("tempdir");
    let skills_dir = dir.path().join("skills");
    let pi_agent_dir = dir.path().join("pi-agent");
    let export_dir = dir.path().join("exports").join("studio-proj-1");
    fs::create_dir_all(&pi_agent_dir).expect("mkdir pi-agent");
    fs::create_dir_all(&export_dir).expect("mkdir export_dir");
    fs::write(pi_agent_dir.join("models.json"), "{}").expect("write models.json");
    fs::write(export_dir.join("slides_spec.json"), r#"{"slides":[]}"#).expect("write spec");
    install_builtin_skills(&skills_dir).expect("install skills");

    let backend: Arc<dyn IdeaDigToolBackend> = Arc::new(MockBackend::default());
    let handle = tokio::runtime::Handle::current();

    // 1. WikiChat mode: domain tools + skill_read only; NO bash/read/write/edit/ls/studio_*.
    let wiki_reg = build_tool_registry(
        &AgentMode::WikiChat,
        Arc::clone(&backend),
        handle.clone(),
        vec![skills_dir.clone()],
        None,
        None,
    );
    for forbidden in [
        "bash",
        "read",
        "write",
        "edit",
        "ls",
        "studio_read",
        "studio_run_pptx_python",
    ] {
        assert!(
            wiki_reg.get(forbidden).is_none(),
            "WikiChat must omit '{forbidden}'"
        );
    }
    for required in [
        "wiki_search",
        "wiki_read",
        "wiki_graph",
        "wiki_history",
        "wiki_list",
        "corpus_search",
        "feed_query",
        "profile_read",
        "social_search",
        "social_read",
        "skill_read",
        "wiki_propose_evolution",
        "studio_create_blueprint",
    ] {
        assert!(
            wiki_reg.get(required).is_some(),
            "WikiChat must include '{required}'"
        );
    }

    // 2. StudioPptx(Outline): strict P13 read-only gate.
    let outline_reg = build_tool_registry(
        &AgentMode::StudioPptx {
            project_id: "proj-1".to_string(),
            export_dir: export_dir.clone(),
            phase: StudioPptxPhase::Outline,
        },
        Arc::clone(&backend),
        handle.clone(),
        vec![skills_dir.clone()],
        None,
        None,
    );
    for forbidden in [
        "bash",
        "read",
        "studio_read",
        "write",
        "edit",
        "ls",
        "studio_run_pptx_python",
        "wiki_propose_evolution",
        "studio_create_blueprint",
    ] {
        assert!(
            outline_reg.get(forbidden).is_none(),
            "StudioPptx(Outline) must omit '{forbidden}'"
        );
    }
    for required in ["corpus_search", "wiki_search", "profile_read", "skill_read"] {
        assert!(
            outline_reg.get(required).is_some(),
            "StudioPptx(Outline) must include '{required}'"
        );
    }

    // 3. StudioPptx(Build) & Revise: studio_read (not Pi read), write/edit/ls, studio_run_pptx_python; NEVER bash.
    for phase in [StudioPptxPhase::Build, StudioPptxPhase::Revise] {
        let reg = build_tool_registry(
            &AgentMode::StudioPptx {
                project_id: "proj-1".to_string(),
                export_dir: export_dir.clone(),
                phase,
            },
            Arc::clone(&backend),
            handle.clone(),
            vec![skills_dir.clone()],
            None,
            None,
        );
        assert!(
            reg.get("bash").is_none(),
            "StudioPptx({phase:?}) must NEVER register bash"
        );
        assert!(
            reg.get("read").is_none(),
            "StudioPptx({phase:?}) must replace Pi built-in read with studio_read"
        );
        for required in [
            "studio_read",
            "write",
            "edit",
            "ls",
            "studio_run_pptx_python",
            "skill_read",
            "wiki_search",
            "corpus_search",
        ] {
            assert!(
                reg.get(required).is_some(),
                "StudioPptx({phase:?}) must include '{required}'"
            );
        }

        // Verify studio_read blocks reading PI_CODING_AGENT_DIR while permitting export_dir files.
        let sr = reg.get("studio_read").expect("studio_read present");
        let escape = sr
            .execute(
                "sr-1",
                json!({ "path": "../../pi-agent/models.json" }),
                None,
            )
            .await;
        assert!(
            escape.is_err(),
            "studio_read must reject reads outside export_dir"
        );
        let ok = sr
            .execute("sr-2", json!({ "path": "slides_spec.json" }), None)
            .await
            .expect("studio_read inside export_dir must succeed");
        assert!(!ok.is_error);
    }
}

#[derive(Clone, Default)]
struct MockServerState {
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn mock_chat_completions(
    State(state): State<MockServerState>,
    body: axum::Json<Value>,
) -> Response {
    let payload = body.0;
    state.requests.lock().unwrap().push(payload.clone());

    let serialized = payload.to_string();
    if serialized.contains("TRIGGER_ABORT") {
        // Hold response open long enough for abort_session to cancel cleanly.
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut resp = Response::new(Body::from("data: [DONE]\n\n"));
        *resp.status_mut() = StatusCode::OK;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        return resp;
    }

    let has_tool_result = payload
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|msgs| {
            msgs.iter()
                .any(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
        });

    let sse = if !has_tool_result {
        concat!(
            "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_wiki_1\",\"type\":\"function\",\"function\":{\"name\":\"wiki_search\",\"arguments\":\"{\\\"query\\\":\\\"local-first\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        )
    } else {
        concat!(
            "data: {\"id\":\"chatcmpl-2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Verified \"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"claim [W:claims/local-first-agents].\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        )
    };

    let mut resp = Response::new(Body::from(sse));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    resp
}

fn collect_files_recursive(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(collect_files_recursive(&path));
            } else if path.is_file() {
                out.push(path);
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)]
async fn asupersync_tokio_bridge_session_and_abort() {
    let _env_guard = pi_env_test_lock();

    let data_dir = tempdir().expect("tempdir");
    let pi_agent_dir = data_dir.path().join("pi-agent");
    let sessions_dir = data_dir.path().join("sessions");
    configure_pi_process_env(&pi_agent_dir, &sessions_dir);

    let server_state = MockServerState::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(server_state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local_addr");
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let backend = Arc::new(MockBackend::default());
    let host = PiAgentHost::spawn(
        data_dir.path().to_path_buf(),
        Vec::new(),
        Arc::clone(&backend) as Arc<dyn IdeaDigToolBackend>,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("spawn PiAgentHost");

    assert_eq!(host.list_skills().len(), 5);

    let provider = PiProviderConfig {
        provider_id: OPENROUTER_PROVIDER_ID.to_string(),
        base_url: format!("http://{addr}/v1"),
        model_id: "qwen/qwen4-35b-a3b".to_string(),
        api_key: "in-memory-test-key".to_string(),
        auth_header: true,
    };
    sync_pi_models_json(&pi_agent_dir, &provider.base_url, &provider.model_id)
        .expect("sync models.json before send_turn");

    // Turn 1: invokes wiki_search tool and streams final answer over tokio channel.
    let mut rx = host
        .send_turn(ChatTurnRequest {
            session_id: None,
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            primary_is_local: false,
            user_message: "What does our local wiki say about local-first agents?".to_string(),
            profile_summary: Some("Local-first systems engineer".to_string()),
            methodology_names: vec!["第一性原理".to_string()],
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(6),
            python_bin: None,
        })
        .await
        .expect("send_turn");

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }

    assert!(
        events
            .iter()
            .any(|e| matches!(e, PiStreamEvent::SessionReady { .. })),
        "expected SessionReady event: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PiStreamEvent::ToolStart { tool_name, .. } if tool_name == "wiki_search")),
        "expected ToolStart(wiki_search): {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PiStreamEvent::ToolEnd { tool_name, is_error: false, .. } if tool_name == "wiki_search")),
        "expected ToolEnd(wiki_search): {events:?}"
    );

    let streamed_text: String = events
        .iter()
        .filter_map(|e| match e {
            PiStreamEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        streamed_text.contains("local-first-agents"),
        "expected streamed tokens, got: {streamed_text:?}, events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PiStreamEvent::TurnComplete { .. })),
        "expected TurnComplete: {events:?}"
    );

    let recorded_queries = backend.wiki_search_queries.lock().unwrap().clone();
    assert_eq!(recorded_queries, vec!["local-first".to_string()]);

    // Verify WikiChat system prompt and `feed_query` wire schema align with C3 & GLOSSARY vocabulary.
    let first_req = server_state.requests.lock().unwrap()[0].clone();
    let sys_prompt = first_req["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"].as_str() == Some("system"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("");
    for term in ["点赞", "点踩", "不感兴趣", "反对", "收藏"] {
        assert!(
            sys_prompt.contains(term),
            "system prompt must use glossary term '{term}': {sys_prompt}"
        );
    }
    for legacy in ["赞同", "没用"] {
        assert!(
            !sys_prompt.contains(legacy),
            "system prompt must not contain legacy term '{legacy}': {sys_prompt}"
        );
    }
    let feed_tool = first_req["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"].as_str() == Some("feed_query"))
        .expect("feed_query tool in wire payload");
    let feed_props = &feed_tool["function"]["parameters"]["properties"];
    assert!(
        feed_props.get("direction").is_none(),
        "feed_query schema must remove deprecated 'direction': {feed_props}"
    );
    assert!(
        feed_props.get("view").is_some(),
        "feed_query schema must expose 'view': {feed_props}"
    );
    let fb_enum: Vec<&str> = feed_props["feedback"]["enum"]
        .as_array()
        .expect("feedback enum")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for required_fb in ["like", "dislike", "not_interested", "disagree", "bookmark", "effective_read"] {
        assert!(
            fb_enum.contains(&required_fb),
            "feed_query feedback enum missing '{required_fb}': {fb_enum:?}"
        );
    }
    let parsed_params: FeedQueryParams = serde_json::from_value(json!({
        "view": "high_gain",
        "feedback": "not_interested",
        "limit": 15
    }))
    .expect("deserialize FeedQueryParams");
    assert_eq!(parsed_params.view.as_deref(), Some("high_gain"));
    assert_eq!(parsed_params.feedback.as_deref(), Some("not_interested"));

    // Verify session was persisted under <data_dir>/sessions/.
    let persisted = collect_files_recursive(&sessions_dir);
    assert!(
        !persisted.is_empty(),
        "expected persisted Pi session file under {}",
        sessions_dir.display()
    );

    // Verify models.json never leaked the in-memory api_key.
    let models_json = fs::read_to_string(pi_agent_dir.join("models.json")).expect("models.json");
    assert!(!models_json.contains("in-memory-test-key"));

    // Turn 2: verify abort_session cancels an in-flight streaming turn promptly.
    let started_abort = Instant::now();
    let mut abort_rx = host
        .send_turn(ChatTurnRequest {
            session_id: None,
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider,
            fallback_provider: None,
            primary_is_local: false,
            user_message: "TRIGGER_ABORT please wait".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(4),
            python_bin: None,
        })
        .await
        .expect("send abortable turn");

    let first_event = abort_rx.recv().await.expect("SessionReady");
    let abort_session_id = match first_event {
        PiStreamEvent::SessionReady { session_id, .. } => session_id,
        other => panic!("expected SessionReady first, got: {other:?}"),
    };

    host.abort_session(&abort_session_id)
        .await
        .expect("abort_session should succeed");

    while abort_rx.recv().await.is_some() {}
    assert!(
        started_abort.elapsed() < Duration::from_secs(5),
        "abort_session took too long: {:?}",
        started_abort.elapsed()
    );

    drop(host);
    server_task.abort();
}

async fn mock_concurrent_and_restore_completions(
    State(state): State<MockServerState>,
    body: axum::Json<Value>,
) -> Response {
    let payload = body.0;
    state.requests.lock().unwrap().push(payload.clone());

    let messages = payload
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let last_user_text = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .map(Value::to_string)
        .unwrap_or_default();

    let reply_text = if last_user_text.contains("SLOW_SESSION") {
        tokio::time::sleep(Duration::from_millis(600)).await;
        "slow-ok".to_string()
    } else if last_user_text.contains("FOLLOWUP_CHECK") {
        let non_system_count = messages
            .iter()
            .filter(|m| m.get("role").and_then(Value::as_str) != Some("system"))
            .count();
        format!("restored-count:{non_system_count}")
    } else {
        "fast-ok".to_string()
    };

    let chunk = json!({
        "id": "chatcmpl-conc",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": reply_text },
            "finish_reason": null
        }]
    });
    let sse = format!(
        "data: {chunk}\n\n\
         data: {{\"id\":\"chatcmpl-conc\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: [DONE]\n\n"
    );

    let mut resp = Response::new(Body::from(sse));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    resp
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)]
async fn reload_skills_concurrent_sessions_and_session_restore() {
    let _env_guard = pi_env_test_lock();

    let data_dir = tempdir().expect("tempdir");
    let pi_agent_dir = data_dir.path().join("pi-agent");
    let sessions_dir = data_dir.path().join("sessions");
    configure_pi_process_env(&pi_agent_dir, &sessions_dir);

    let server_state = MockServerState::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(mock_concurrent_and_restore_completions),
        )
        .with_state(server_state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local_addr");
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let backend = Arc::new(MockBackend::default());
    let host = PiAgentHost::spawn(
        data_dir.path().to_path_buf(),
        Vec::new(),
        Arc::clone(&backend) as Arc<dyn IdeaDigToolBackend>,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("spawn PiAgentHost");

    // 1. Hot-reload skills with a new extra skill directory.
    assert_eq!(host.list_skills().len(), 5);
    let extra_skills = tempdir().expect("extra skills");
    let custom_dir = extra_skills.path().join("custom-audit");
    fs::create_dir_all(&custom_dir).expect("mkdir custom skill");
    fs::write(
        custom_dir.join("SKILL.md"),
        "---\nname: custom-audit\ndescription: Custom audit skill\n---\n# Custom Audit\n",
    )
    .expect("write custom skill");

    host.reload_skills(vec![extra_skills.path().to_path_buf()])
        .await
        .expect("reload_skills");
    assert!(
        host.list_skills().iter().any(|s| s.name == "custom-audit"),
        "reloaded skills must include custom-audit"
    );

    let provider = PiProviderConfig {
        provider_id: OPENROUTER_PROVIDER_ID.to_string(),
        base_url: format!("http://{addr}/v1"),
        model_id: "qwen/qwen4-35b-a3b".to_string(),
        api_key: "in-memory-test-key".to_string(),
        auth_header: true,
    };
    sync_pi_models_json(&pi_agent_dir, &provider.base_url, &provider.model_id)
        .expect("sync models.json before send_turn");

    // 2. Concurrent multi-session turns: fast session must complete while slow session is still running.
    let started = Instant::now();
    let mut slow_rx = host
        .send_turn(ChatTurnRequest {
            session_id: Some("sess-slow".to_string()),
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            primary_is_local: false,
            user_message: "SLOW_SESSION work".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(4),
            python_bin: None,
        })
        .await
        .expect("send slow turn");

    let mut fast_rx = host
        .send_turn(ChatTurnRequest {
            session_id: Some("sess-fast".to_string()),
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            primary_is_local: false,
            user_message: "FAST_SESSION ping".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(4),
            python_bin: None,
        })
        .await
        .expect("send fast turn");

    let mut fast_done = false;
    while let Some(ev) = fast_rx.recv().await {
        if matches!(ev, PiStreamEvent::TurnComplete { ref full_text, .. } if full_text.contains("fast-ok"))
        {
            fast_done = true;
        }
    }
    let fast_elapsed = started.elapsed();
    assert!(fast_done, "fast session must complete");
    assert!(
        fast_elapsed < Duration::from_millis(500),
        "fast session should not be blocked behind 600ms slow session (took {fast_elapsed:?})"
    );

    let mut slow_done = false;
    while let Some(ev) = slow_rx.recv().await {
        if matches!(ev, PiStreamEvent::TurnComplete { ref full_text, .. } if full_text.contains("slow-ok"))
        {
            slow_done = true;
        }
    }
    assert!(slow_done, "slow session must also complete");

    // 3. Load persisted history before & after host restart, and verify session restores prior context!
    let msgs_before = host
        .load_session_messages("sess-fast")
        .await
        .expect("load_session_messages");
    assert!(
        msgs_before.len() >= 2
            && msgs_before.iter().any(|m| m.role == "user" && m.content.contains("FAST_SESSION"))
            && msgs_before
                .iter()
                .any(|m| m.role == "assistant" && m.content.contains("fast-ok")),
        "expected persisted user & assistant messages, got: {msgs_before:?}"
    );
    assert!(
        host.load_session_messages("nonexistent-session")
            .await
            .expect("missing session returns empty")
            .is_empty()
    );

    drop(host);

    let host2 = PiAgentHost::spawn(
        data_dir.path().to_path_buf(),
        Vec::new(),
        Arc::clone(&backend) as Arc<dyn IdeaDigToolBackend>,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("respawn PiAgentHost");

    let msgs_after = host2
        .load_session_messages("sess-fast")
        .await
        .expect("load after restart");
    assert_eq!(msgs_after.len(), msgs_before.len());

    let mut followup_rx = host2
        .send_turn(ChatTurnRequest {
            session_id: Some("sess-fast".to_string()),
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider,
            fallback_provider: None,
            primary_is_local: false,
            user_message: "FOLLOWUP_CHECK".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(4),
            python_bin: None,
        })
        .await
        .expect("followup turn on restored session");

    let mut followup_text = String::new();
    while let Some(ev) = followup_rx.recv().await {
        if let PiStreamEvent::TurnComplete { full_text, .. } = ev {
            followup_text = full_text;
        }
    }
    // Restored session must have at least 3 non-system messages (prev user + prev assistant + new user).
    let restored_count: usize = followup_text
        .strip_prefix("restored-count:")
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0);
    assert!(
        restored_count >= 3,
        "expected restored session to include previous turn history, got {followup_text:?}"
    );

    drop(host2);
    server_task.abort();
}

struct EnvVarGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvVarGuard {
    fn new(vars: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(vars.len());
        for &(key, val) in vars {
            saved.push((key, std::env::var_os(key)));
            // SAFETY: callers hold `pi_env_test_lock()`.
            unsafe {
                match val {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
        Self { saved }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..) {
            // SAFETY: callers hold `pi_env_test_lock()`.
            unsafe {
                match prev {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

#[derive(Clone)]
struct RecordedRequest {
    route: String,
    authorization: Option<String>,
}

#[derive(Clone, Default)]
struct RouteServerState {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    fail_routes: Arc<Mutex<Vec<String>>>,
}

fn sse_text_response(reply_text: &str) -> Response {
    let chunk = json!({
        "id": "chatcmpl-route",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": reply_text },
            "finish_reason": null
        }]
    });
    let sse = format!(
        "data: {chunk}\n\n\
         data: {{\"id\":\"chatcmpl-route\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: [DONE]\n\n"
    );
    let mut resp = Response::new(Body::from(sse));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    resp
}

async fn mock_route_chat_completions(
    axum::extract::Path(route): axum::extract::Path<String>,
    State(state): State<RouteServerState>,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    state.requests.lock().unwrap().push(RecordedRequest {
        route: route.clone(),
        authorization,
    });
    if state.fail_routes.lock().unwrap().iter().any(|r| r == &route) {
        let mut resp = Response::new(Body::from(
            r#"{"error":{"message":"simulated upstream failure"}}"#,
        ));
        *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        return resp;
    }
    let last_user = body.0["messages"]
        .as_array()
        .and_then(|msgs| msgs.iter().rev().find(|m| m["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("");
    if last_user.contains("SLOW_ROUTE") {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if last_user.contains("TOOL_CHECK") {
        let has_tool_result = body.0["messages"]
            .as_array()
            .is_some_and(|msgs| msgs.iter().any(|m| m["role"] == "tool"));
        if !has_tool_result {
            let sse = concat!(
                "data: {\"id\":\"chatcmpl-tc\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_free_1\",\"type\":\"function\",\"function\":{\"name\":\"wiki_search\",\"arguments\":\"{\\\"query\\\":\\\"free-route\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-tc\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let mut resp = Response::new(Body::from(sse));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            return resp;
        }
    }
    sse_text_response(&format!("ok:{route}"))
}

fn simple_turn_req(
    session_id: &str,
    provider: PiProviderConfig,
    fallback_provider: Option<PiProviderConfig>,
    primary_is_local: bool,
    user_message: &str,
) -> ChatTurnRequest {
    ChatTurnRequest {
        session_id: Some(session_id.to_string()),
        turn_id: None,
        mode: AgentMode::WikiChat,
        provider,
        fallback_provider,
        primary_is_local,
        user_message: user_message.to_string(),
        profile_summary: None,
        methodology_names: Vec::new(),
        attached_wiki_slugs: Vec::new(),
        attached_feed_item_id: None,
        attached_feed_context: None,
        studio_topic: None,
        studio_target_audience: None,
        studio_expected_slides: None,
        studio_phase_payload: None,
        max_tool_iterations: Some(4),
        python_bin: None,
    }
}

async fn collect_turn_text(mut rx: tokio::sync::mpsc::Receiver<PiStreamEvent>) -> String {
    let mut final_text = String::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            PiStreamEvent::TurnComplete { full_text, .. } => final_text = full_text,
            PiStreamEvent::Error { message, .. } => panic!("unexpected PiStreamEvent::Error: {message}"),
            _ => {}
        }
    }
    final_text
}

fn snapshot_file_identity(path: &Path) -> (u64, Option<std::time::SystemTime>, Vec<u8>) {
    let meta = fs::metadata(path).expect("metadata");
    let bytes = fs::read(path).expect("read");
    (meta.ino(), meta.modified().ok(), bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)]
async fn keyless_free_provider_multi_turn_without_env_and_no_auth_header() {
    let _env_guard = pi_env_test_lock();
    let _cleared_keys = EnvVarGuard::new(&[
        ("OPENROUTER_API_KEY", None),
        ("OPENAI_API_KEY", None),
    ]);

    let data_dir = tempdir().expect("tempdir");
    let pi_agent_dir = data_dir.path().join("pi-agent");
    let sessions_dir = data_dir.path().join("sessions");
    configure_pi_process_env(&pi_agent_dir, &sessions_dir);

    let state = RouteServerState::default();
    let app = Router::new()
        .route("/{route}/v1/chat/completions", post(mock_route_chat_completions))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let free_id = free_provider_id("free_ai");
    let manifest_path = sync_pi_models_manifest(
        &pi_agent_dir,
        &format!("http://{addr}/cloud/v1"),
        "qwen/qwen4-35b-a3b",
        &[
            PiStaticProviderEntry {
                provider_id: LOCAL_PROVIDER_ID.to_string(),
                base_url: format!("http://{addr}/local/v1"),
                api: OPENAI_COMPLETIONS_API.to_string(),
                auth_header: false,
                models: vec!["local-model".to_string()],
            },
            PiStaticProviderEntry {
                provider_id: free_id.clone(),
                base_url: format!("http://{addr}/free_ai/v1"),
                api: OPENAI_COMPLETIONS_API.to_string(),
                auth_header: false,
                models: vec!["auto".to_string()],
            },
        ],
    )
    .expect("sync manifest");
    let before = snapshot_file_identity(&manifest_path);

    let backend = Arc::new(MockBackend::default());
    let host = PiAgentHost::spawn(
        data_dir.path().to_path_buf(),
        Vec::new(),
        backend,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("spawn PiAgentHost");

    let free_provider = PiProviderConfig {
        provider_id: free_id,
        base_url: format!("http://{addr}/free_ai/v1"),
        model_id: "auto".to_string(),
        api_key: String::new(),
        auth_header: false,
    };

    // 1. Cleared env + zero key: two consecutive turns succeed with zero Authorization header.
    let rx1 = host
        .send_turn(simple_turn_req(
            "sess-free",
            free_provider.clone(),
            None,
            false,
            "turn 1",
        ))
        .await
        .expect("turn 1");
    assert_eq!(collect_turn_text(rx1).await, "ok:free_ai");

    let rx2 = host
        .send_turn(simple_turn_req(
            "sess-free",
            free_provider.clone(),
            None,
            false,
            "turn 2",
        ))
        .await
        .expect("turn 2");
    assert_eq!(collect_turn_text(rx2).await, "ok:free_ai");

    // 2. Even with host OPENROUTER_API_KEY / OPENAI_API_KEY set, auth_header=false sends NO Authorization.
    let _polluted_keys = EnvVarGuard::new(&[
        ("OPENROUTER_API_KEY", Some("sk-host-openrouter-secret")),
        ("OPENAI_API_KEY", Some("sk-host-openai-secret")),
    ]);

    let rx3 = host
        .send_turn(simple_turn_req(
            "sess-free",
            free_provider,
            None,
            false,
            "turn 3 with host env keys",
        ))
        .await
        .expect("turn 3");
    assert_eq!(collect_turn_text(rx3).await, "ok:free_ai");

    let keyless_local = PiProviderConfig {
        provider_id: LOCAL_PROVIDER_ID.to_string(),
        base_url: format!("http://{addr}/local/v1"),
        model_id: "local-model".to_string(),
        api_key: "ignored-in-memory-key".to_string(),
        auth_header: false,
    };
    let rx4 = host
        .send_turn(simple_turn_req(
            "sess-local-reuse",
            keyless_local,
            None,
            true,
            "keyless local turn",
        ))
        .await
        .expect("keyless local turn");
    assert_eq!(collect_turn_text(rx4).await, "ok:local");

    let reqs = state.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 4);
    for (idx, req) in reqs.iter().enumerate() {
        assert!(
            req.authorization.is_none(),
            "request {idx} to {} must not send Authorization header, got {:?}",
            req.route,
            req.authorization
        );
    }

    assert_eq!(
        snapshot_file_identity(&manifest_path),
        before,
        "send_turn must not rewrite models.json"
    );

    // 3. Reusing the same session_id with auth_header flipped to true rebuilds session & sends Bearer.
    let keyed_manifest = sync_pi_models_manifest(
        &pi_agent_dir,
        &format!("http://{addr}/cloud/v1"),
        "qwen/qwen4-35b-a3b",
        &[PiStaticProviderEntry {
            provider_id: LOCAL_PROVIDER_ID.to_string(),
            base_url: format!("http://{addr}/local/v1"),
            api: OPENAI_COMPLETIONS_API.to_string(),
            auth_header: true,
            models: vec!["local-model".to_string()],
        }],
    )
    .expect("sync keyed manifest");
    let before_keyed = snapshot_file_identity(&keyed_manifest);

    let keyed_local = PiProviderConfig {
        provider_id: LOCAL_PROVIDER_ID.to_string(),
        base_url: format!("http://{addr}/local/v1"),
        model_id: "local-model".to_string(),
        api_key: "local-mem-key".to_string(),
        auth_header: true,
    };
    let rx5 = host
        .send_turn(simple_turn_req(
            "sess-local-reuse",
            keyed_local,
            None,
            true,
            "keyed local turn",
        ))
        .await
        .expect("keyed local turn");
    assert_eq!(collect_turn_text(rx5).await, "ok:local");

    let last_auth = state.requests.lock().unwrap().last().unwrap().authorization.clone();
    assert_eq!(last_auth.as_deref(), Some("Bearer local-mem-key"));

    // Verify send_turn never rewrote models.json (before switching manifest, and after).
    let after_keyed = snapshot_file_identity(&keyed_manifest);
    assert_eq!(before_keyed, after_keyed, "send_turn must not rewrite models.json");
    assert_ne!(before.2, after_keyed.2);

    drop(host);
    server_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)]
async fn concurrent_keyed_and_keyless_sessions_fallback_and_local_hook_gating() {
    let _env_guard = pi_env_test_lock();
    let _cleared_keys = EnvVarGuard::new(&[
        ("OPENROUTER_API_KEY", None),
        ("OPENAI_API_KEY", None),
    ]);

    let data_dir = tempdir().expect("tempdir");
    let pi_agent_dir = data_dir.path().join("pi-agent");
    let sessions_dir = data_dir.path().join("sessions");
    configure_pi_process_env(&pi_agent_dir, &sessions_dir);

    let state = RouteServerState::default();
    let app = Router::new()
        .route("/{route}/v1/chat/completions", post(mock_route_chat_completions))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let free_primary_id = free_provider_id("free_ai");
    let free_backup_id = free_provider_id("grexlabs");
    let manifest_path = sync_pi_models_manifest(
        &pi_agent_dir,
        &format!("http://{addr}/cloud/v1"),
        "qwen/qwen4-35b-a3b",
        &[
            PiStaticProviderEntry {
                provider_id: LOCAL_PROVIDER_ID.to_string(),
                base_url: format!("http://{addr}/local/v1"),
                api: OPENAI_COMPLETIONS_API.to_string(),
                auth_header: true,
                models: vec!["local-model".to_string()],
            },
            PiStaticProviderEntry {
                provider_id: free_primary_id.clone(),
                base_url: format!("http://{addr}/free_ai/v1"),
                api: OPENAI_COMPLETIONS_API.to_string(),
                auth_header: false,
                models: vec!["auto".to_string()],
            },
            PiStaticProviderEntry {
                provider_id: free_backup_id.clone(),
                base_url: format!("http://{addr}/grexlabs/v1"),
                api: OPENAI_COMPLETIONS_API.to_string(),
                auth_header: false,
                models: vec!["auto:free".to_string()],
            },
        ],
    )
    .expect("sync manifest");
    let before = snapshot_file_identity(&manifest_path);

    let backend = Arc::new(MockBackend::default());
    let host = PiAgentHost::spawn(
        data_dir.path().to_path_buf(),
        Vec::new(),
        Arc::clone(&backend) as Arc<dyn IdeaDigToolBackend>,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("spawn PiAgentHost");

    let hook_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let hook_calls_cb = Arc::clone(&hook_calls);
    host.set_local_llm_failure_hook(Some(Arc::new(move |err| {
        hook_calls_cb.lock().unwrap().push(err);
    })));

    let cloud_provider = PiProviderConfig {
        provider_id: OPENROUTER_PROVIDER_ID.to_string(),
        base_url: format!("http://{addr}/cloud/v1"),
        model_id: "qwen/qwen4-35b-a3b".to_string(),
        api_key: "sk-cloud-mem".to_string(),
        auth_header: true,
    };
    let local_provider = PiProviderConfig {
        provider_id: LOCAL_PROVIDER_ID.to_string(),
        base_url: format!("http://{addr}/local/v1"),
        model_id: "local-model".to_string(),
        api_key: "local-mem".to_string(),
        auth_header: true,
    };
    let free_primary = PiProviderConfig {
        provider_id: free_primary_id,
        base_url: format!("http://{addr}/free_ai/v1"),
        model_id: "auto".to_string(),
        api_key: String::new(),
        auth_header: false,
    };
    let free_backup = PiProviderConfig {
        provider_id: free_backup_id,
        base_url: format!("http://{addr}/grexlabs/v1"),
        model_id: "auto:free".to_string(),
        api_key: String::new(),
        auth_header: false,
    };

    // 1. Concurrent keyed cloud session + keyless free session with tool call and zero models.json race.
    let cloud_rx = host
        .send_turn(simple_turn_req(
            "sess-cloud-conc",
            cloud_provider.clone(),
            None,
            false,
            "SLOW_ROUTE cloud",
        ))
        .await
        .expect("cloud turn");
    let mut free_rx = host
        .send_turn(simple_turn_req(
            "sess-free-conc",
            free_primary,
            None,
            false,
            "TOOL_CHECK free",
        ))
        .await
        .expect("free turn");

    let mut saw_wiki_tool = false;
    let mut free_text = String::new();
    while let Some(ev) = free_rx.recv().await {
        match ev {
            PiStreamEvent::ToolEnd { tool_name, is_error: false, .. } if tool_name == "wiki_search" => {
                saw_wiki_tool = true;
            }
            PiStreamEvent::TurnComplete { full_text, .. } => free_text = full_text,
            PiStreamEvent::Error { message, .. } => panic!("unexpected free error: {message}"),
            _ => {}
        }
    }
    assert!(saw_wiki_tool, "keyless free provider must complete tool call");
    assert_eq!(free_text, "ok:free_ai");
    assert_eq!(collect_turn_text(cloud_rx).await, "ok:cloud");

    let conc_reqs = state.requests.lock().unwrap().clone();
    assert!(
        conc_reqs
            .iter()
            .any(|r| r.route == "cloud" && r.authorization.as_deref() == Some("Bearer sk-cloud-mem"))
    );
    assert!(
        conc_reqs
            .iter()
            .filter(|r| r.route == "free_ai")
            .all(|r| r.authorization.is_none())
    );
    assert!(
        backend
            .wiki_search_queries
            .lock()
            .unwrap()
            .contains(&"free-route".to_string())
    );

    // 2. Non-local primary failure (HTTP 500 and missing provider) must NOT trigger local_llm_failure_hook.
    *state.fail_routes.lock().unwrap() = vec!["cloud".to_string(), "local".to_string()];

    let fb_cloud_rx = host
        .send_turn(simple_turn_req(
            "sess-fb-cloud",
            cloud_provider,
            Some(free_backup.clone()),
            false,
            "cloud fails",
        ))
        .await
        .expect("cloud fallback turn");
    assert_eq!(collect_turn_text(fb_cloud_rx).await, "ok:grexlabs");
    assert!(
        hook_calls.lock().unwrap().is_empty(),
        "non-local HTTP fallback must not trigger local_llm_failure_hook: {:?}",
        hook_calls.lock().unwrap()
    );

    let missing_non_local = PiProviderConfig {
        provider_id: "ideadig-missing".to_string(),
        base_url: format!("http://{addr}/missing/v1"),
        model_id: "nope".to_string(),
        api_key: String::new(),
        auth_header: false,
    };
    let fb_missing_nl_rx = host
        .send_turn(simple_turn_req(
            "sess-fb-missing-nl",
            missing_non_local,
            Some(free_backup.clone()),
            false,
            "missing non-local fails",
        ))
        .await
        .expect("missing non-local fallback turn");
    assert_eq!(collect_turn_text(fb_missing_nl_rx).await, "ok:grexlabs");
    assert!(
        hook_calls.lock().unwrap().is_empty(),
        "non-local session-open fallback must not trigger local_llm_failure_hook"
    );

    // 3. Local primary failure (primary_is_local=true) MUST trigger local_llm_failure_hook.
    let fb_local_rx = host
        .send_turn(simple_turn_req(
            "sess-fb-local",
            local_provider,
            Some(free_backup.clone()),
            true,
            "local fails",
        ))
        .await
        .expect("local fallback turn");
    assert_eq!(collect_turn_text(fb_local_rx).await, "ok:grexlabs");
    assert_eq!(
        hook_calls.lock().unwrap().len(),
        1,
        "local HTTP fallback must trigger local_llm_failure_hook once"
    );

    let missing_local = PiProviderConfig {
        provider_id: "ideadig-local-missing".to_string(),
        base_url: format!("http://{addr}/missing-local/v1"),
        model_id: "nope".to_string(),
        api_key: String::new(),
        auth_header: false,
    };
    let fb_missing_local_rx = host
        .send_turn(simple_turn_req(
            "sess-fb-missing-local",
            missing_local,
            Some(free_backup),
            true,
            "missing local fails",
        ))
        .await
        .expect("missing local fallback turn");
    assert_eq!(collect_turn_text(fb_missing_local_rx).await, "ok:grexlabs");
    assert_eq!(
        hook_calls.lock().unwrap().len(),
        2,
        "local session-open fallback must trigger local_llm_failure_hook"
    );

    // 4. Verify models.json was never modified and no temp files remain.
    assert_eq!(snapshot_file_identity(&manifest_path), before);
    let tmp_files: Vec<_> = fs::read_dir(&pi_agent_dir)
        .expect("read pi_agent_dir")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
        .collect();
    assert!(tmp_files.is_empty(), "unexpected temp files: {tmp_files:?}");

    drop(host);
    server_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)]
async fn attached_feed_article_context_persists_across_turns_and_strips_from_history() {
    let _env_guard = pi_env_test_lock();

    let data_dir = tempdir().expect("tempdir");
    let pi_agent_dir = data_dir.path().join("pi-agent");
    let sessions_dir = data_dir.path().join("sessions");
    configure_pi_process_env(&pi_agent_dir, &sessions_dir);

    let captured_payloads: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_route = Arc::clone(&captured_payloads);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(payload): axum::Json<Value>| {
            let store = Arc::clone(&captured_for_route);
            async move {
                let serialized = payload.to_string();
                store.lock().unwrap().push(payload);
                let has_article = serialized.contains("ARTICLE_SECRET_TOKEN_42");
                let reply = if has_article {
                    "article-context-visible"
                } else {
                    "article-context-missing"
                };
                let chunk = json!({
                    "id": "chatcmpl-article",
                    "object": "chat.completion.chunk",
                    "choices": [{
                        "index": 0,
                        "delta": { "role": "assistant", "content": reply },
                        "finish_reason": null
                    }]
                });
                let sse = format!(
                    "data: {chunk}\n\n\
                     data: {{\"id\":\"chatcmpl-article\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                     data: [DONE]\n\n"
                );
                let mut resp = Response::new(Body::from(sse));
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/event-stream"),
                );
                resp
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local_addr");
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let backend = Arc::new(MockBackend::default());
    let host = PiAgentHost::spawn(
        data_dir.path().to_path_buf(),
        Vec::new(),
        Arc::clone(&backend) as Arc<dyn IdeaDigToolBackend>,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("spawn PiAgentHost");

    let provider = PiProviderConfig {
        provider_id: OPENROUTER_PROVIDER_ID.to_string(),
        base_url: format!("http://{addr}/v1"),
        model_id: "qwen/qwen4-35b-a3b".to_string(),
        api_key: "in-memory-test-key".to_string(),
        auth_header: true,
    };
    sync_pi_models_json(&pi_agent_dir, &provider.base_url, &provider.model_id)
        .expect("sync models.json");

    // Turn 1: brand-new session (session_id: None) with attached article context.
    let mut rx1 = host
        .send_turn(ChatTurnRequest {
            session_id: None,
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            primary_is_local: false,
            user_message: "这篇文章的核心论点是什么？".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: Some("feed-article-99".to_string()),
            attached_feed_context: Some(
                "title: Local-First AI\n\n[文章正文]\nARTICLE_SECRET_TOKEN_42".to_string(),
            ),
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(4),
            python_bin: None,
        })
        .await
        .expect("send turn 1");

    let mut new_sid = String::new();
    let mut turn1_reply = String::new();
    while let Some(ev) = rx1.recv().await {
        match ev {
            PiStreamEvent::SessionReady { session_id, .. } => new_sid = session_id,
            PiStreamEvent::TurnComplete { full_text, .. } => turn1_reply = full_text,
            PiStreamEvent::Error { message, .. } => panic!("turn 1 error: {message}"),
            _ => {}
        }
    }
    assert!(!new_sid.is_empty(), "new session id must be allocated");
    assert_eq!(turn1_reply, "article-context-visible");

    // Turn 2: follow-up in the same session without re-sending attached_feed_context;
    // the LLM must still see the article context from turn 1 history.
    let rx2 = host
        .send_turn(ChatTurnRequest {
            session_id: Some(new_sid.clone()),
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider,
            fallback_provider: None,
            primary_is_local: false,
            user_message: "那它最脆弱的前提是什么？".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(4),
            python_bin: None,
        })
        .await
        .expect("send turn 2");
    assert_eq!(collect_turn_text(rx2).await, "article-context-visible");

    // Reload persisted messages for UI: raw <turn_context> / <attached_article> must be stripped!
    let persisted = host
        .load_session_messages(&new_sid)
        .await
        .expect("load_session_messages");
    let user_msgs: Vec<&str> = persisted
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        user_msgs,
        vec!["这篇文章的核心论点是什么？", "那它最脆弱的前提是什么？"]
    );
    assert!(
        persisted.iter().all(|m| !m.content.contains("<turn_context>") && !m.content.contains("<attached_article")),
        "UI history must not leak raw turn_context XML: {persisted:?}"
    );

    drop(host);
    server_task.abort();
}

#[tokio::test]
async fn wiki_propose_evolution_uses_host_turn_context_across_concurrent_sessions_and_fallback_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn spawn_tool_sse_server(
        mode: &'static str,
        tool_call_seq: Arc<AtomicUsize>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |_headers: HeaderMap, body: axum::body::Bytes| {
                let seq = Arc::clone(&tool_call_seq);
                async move {
                    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let msgs = payload["messages"].as_array().cloned().unwrap_or_default();
                    let has_tool_result = msgs
                        .iter()
                        .any(|m| m.get("role").and_then(Value::as_str) == Some("tool"));
                    let last_user = msgs
                        .iter()
                        .rev()
                        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
                        .and_then(|m| m.get("content").and_then(Value::as_str))
                        .unwrap_or("");
                    if mode == "fail_primary" {
                        return Response::builder()
                            .status(StatusCode::BAD_GATEWAY)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(r#"{"error":{"message":"primary down"}}"#))
                            .expect("resp");
                    }
                    if !has_tool_result {
                        let n = seq.fetch_add(1, Ordering::SeqCst);
                        let slug = if last_user.contains("SESS_A") {
                            "claims/from-a"
                        } else if last_user.contains("SESS_B") {
                            "claims/from-b"
                        } else {
                            "claims/from-fallback"
                        };
                        let args = json!({
                            "target_slug": slug,
                            "layer": "MY_STANCE",
                            "summary": format!("summary-{slug}"),
                            "content_markdown": format!("- bullet {slug}"),
                            "session_id": "SPOOFED_SESSION",
                            "turn_id": "SPOOFED_TURN"
                        });
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            json!({
                                "id": format!("chatcmpl-{n}"),
                                "object": "chat.completion.chunk",
                                "choices": [{
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "tool_calls": [{
                                            "index": 0,
                                            "id": format!("call_{n}"),
                                            "type": "function",
                                            "function": {
                                                "name": "wiki_propose_evolution",
                                                "arguments": args.to_string()
                                            }
                                        }]
                                    },
                                    "finish_reason": null
                                }]
                            }),
                            json!({
                                "id": format!("chatcmpl-{n}"),
                                "object": "chat.completion.chunk",
                                "choices": [{
                                    "index": 0,
                                    "delta": {},
                                    "finish_reason": "tool_calls"
                                }]
                            })
                        );
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .expect("sse");
                    }
                    let sse = format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({
                            "id": "chatcmpl-done",
                            "object": "chat.completion.chunk",
                            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "proposed" }, "finish_reason": null }]
                        }),
                        json!({
                            "id": "chatcmpl-done",
                            "object": "chat.completion.chunk",
                            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
                        })
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(sse))
                        .expect("done sse")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/v1"), handle)
    }

    let seq = Arc::new(AtomicUsize::new(1));
    let (ok_url, ok_srv) = spawn_tool_sse_server("ok", Arc::clone(&seq)).await;
    let (fail_url, fail_srv) = spawn_tool_sse_server("fail_primary", Arc::clone(&seq)).await;

    let dir = tempdir().expect("tempdir");
    let pi_agent_dir = dir.path().join("pi-agent");
    let sessions_dir = dir.path().join("sessions");
    let _env_guard = pi_env_test_lock();
    configure_pi_process_env(&pi_agent_dir, &sessions_dir);
    sync_pi_models_manifest(
        &pi_agent_dir,
        &ok_url,
        "test-model",
        &[PiStaticProviderEntry {
            provider_id: "ideadig-local".to_owned(),
            base_url: fail_url.clone(),
            api: OPENAI_COMPLETIONS_API.to_owned(),
            auth_header: false,
            models: vec!["local-model".to_owned()],
        }],
    )
    .expect("sync manifest");

    let backend = Arc::new(MockBackend::default());
    let host = PiAgentHost::spawn(
        dir.path().to_path_buf(),
        Vec::new(),
        Arc::clone(&backend) as Arc<dyn IdeaDigToolBackend>,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("spawn host");

    let ok_provider = PiProviderConfig {
        provider_id: OPENROUTER_PROVIDER_ID.to_owned(),
        base_url: ok_url,
        model_id: "test-model".to_owned(),
        api_key: "sk-test".to_owned(),
        auth_header: true,
    };
    let fail_local = PiProviderConfig {
        provider_id: LOCAL_PROVIDER_ID.to_owned(),
        base_url: fail_url,
        model_id: "local-model".to_owned(),
        api_key: String::new(),
        auth_header: false,
    };

    let make_req = |sid: &str, tid: &str, msg: &str, p: PiProviderConfig, fb: Option<PiProviderConfig>, local: bool| ChatTurnRequest {
        session_id: Some(sid.to_owned()),
        turn_id: Some(tid.to_owned()),
        mode: AgentMode::WikiChat,
        provider: p,
        fallback_provider: fb,
        primary_is_local: local,
        user_message: msg.to_owned(),
        profile_summary: None,
        methodology_names: Vec::new(),
        attached_wiki_slugs: Vec::new(),
        attached_feed_item_id: None,
        attached_feed_context: None,
        studio_topic: None,
        studio_target_audience: None,
        studio_expected_slides: None,
        studio_phase_payload: None,
        max_tool_iterations: Some(4),
        python_bin: None,
    };

    let (rx_a, rx_b) = tokio::join!(
        host.send_turn(make_req("sess-a", "turn-a", "SESS_A propose", ok_provider.clone(), None, false)),
        host.send_turn(make_req("sess-b", "turn-b", "SESS_B propose", ok_provider.clone(), None, false)),
    );
    let (ta, tb) = tokio::join!(
        collect_turn_text(rx_a.expect("rx_a")),
        collect_turn_text(rx_b.expect("rx_b")),
    );
    assert_eq!(ta, "proposed");
    assert_eq!(tb, "proposed");

    let rx_fb = host
        .send_turn(make_req(
            "sess-fb",
            "turn-fb-stable",
            "FALLBACK propose",
            fail_local,
            Some(ok_provider),
            true,
        ))
        .await
        .expect("rx_fb");
    assert_eq!(collect_turn_text(rx_fb).await, "proposed");

    let recorded = backend
        .recorded_proposals
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert_eq!(recorded.len(), 3, "expected 3 recorded proposals, got {recorded:?}");
    for (sid, tid, slug) in [
        ("sess-a", "turn-a", "claims/from-a"),
        ("sess-b", "turn-b", "claims/from-b"),
        ("sess-fb", "turn-fb-stable", "claims/from-fallback"),
    ] {
        assert!(
            recorded.iter().any(|(ctx, req)| {
                ctx.session_id == sid && ctx.turn_id == tid && req.target_slug == slug
            }),
            "missing host-bound ({sid}, {tid}) -> {slug} in {recorded:?}"
        );
    }
    assert!(
        recorded
            .iter()
            .all(|(ctx, _)| ctx.session_id != "SPOOFED_SESSION" && ctx.turn_id != "SPOOFED_TURN"),
        "LLM JSON spoofed keys must never override TurnContext"
    );

    drop(host);
    ok_srv.abort();
    fail_srv.abort();
}
