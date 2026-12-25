#![recursion_limit = "256"]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use ideadig_agent::{
    AgentError, AgentMode, ApprovalCallback, ChatTurnRequest, CorpusSearchParams, FeedQueryParams,
    IdeaDigToolBackend, LoadedSkills, PiAgentHost, PiProviderConfig, PiStreamEvent,
    ProfileReadParams, SkillReadTool, SocialReadParams, SocialSearchParams,
    StudioCreateBlueprintParams, StudioPptxPhase, StudioReadTool, WikiGraphParams,
    WikiHistoryParams, WikiListParams, WikiProposeEvolutionParams, WikiReadParams,
    WikiSearchParams, build_read_only_tools, build_tool_registry, configure_pi_process_env,
    install_builtin_skills, pi_env_test_lock, run_sandboxed_pptx_python, sync_pi_models_json,
};
use pi::sdk::Tool;
use pi::tools::ToolEffects;
use serde_json::{Value, json};
use tempfile::tempdir;

#[derive(Default)]
struct MockBackend {
    wiki_search_queries: Mutex<Vec<String>>,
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
        req: WikiProposeEvolutionParams,
    ) -> Result<Value, AgentError> {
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
        base_url: format!("http://{addr}/v1"),
        model_id: "qwen/qwen4-35b-a3b".to_string(),
        api_key: "in-memory-test-key".to_string(),
    };

    // Turn 1: invokes wiki_search tool and streams final answer over tokio channel.
    let mut rx = host
        .send_turn(ChatTurnRequest {
            session_id: None,
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            user_message: "What does our local wiki say about local-first agents?".to_string(),
            profile_summary: Some("Local-first systems engineer".to_string()),
            methodology_names: vec!["第一性原理".to_string()],
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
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
            mode: AgentMode::WikiChat,
            provider,
            fallback_provider: None,
            user_message: "TRIGGER_ABORT please wait".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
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
        base_url: format!("http://{addr}/v1"),
        model_id: "qwen/qwen4-35b-a3b".to_string(),
        api_key: "in-memory-test-key".to_string(),
    };

    // 2. Concurrent multi-session turns: fast session must complete while slow session is still running.
    let started = Instant::now();
    let mut slow_rx = host
        .send_turn(ChatTurnRequest {
            session_id: Some("sess-slow".to_string()),
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            user_message: "SLOW_SESSION work".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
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
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            user_message: "FAST_SESSION ping".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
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
            mode: AgentMode::WikiChat,
            provider,
            fallback_provider: None,
            user_message: "FOLLOWUP_CHECK".to_string(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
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
