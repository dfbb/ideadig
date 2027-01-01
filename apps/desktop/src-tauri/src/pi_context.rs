//! Pi follow-up attached article context assembly, turn orchestration, citation extraction,
//! `HostEvent` emission, session title derivation, and retry-safe evolution confirmation.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use ideadig_agent::{AgentMode, ChatTurnRequest, LOCAL_PROVIDER_ID, PiStreamEvent, StudioPptxPhase};
use ideadig_core::{
    ProfileConfig, WikiEvolveJob, WikiSourcePayload, WikiTriggerKind, load_methodology,
    load_profile, load_settings,
};
use uuid::Uuid;

use crate::backend_impl::CoreToolBackend;
use crate::commands::wiki::extract_methodology_names;
use crate::commands::{
    AgentModeKind, PiChatEvent, PiChatEventKind, PiCitationDto, PiCitationKind,
    PiConfirmEvolutionRequest, PiConfirmEvolutionResult, PiReferenceContext, PiReferenceKind,
    PiSendMessageRequest, PiSendMessageResult, StudioPptxPhaseDto,
};
use crate::host_event::{HostEvent, HostEventMessage};
use crate::state::{AppState, PiSessionRecord};

const ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS: usize = 9_000;
const ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS: usize = 4_000;
const ATTACHED_FEED_SUMMARY_MAX_CHARS: usize = 2_000;

fn truncate_with_notice(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}\n...(已截断，原文更长)")
    } else {
        prefix
    }
}

pub fn build_attached_feed_context(row: &ideadig_core::FeedItemRow) -> String {
    let mut lines = Vec::new();
    lines.push(format!("article_id: {}", row.id));
    if let Some(zh_title) = row
        .translated_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("translated_title: {zh_title}"));
    }
    if !row.title.trim().is_empty() {
        lines.push(format!("title: {}", row.title.trim()));
    }
    if !row.platform.trim().is_empty() {
        lines.push(format!("platform: {}", row.platform.trim()));
    }
    if let Some(author) = row
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("author: {author}"));
    }
    if let Some(published_at) = row
        .published_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("published_at: {published_at}"));
    }
    if !row.canonical_url.trim().is_empty() {
        lines.push(format!("canonical_url: {}", row.canonical_url.trim()));
    }
    if let Some(summary) = row
        .summary_md
        .as_deref()
        .or(row.summary_one_liner.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "\n[文章摘要]\n{}",
            truncate_with_notice(summary, ATTACHED_FEED_SUMMARY_MAX_CHARS)
        ));
    }
    if let Some(reason) = row
        .recommend_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("\n[推荐理由]\n{reason}"));
    }

    let translated = row
        .translated_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw = row.raw_text.trim();

    match (translated, !raw.is_empty()) {
        (Some(zh), true) => {
            lines.push(format!(
                "\n[文章正文（中文译文）]\n{}",
                truncate_with_notice(zh, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS)
            ));
            if raw != zh {
                lines.push(format!(
                    "\n[原文摘录]\n{}",
                    truncate_with_notice(raw, ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS)
                ));
            }
        }
        (Some(zh), false) => {
            lines.push(format!(
                "\n[文章正文]\n{}",
                truncate_with_notice(zh, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS)
            ));
        }
        (None, true) => {
            lines.push(format!(
                "\n[文章正文]\n{}",
                truncate_with_notice(raw, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS + ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS)
            ));
        }
        (None, false) => {}
    }

    lines.join("\n")
}

pub fn derive_pi_session_title(
    existing_title: Option<&str>,
    message: &str,
    references: &[PiReferenceContext],
) -> String {
    if let Some(existing) = existing_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return existing.to_owned();
    }
    if let Some(feed_ref) = references
        .iter()
        .find(|r| r.kind == PiReferenceKind::Feed && !r.title.trim().is_empty())
    {
        return format!("追问：{}", feed_ref.title.trim())
            .chars()
            .take(36)
            .collect();
    }
    let msg_title: String = message.trim().chars().take(36).collect();
    if msg_title.is_empty() {
        "新对话".to_owned()
    } else {
        msg_title
    }
}

