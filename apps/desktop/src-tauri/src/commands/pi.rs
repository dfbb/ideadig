//! Pi chat streaming, session history, skill listing, approval responses, and confirmed evolution.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use ideadig_agent::{AgentMode, ChatTurnRequest, LOCAL_PROVIDER_ID, PiStreamEvent, StudioPptxPhase};
use ideadig_core::{ProfileConfig, load_methodology, load_profile, load_settings};
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

use super::dto::{
    AgentModeKind, PiAbortSessionRequest, PiChatEvent, PiChatEventKind, PiCitationDto,
    PiCitationKind, PiConfirmEvolutionRequest, PiConfirmEvolutionResult, PiReferenceKind,
    PiRespondApprovalRequest, PiSendMessageRequest, PiSendMessageResult, PiSessionMessageDto,
    PiSessionSummary, PiSkillSummary, StudioPptxPhaseDto, WikiEvolvedEvent,
};
use super::wiki::extract_methodology_names;
use crate::pi_context::{
    PI_CONFIRM_EVOLUTION_TIMEOUT_SECS, build_attached_feed_context,
    build_pi_confirm_evolution_job, derive_pi_session_title,
};
use crate::state::{AppState, PiSessionRecord};

// 15. pi_send_message
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_send_message(
    req: PiSendMessageRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PiSendMessageResult, String> {
    let (provider, fallback_provider) = state
        .build_pi_provider_configs()
        .await
        .map_err(|e| e.to_string())?;

    let paths = state.paths();
    let mode = match req.mode {
        AgentModeKind::WikiChat => AgentMode::WikiChat,
        AgentModeKind::StudioPptx => {
            let project_id = req
                .project_id
                .clone()
                .unwrap_or_else(|| format!("ppt_{}", Uuid::new_v4().simple()));
            let export_dir = paths.exports_dir().join(format!("studio-{project_id}"));
            let phase = match req.pptx_phase.unwrap_or(StudioPptxPhaseDto::Outline) {
                StudioPptxPhaseDto::Outline => StudioPptxPhase::Outline,
                StudioPptxPhaseDto::Build => StudioPptxPhase::Build,
                StudioPptxPhaseDto::Revise => StudioPptxPhase::Revise,
            };
            AgentMode::StudioPptx {
                project_id,
                export_dir,
                phase,
            }
        }
    };

    let profile = load_profile(&paths).unwrap_or_default();
    let methodology_md = load_methodology(&paths).unwrap_or_default();
    let methodology_names = extract_methodology_names(&methodology_md);
    let profile_summary = format_profile_summary(&profile);

    let attached_wiki_slugs: Vec<String> = req
        .references
        .iter()
        .filter(|r| r.kind == PiReferenceKind::Wiki)
        .map(|r| r.id.clone())
        .collect();
    let attached_feed_item_id = req
        .references
        .iter()
        .find(|r| r.kind == PiReferenceKind::Feed)
        .map(|r| r.id.clone());
    let attached_feed_context = attached_feed_item_id.as_deref().and_then(|feed_id| {
        state
            .db()
            .get_feed_item(feed_id)
            .ok()
            .flatten()
            .map(|row| build_attached_feed_context(&row))
            .filter(|ctx| !ctx.trim().is_empty())
    });

    let turn_id = format!("turn_{}", Uuid::new_v4().simple());
    let primary_is_local = provider.provider_id == LOCAL_PROVIDER_ID;
    let turn_req = ChatTurnRequest {
        session_id: req.session_id.clone(),
        mode,
        provider,
        fallback_provider,
        primary_is_local,
        user_message: req.message.clone(),
        profile_summary: Some(profile_summary),
        methodology_names,
        attached_wiki_slugs,
        attached_feed_item_id,
        attached_feed_context,
        studio_topic: None,
        studio_target_audience: None,
        studio_expected_slides: None,
        studio_phase_payload: None,
        max_tool_iterations: Some(12),
        python_bin: load_settings(&paths).ok().and_then(|s| s.python_path),
    };

    let mut rx = state
        .pi_host
        .send_turn(turn_req)
        .await
        .map_err(|e| e.to_string())?;

    let mut resolved_session_id = req
        .session_id
        .clone()
        .unwrap_or_else(|| format!("sess_{}", Uuid::new_v4().simple()));

    // Read initial SessionReady event synchronously so caller gets the exact session_id.
    if let Some(first_ev) = rx.recv().await {
        match first_ev {
            PiStreamEvent::SessionReady { session_id, .. } => {
                resolved_session_id = session_id;
            }
            other => {
                emit_pi_chat_event(&app, &resolved_session_id, &turn_id, other, &state);
            }
        }
    }

    let active_skill = req
        .message
        .trim_start()
        .strip_prefix("/skill:")
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_owned);

    let prev_record = state
        .pi_sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&resolved_session_id)
        .cloned();
    let prev_count = prev_record.as_ref().map(|r| r.message_count).unwrap_or(0);
    let title = derive_pi_session_title(
        prev_record.as_ref().map(|r| r.title.as_str()),
        &req.message,
        &req.references,
    );
    state.record_pi_session(PiSessionRecord {
        session_id: resolved_session_id.clone(),
        title,
        mode: match req.mode {
            AgentModeKind::WikiChat => "wiki_chat".to_owned(),
            AgentModeKind::StudioPptx => "studio_pptx".to_owned(),
        },
        updated_at: Utc::now().to_rfc3339(),
        message_count: prev_count + 1,
        active_skill: active_skill.or_else(|| prev_record.and_then(|r| r.active_skill)),
    });

    let stream_sid = resolved_session_id.clone();
    let stream_tid = turn_id.clone();
    let state_arc = Arc::clone(state.inner());
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            emit_pi_chat_event(&app, &stream_sid, &stream_tid, ev, &state_arc);
        }
    });

    Ok(PiSendMessageResult {
        session_id: resolved_session_id,
        turn_id,
    })
}

