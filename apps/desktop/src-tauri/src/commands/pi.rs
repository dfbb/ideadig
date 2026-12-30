//! Thin Tauri IPC adapter for Pi chat streaming, session history, skills, approvals,
//! and confirmed Wiki evolutions. Turn assembly, proposal lifecycle, citation extraction,
//! and `HostEvent` emission live in [`crate::pi_context`].

use std::sync::Arc;

use tauri::State;

use super::dto::{
    AgentModeKind, PiAbortSessionRequest, PiConfirmEvolutionRequest, PiConfirmEvolutionResult,
    PiRespondApprovalRequest, PiSendMessageRequest, PiSendMessageResult, PiSessionMessageDto,
    PiSessionSummary, PiSkillSummary,
};
use crate::pi_context::{confirm_pi_evolution, send_pi_message};
use crate::state::{AppState, PiSessionRecord};

// 15. pi_send_message
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_send_message(
    req: PiSendMessageRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<PiSendMessageResult, String> {
    send_pi_message(state.inner(), req).await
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
    list_pi_sessions(
        state.inner(),
        preview_only.unwrap_or(false),
        session_id.as_deref(),
    )
    .await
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
    state: State<'_, Arc<AppState>>,
) -> Result<PiConfirmEvolutionResult, String> {
    confirm_pi_evolution(state.inner(), req).await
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