/// Maximum wall-clock duration allowed for an interactive `pi_confirm_evolution` call
/// before cancelling the in-flight LLM evolution and returning an actionable timeout error.
pub const PI_CONFIRM_EVOLUTION_TIMEOUT_SECS: u64 = 90;

/// Builds the `WikiEvolveJob` for `pi_confirm_evolution`, preserving full follow-up context
/// and deriving a meaningful topic `hint_query` instead of querying the opaque session ID.
pub fn build_pi_confirm_evolution_job(
    req: &PiConfirmEvolutionRequest,
    proposal: Option<crate::backend_impl::PendingEvolutionProposal>,
    session_title: Option<&str>,
    attached_feed_title: Option<&str>,
) -> WikiEvolveJob {
    let note_clean: String = req.summary_note.trim().chars().take(6_000).collect();
    let topic_label = attached_feed_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            session_title
                .map(str::trim)
                .map(|s| {
                    s.strip_prefix("追问：")
                        .or_else(|| s.strip_prefix("追问:"))
                        .unwrap_or(s)
                        .trim()
                })
                .filter(|s| !s.is_empty() && !s.starts_with("Pi 对话"))
        });

    let (title, content, hint_query) = if let Some(prop) = proposal {
        (
            prop.title.unwrap_or_else(|| prop.target_slug.clone()),
            format!(
                "目标页: {}\n层级: {}\n摘要: {}\n\n{}\n\n用户确认说明: {}",
                prop.target_slug, prop.layer, prop.summary, prop.content_markdown, note_clean
            ),
            Some(prop.target_slug),
        )
    } else {
        let title = match topic_label {
            Some(t) => format!("追问沉淀：{t}"),
            None => format!("Pi 对话沉淀 ({})", req.session_id),
        };
        let note_first_line = note_clean
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let query_str: String = match (topic_label, note_first_line.is_empty()) {
            (Some(t), false) => format!("{t} {note_first_line}"),
            (Some(t), true) => t.to_owned(),
            (None, false) => note_first_line.to_owned(),
            (None, true) => String::new(),
        }
        .chars()
        .take(160)
        .collect();
        let hint_query = if query_str.trim().is_empty() {
            None
        } else {
            Some(query_str)
        };
        let content = match topic_label {
            Some(t) => format!("讨论主题/当前文章：{t}\n\n{note_clean}"),
            None => note_clean.clone(),
        };
        (title, content, hint_query)
    };

    let note_brief: String = note_clean.chars().take(240).collect();
    let user_note = if req.source_refs.is_empty() {
        Some(note_brief)
    } else {
        Some(format!(
            "{note_brief} (refs: {})",
            req.source_refs.join(", ")
        ))
    };

    WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PiChatConfirmed,
        source: WikiSourcePayload {
            source_id: format!("pi_session_{}", req.session_id),
            kind: "pi_chat".to_owned(),
            title,
            locator: format!("session://{}", req.session_id),
            author: Some("user".to_owned()),
            content,
            user_note,
        },
        hint_query,
        doc_sha256: None,
    }
}