// 16. pi_abort_session
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_abort_session(
    req: PiAbortSessionRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state
        .pi_host
        .abort_session(&req.session_id)
        .await
        .map_err(|e| e.to_string())
}

// 17. pi_list_skills
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_list_skills(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<PiSkillSummary>, String> {
    let builtin_dir = state.paths().skills_dir();
    Ok(state
        .pi_host
        .list_skills()
        .into_iter()
        .map(|s| PiSkillSummary {
            name: s.name,
            description: s.description,
            builtin: s.file_path.starts_with(&builtin_dir),
            source_path: s.file_path.display().to_string(),
        })
        .collect())
}

// 18. pi_list_sessions
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_list_sessions(
    state: State<'_, Arc<AppState>>,
    preview_only: Option<bool>,
    session_id: Option<String>,
) -> Result<Vec<PiSessionSummary>, String> {
    list_pi_sessions(state.inner(), preview_only.unwrap_or(false), session_id.as_deref()).await
}

pub async fn list_pi_sessions(
    state: &Arc<AppState>,
    preview_only: bool,
    session_id: Option<&str>,
) -> Result<Vec<PiSessionSummary>, String> {
    let records: Vec<PiSessionRecord> = {
        let sessions = state.pi_sessions.lock().unwrap_or_else(|p| p.into_inner());
        match session_id {
            Some(id) => sessions.get(id).cloned().into_iter().collect(),
            None => sessions.values().cloned().collect(),
        }
    };

    let mut items = Vec::with_capacity(records.len());
    let mut set = tokio::task::JoinSet::new();
    for r in records {
        let mut summary = PiSessionSummary {
            session_id: r.session_id,
            title: r.title,
            mode: if r.mode == "studio_pptx" {
                AgentModeKind::StudioPptx
            } else {
                AgentModeKind::WikiChat
            },
            updated_at: r.updated_at,
            message_count: r.message_count,
            active_skill: r.active_skill,
            messages: None,
        };
        // 侧栏只需要会话索引，选中后才加载对应的历史文件。
        if preview_only {
            items.push(summary);
            continue;
        }
        let pi_host = Arc::clone(&state.pi_host);
        let selected = session_id.is_some();
        set.spawn(async move {
            match pi_host.load_session_messages(&summary.session_id).await {
                Ok(msgs) if !msgs.is_empty() => {
                    summary.messages = Some(
                        msgs.into_iter()
                            .map(|m| PiSessionMessageDto {
                                id: m.id,
                                role: m.role,
                                content: m.content,
                                created_at: m.created_at,
                            })
                            .collect(),
                    );
                }
                Err(err) if selected => return Err(err.to_string()),
                _ => {}
            }
            Ok(summary)
        });
    }
    while let Some(res) = set.join_next().await {
        items.push(res.map_err(|e| e.to_string())??);
    }
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(items)
}

// 19. pi_confirm_evolution
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_confirm_evolution(
    req: PiConfirmEvolutionRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PiConfirmEvolutionResult, String> {
    let proposal = state
        .tool_backend
        .take_proposal_for_turn(&req.session_id, req.turn_id.as_deref());
    let session_title = state
        .pi_sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&req.session_id)
        .map(|r| r.title.clone());
    let attached_feed_title = req
        .source_refs
        .iter()
        .find(|r| r.starts_with("item_"))
        .and_then(|feed_id| state.db().get_feed_item(feed_id).ok().flatten())
        .map(|row| {
            row.translated_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&row.title)
                .to_owned()
        });

    let job = build_pi_confirm_evolution_job(
        &req,
        proposal,
        session_title.as_deref(),
        attached_feed_title.as_deref(),
    );

    let report = state
        .wiki_updater()
        .enqueue_with_timeout(
            job,
            std::time::Duration::from_secs(PI_CONFIRM_EVOLUTION_TIMEOUT_SECS),
        )
        .await
        .map_err(|e| e.to_string())?;

    let _ = app.emit(
        "wiki_evolved",
        WikiEvolvedEvent {
            commit_oid: report.commit_hash.clone(),
            summary: report.commit_summary,
            touched_pages: report.touched_slugs.clone(),
            trigger_kind: "pi_chat_confirmed".to_owned(),
        },
    );

    Ok(PiConfirmEvolutionResult {
        commit_oid: report.commit_hash,
        touched_pages: report.touched_slugs,
    })
}