pub fn format_profile_summary(profile: &ProfileConfig) -> String {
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

pub fn extract_inline_citations(text: &str) -> Vec<PiCitationDto> {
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

/// Assembles a host-bound [`ChatTurnRequest`] carrying an explicit `turn_id`.
pub async fn build_turn_request(
    state: &Arc<AppState>,
    req: &PiSendMessageRequest,
    turn_id: &str,
) -> Result<ChatTurnRequest, String> {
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

    let primary_is_local = provider.provider_id == LOCAL_PROVIDER_ID;
    Ok(ChatTurnRequest {
        session_id: req.session_id.clone(),
        turn_id: Some(turn_id.to_owned()),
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
    })
}

/// Forwards a [`PiStreamEvent`] through the [`HostEvent`] seam, peeking host-bound
/// evolution proposals without mutating or hijacking other sessions.
pub fn emit_pi_stream_event(
    host_event: &Arc<dyn HostEvent>,
    tool_backend: &CoreToolBackend,
    session_id: &str,
    turn_id: &str,
    ev: PiStreamEvent,
) {
    let emit_chat = |event: PiChatEvent| host_event.emit(HostEventMessage::PiChat(event));
    match ev {
        PiStreamEvent::TextDelta { delta, .. } => {
            emit_chat(PiChatEvent {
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
            });
        }
        PiStreamEvent::ThinkingDelta { delta, .. } => {
            emit_chat(PiChatEvent {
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
            });
        }
        PiStreamEvent::ToolStart {
            tool_name, args, ..
        } => {
            emit_chat(PiChatEvent {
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
            });
        }
        PiStreamEvent::ToolEnd {
            tool_name,
            is_error,
            output_preview,
            ..
        } => {
            emit_chat(PiChatEvent {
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
            });
            if tool_name == "wiki_propose_evolution"
                && !is_error
                && let Some(prop) = tool_backend.peek_proposal(session_id, Some(turn_id))
            {
                emit_chat(PiChatEvent {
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
                });
            }
        }
        PiStreamEvent::TurnComplete { full_text, .. } => {
            for cit in extract_inline_citations(&full_text) {
                emit_chat(PiChatEvent {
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
                });
            }
            emit_chat(PiChatEvent {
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
            });
        }
        PiStreamEvent::Error { message, .. } => {
            emit_chat(PiChatEvent {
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
            });
        }
        PiStreamEvent::SessionReady { .. } => {}
    }
}

/// Starts a Pi turn, records session metadata, and spawns `HostEvent` stream forwarding.
pub async fn send_pi_message(
    state: &Arc<AppState>,
    req: PiSendMessageRequest,
) -> Result<PiSendMessageResult, String> {
    let turn_id = format!("turn_{}", Uuid::new_v4().simple());
    let turn_req = build_turn_request(state, &req, &turn_id).await?;

    let mut rx = state
        .pi_host
        .send_turn(turn_req)
        .await
        .map_err(|e| e.to_string())?;

    let mut resolved_session_id = req
        .session_id
        .clone()
        .unwrap_or_else(|| format!("sess_{}", Uuid::new_v4().simple()));

    let host_event = state.host_event();
    if let Some(first_ev) = rx.recv().await {
        match first_ev {
            PiStreamEvent::SessionReady { session_id, .. } => {
                resolved_session_id = session_id;
            }
            other => {
                emit_pi_stream_event(
                    &host_event,
                    &state.tool_backend,
                    &resolved_session_id,
                    &turn_id,
                    other,
                );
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
    let state_arc = Arc::clone(state);
    tokio::spawn(async move {
        let he = state_arc.host_event();
        while let Some(ev) = rx.recv().await {
            emit_pi_stream_event(&he, &state_arc.tool_backend, &stream_sid, &stream_tid, ev);
        }
    });

    Ok(PiSendMessageResult {
        session_id: resolved_session_id,
        turn_id,
    })
}

/// Retry-safe evolution confirmation: peeks the proposal before enqueueing and removes it
/// strictly after `WikiUpdater::enqueue_with_timeout` returns `Ok(report)`.
pub async fn confirm_pi_evolution(
    state: &Arc<AppState>,
    req: PiConfirmEvolutionRequest,
) -> Result<PiConfirmEvolutionResult, String> {
    confirm_pi_evolution_with_timeout(
        state,
        req,
        Duration::from_secs(PI_CONFIRM_EVOLUTION_TIMEOUT_SECS),
    )
    .await
}

pub async fn confirm_pi_evolution_with_timeout(
    state: &Arc<AppState>,
    req: PiConfirmEvolutionRequest,
    timeout: Duration,
) -> Result<PiConfirmEvolutionResult, String> {
    let proposal = state
        .tool_backend
        .peek_proposal(&req.session_id, req.turn_id.as_deref());
    let proposal_key = proposal
        .as_ref()
        .map(|p| (p.session_id.clone(), p.turn_id.clone()));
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
        .enqueue_with_timeout(job, timeout)
        .await
        .map_err(|e| e.to_string())?;

    if let Some((psid, ptid)) = proposal_key {
        state.tool_backend.remove_proposal(&psid, &ptid);
    }

    if !report.skipped {
        state.host_event().emit(HostEventMessage::WikiEvolved {
            commit_oid: report.commit_hash.clone(),
            summary: report.commit_summary,
            touched_pages: report.touched_slugs.clone(),
            trigger_kind: "pi_chat_confirmed".to_owned(),
        });
    }

    Ok(PiConfirmEvolutionResult {
        commit_oid: report.commit_hash,
        touched_pages: report.touched_slugs,
        skipped: report.skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ideadig_core::FeedItemRow;

    fn sample_feed_row() -> FeedItemRow {
        FeedItemRow {
            id: "art-1".to_owned(),
            source_id: None,
            external_id: "ext-1".to_owned(),
            canonical_url: "https://example.org/post".to_owned(),
            cluster_id: None,
            title: "Original English Title".to_owned(),
            author: Some("Alice".to_owned()),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-30".to_owned()),
            fetched_at: "2026-12-30T00:00:00Z".to_owned(),
            raw_text: "Original English body.".to_owned(),
            full_text_fetched: true,
            summary_md: Some("Concise summary".to_owned()),
            recommend_reason: Some("High info gain".to_owned()),
            methodology_notes_json: None,
            score_info_gain: Some(0.9),
            matched_node: None,
            rank_score: 0.9,
            is_bookmark: false,
            read_state: "unread".to_owned(),
            is_recommended: true,
            feed_date: Some("2026-12-30".to_owned()),
            translated_title: Some("中文译题".to_owned()),
            translated_text: Some("中文正文内容。".to_owned()),
            widget_clicked: false,
            profile_id: None,
            profile_score: None,
            profile_reason: None,
            tags_json: None,
            enrichment_blocks_json: None,
            summary_one_liner: None,
        }
    }

    #[test]
    fn truncate_with_notice_appends_marker_only_when_exceeding_limit() {
        assert_eq!(truncate_with_notice("abcdef", 6), "abcdef");
        assert_eq!(truncate_with_notice("abcdefg", 6), "abcdef\n...(已截断，原文更长)");
    }

    #[test]
    fn build_attached_feed_context_prefers_translated_body_with_original_excerpt() {
        let ctx = build_attached_feed_context(&sample_feed_row());
        assert!(ctx.contains("translated_title: 中文译题"));
        assert!(ctx.contains("[文章正文（中文译文）]\n中文正文内容。"));
        assert!(ctx.contains("[原文摘录]\nOriginal English body."));
    }

    #[test]
    fn derive_pi_session_title_handles_existing_feed_ref_and_empty_message() {
        assert_eq!(derive_pi_session_title(Some("  已有标题  "), "ignored", &[]), "已有标题");
        let refs = vec![PiReferenceContext {
            kind: PiReferenceKind::Feed,
            id: "art-1".to_owned(),
            title: "深度模块".to_owned(),
        }];
        assert_eq!(derive_pi_session_title(None, "怎么看？", &refs), "追问：深度模块");
        assert_eq!(derive_pi_session_title(None, "   ", &[]), "新对话");
    }

    #[test]
    fn build_pi_confirm_evolution_job_strips_followup_prefix_for_fallback_topic() {
        let req = PiConfirmEvolutionRequest {
            session_id: "sess-9".to_owned(),
            turn_id: None,
            summary_note: "模块边界需要保持深接口。".to_owned(),
            source_refs: vec!["ref-1".to_owned()],
        };
        let job = build_pi_confirm_evolution_job(&req, None, Some("追问：系统架构"), None);
        assert_eq!(job.trigger_kind, WikiTriggerKind::PiChatConfirmed);
        assert_eq!(job.source.title, "追问沉淀：系统架构");
        assert_eq!(job.hint_query.as_deref(), Some("系统架构 模块边界需要保持深接口。"));
        assert!(job.source.user_note.as_deref().unwrap_or("").contains("refs: ref-1"));
    }
}