// 20. pi_respond_approval
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_respond_approval(
    req: PiRespondApprovalRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let sender = {
        let mut guard = state
            .pending_approvals
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(&req.request_id)
    };
    if let Some(tx) = sender {
        let _ = tx.send(req.approved);
    }
    Ok(())
}

fn emit_pi_chat_event(
    app: &AppHandle,
    session_id: &str,
    turn_id: &str,
    ev: PiStreamEvent,
    state: &Arc<AppState>,
) {
    match ev {
        PiStreamEvent::TextDelta { delta, .. } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Delta,
                    text: Some(delta),
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::ThinkingDelta { delta, .. } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Thinking,
                    text: Some(delta),
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::ToolStart {
            tool_name, args, ..
        } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::ToolStart,
                    text: None,
                    tool_name: Some(tool_name),
                    tool_args: Some(serde_json::to_string(&args).unwrap_or_default()),
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::ToolEnd {
            tool_name,
            is_error,
            output_preview,
            ..
        } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::ToolEnd,
                    text: None,
                    tool_name: Some(tool_name.clone()),
                    tool_args: None,
                    tool_output: Some(output_preview),
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
            if tool_name == "wiki_propose_evolution"
                && !is_error
                && let Some(prop) = state
                    .tool_backend
                    .bind_latest_proposal_context(session_id, turn_id)
            {
                let _ = app.emit(
                    "pi_chat_event",
                    PiChatEvent {
                        session_id: session_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        kind: PiChatEventKind::EvolutionProposal,
                        text: None,
                        tool_name: None,
                        tool_args: None,
                        tool_output: None,
                        citation: None,
                        proposal_summary: Some(prop.summary),
                        error: None,
                    },
                );
            }
        }
        PiStreamEvent::TurnComplete { full_text, .. } => {
            for cit in extract_inline_citations(&full_text) {
                let _ = app.emit(
                    "pi_chat_event",
                    PiChatEvent {
                        session_id: session_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        kind: PiChatEventKind::Citation,
                        text: None,
                        tool_name: None,
                        tool_args: None,
                        tool_output: None,
                        citation: Some(cit),
                        proposal_summary: None,
                        error: None,
                    },
                );
            }
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Done,
                    text: Some(full_text),
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::Error { message, .. } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Error,
                    text: None,
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: Some(message),
                },
            );
        }
        PiStreamEvent::SessionReady { .. } => {}
    }
}

fn format_profile_summary(profile: &ProfileConfig) -> String {
    let mut parts = Vec::new();
    if !profile.worldview.is_empty() {
        let wv: Vec<&str> = profile
            .worldview
            .iter()
            .take(3)
            .map(|w| w.statement.as_str())
            .collect();
        parts.push(format!("世界观：{}", wv.join("；")));
    }
    if !profile.stances.is_empty() {
        let st: Vec<String> = profile
            .stances
            .iter()
            .take(4)
            .map(|s| format!("{}（置信度 {:.2}）", s.position, s.confidence))
            .collect();
        parts.push(format!("核心立场：{}", st.join("；")));
    }
    parts.join("\n")
}

fn extract_inline_citations(text: &str) -> Vec<PiCitationDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        let inner = &after_open[..close];
        if let Some(slug) = inner.strip_prefix("W:")
            && !slug.is_empty()
            && seen.insert(inner.to_owned())
        {
            out.push(PiCitationDto {
                code: inner.to_owned(),
                title: slug.to_owned(),
                target_id: slug.to_owned(),
                kind: PiCitationKind::Wiki,
            });
        } else if let Some(src) = inner.strip_prefix("S:")
            && !src.is_empty()
            && seen.insert(inner.to_owned())
        {
            let kind = if src.starts_with("http://") || src.starts_with("https://") {
                PiCitationKind::Source
            } else {
                PiCitationKind::Corpus
            };
            out.push(PiCitationDto {
                code: inner.to_owned(),
                title: src.to_owned(),
                target_id: src.to_owned(),
                kind,
            });
        }
        rest = &after_open[close + 1..];
    }
    out
}
