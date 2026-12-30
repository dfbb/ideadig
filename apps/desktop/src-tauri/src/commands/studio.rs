//! Studio document blueprints, draft generation, export, and PPTX synthesis commands.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use ideadig_agent::{AgentMode, ChatTurnRequest, LOCAL_PROVIDER_ID, PiStreamEvent, StudioPptxPhase};
use ideadig_core::{
    BlueprintCounterargument, BlueprintReference, BlueprintRequest, BlueprintSection,
    DocumentBlueprint, StudioExportFormat, StudioProjectRow, load_settings,
};
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

use super::dto::{
    BlueprintRefDto, BlueprintSectionDto, CreateDocBlueprintRequest, DocOutputKind,
    DocumentBlueprintDto, ExportDocRequest, ExportDocResult, ExportFormatDto,
    GenerateDocDraftRequest, OutputKind, SlideOutlineItemDto, StartPptxRequest, StartPptxResult,
    StudioEvent, StudioEventKind, StudioPptxPhaseDto, StudioProject,
};
use super::wiki::extract_string_list;
use crate::state::{AppState, StudioPptxMeta};

// 21. studio_list_projects
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_list_projects(
    state: State<'_, Arc<AppState>>,
    detail_ids: Option<Vec<String>>,
) -> Result<Vec<StudioProject>, String> {
    list_studio_projects(state.inner(), detail_ids).await
}

pub async fn list_studio_projects(
    state: &Arc<AppState>,
    detail_ids: Option<Vec<String>>,
) -> Result<Vec<StudioProject>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let db = state.db();
        let mut rows = db.query_studio_projects(detail_ids.is_some()).map_err(|e| e.to_string())?;
        // 旧调用方仍获取完整项目。侧栏只需标题，首次打开时附带最新项目。
        let mut detailed = HashSet::new();
        if let Some(ids) = detail_ids {
            detailed.extend(ids);
            if detailed.is_empty() && let Some(first) = rows.first() {
                detailed.insert(first.id.clone());
            }
            for row in &mut rows {
                if detailed.contains(&row.id) {
                    *row = db.get_studio_project(&row.id).map_err(|e| e.to_string())?
                        .ok_or_else(|| "项目已移除，请刷新创作台".to_owned())?;
                }
            }
        }
        let meta = state.studio_pptx_meta.lock().unwrap_or_else(|p| p.into_inner());
        let empty = HashMap::new();
        Ok(rows.into_iter().map(|row| {
            let source = if detailed.is_empty() || detailed.contains(&row.id) { &*meta } else { &empty };
            map_studio_project_row(row, source)
        }).collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 22. studio_create_doc_blueprint
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_create_doc_blueprint(
    req: CreateDocBlueprintRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<StudioProject, String> {
    let kind_str = match req.output_kind {
        DocOutputKind::Article => "article",
        DocOutputKind::Report => "report",
        DocOutputKind::Speech => "speech",
    };

    let mut extra = req.extra_notes.unwrap_or_default();
    if !req.source_wiki_ids.is_empty() {
        if !extra.is_empty() {
            extra.push('\n');
        }
        extra.push_str(&format!(
            "优先引用 Wiki 页面: {}",
            req.source_wiki_ids.join(", ")
        ));
    }

    let svc = state.doc_studio_service();
    let (row, _bp) = svc
        .generate_blueprint(BlueprintRequest {
            topic: req.topic,
            output_kind: kind_str.to_owned(),
            target_audience: None,
            target_length_words: None,
            extra_instructions: (!extra.is_empty()).then_some(extra),
        })
        .await
        .map_err(|e| {
            state.task_coordinator().emit_degraded_llm_notice_if_any();
            e.to_string()
        })?;
    state.task_coordinator().emit_degraded_llm_notice_if_any();

    let pptx_meta_map = state
        .studio_pptx_meta
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    Ok(map_studio_project_row(row, &pptx_meta_map))
}

// 23. studio_generate_doc_draft
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_generate_doc_draft(
    req: GenerateDocDraftRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if let Some(existing) = state
        .db()
        .get_studio_project(&req.project_id)
        .map_err(|e| e.to_string())?
        && existing.output_kind == "ppt"
    {
        return Err(format!(
            "Project '{}' is a PPT project and cannot be overwritten as a document draft",
            existing.topic
        ));
    }

    let core_bp = dto_to_core_blueprint(&req.blueprint);
    let svc = state.doc_studio_service();
    let mut rx = svc
        .generate_draft_stream(&req.project_id, &core_bp)
        .await
        .map_err(|e| {
            state.task_coordinator().emit_degraded_llm_notice_if_any();
            e.to_string()
        })?;
    state.task_coordinator().emit_degraded_llm_notice_if_any();

    let project_id = req.project_id;
    let state_arc = Arc::clone(state.inner());
    tokio::spawn(async move {
        let mut failed = false;
        let mut accumulated = String::new();
        while let Some(chunk_res) = rx.recv().await {
            match chunk_res {
                Ok(chunk) => {
                    accumulated.push_str(&chunk);
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id: project_id.clone(),
                            kind: StudioEventKind::DocDelta,
                            text: Some(chunk),
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: None,
                        },
                    );
                }
                Err(err) => {
                    failed = true;
                    state_arc.task_coordinator().emit_degraded_llm_notice_if_any();
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id: project_id.clone(),
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(err.to_string()),
                        },
                    );
                    break;
                }
            }
        }
        state_arc.task_coordinator().emit_degraded_llm_notice_if_any();
        if !failed {
            if accumulated.trim().is_empty() {
                let _ = app.emit(
                    "studio_event",
                    StudioEvent {
                        project_id,
                        kind: StudioEventKind::Error,
                        text: None,
                        outline: None,
                        pptx_path: None,
                        slide_summaries: None,
                        error: Some("Document draft generation returned empty output".to_owned()),
                    },
                );
                return;
            }
            match state_arc.db().get_studio_project(&project_id) {
                Ok(Some(row))
                    if row
                        .draft_md
                        .as_deref()
                        .is_some_and(|d| !d.trim().is_empty()) =>
                {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id,
                            kind: StudioEventKind::DocDone,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: None,
                        },
                    );
                }
                Ok(_) => {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id,
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(
                                "Document draft was not persisted to studio_projects".to_owned(),
                            ),
                        },
                    );
                }
                Err(err) => {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id,
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(format!("Failed to verify saved draft: {err}")),
                        },
                    );
                }
            }
        }
    });

    Ok(())
}

// 24. studio_export_doc
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_export_doc(
    req: ExportDocRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ExportDocResult, String> {
    let db = state.db();
    if let Some(mut proj) = db
        .get_studio_project(&req.project_id)
        .map_err(|e| e.to_string())?
    {
        if proj.output_kind == "ppt" {
            return Err("不能以文档模式导出 PPT 项目".to_string());
        }
        proj.draft_md = Some(req.draft_md);
        proj.updated_at = Utc::now().to_rfc3339();
        db.upsert_studio_project(&proj)
            .map_err(|e| e.to_string())?;
    }

    let core_fmt = match req.format {
        ExportFormatDto::Md => StudioExportFormat::Markdown,
        ExportFormatDto::Docx => StudioExportFormat::Docx,
    };
    let custom_out = req
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let svc = state.doc_studio_service();
    let exported = svc
        .export_document(&req.project_id, core_fmt, custom_out)
        .map_err(|e| e.to_string())?;

    Ok(ExportDocResult {
        project_id: req.project_id,
        format: req.format,
        output_path: exported.display().to_string(),
    })
}

// 25. studio_start_pptx
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_start_pptx(
    req: StartPptxRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<StartPptxResult, String> {
    let project_id = req
        .project_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("ppt_{}", Uuid::new_v4().simple()));
    let paths = state.paths();
    let db = state.db();
    let export_dir = paths.exports_dir().join(format!("studio-{project_id}"));
    fs::create_dir_all(&export_dir).map_err(|e| e.to_string())?;

    let phase = match req.phase {
        StudioPptxPhaseDto::Outline => StudioPptxPhase::Outline,
        StudioPptxPhaseDto::Build => StudioPptxPhase::Build,
        StudioPptxPhaseDto::Revise => StudioPptxPhase::Revise,
    };

    let existing_row = db.get_studio_project(&project_id).ok().flatten();
    if let Some(ref row) = existing_row
        && row.output_kind != "ppt"
    {
        return Err(format!(
            "Project '{}' is a '{}' document project and cannot be overwritten as PPT; create a new PPT project instead",
            row.topic, row.output_kind
        ));
    }
    let existing_session_id = existing_row.as_ref().and_then(|r| r.pi_session_id.clone());
    let before_pptx = if req.phase != StudioPptxPhaseDto::Outline {
        pptx_artifact_signature(&export_dir)
    } else {
        None
    };

    let skill_name = req
        .skill_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("pptx");

    let phase_payload = match req.phase {
        StudioPptxPhaseDto::Outline => format!(
            "/skill:{skill_name} 请先检索个人 PPT 写作规范与本地知识库，为主题「{}」（受众：{}，目标页数：{}）生成 JSON 格式逐页大纲（包含 index, title, core_claim, visual_suggestion, citations, speaker_notes）。仅输出大纲，不要写盘。",
            req.topic, req.audience, req.target_slides
        ),
        StudioPptxPhaseDto::Build => {
            let outline_json = serde_json::to_string_pretty(&req.outline.clone().unwrap_or_default())
                .unwrap_or_else(|_| "[]".to_owned());
            format!(
                "/skill:{skill_name} 请严格按照用户确认的大纲在当前隔离目录编写 slides_spec.json 与 build_deck.py，并调用 studio_run_pptx_python 生成且校验 deck.pptx：\n\n```json\n{outline_json}\n```"
            )
        }
        StudioPptxPhaseDto::Revise => {
            let rev = req
                .revision_prompt
                .as_deref()
                .unwrap_or("请按要求局部优化并重新生成 deck.pptx");
            format!(
                "/skill:{skill_name} 请在当前隔离目录局部修改目标页面并重新调用 studio_run_pptx_python 生成与校验 deck.pptx：\n{rev}"
            )
        }
    };

    let (provider, fallback_provider) = state
        .build_pi_provider_configs()
        .await
        .map_err(|e| e.to_string())?;
    let primary_is_local = provider.provider_id == LOCAL_PROVIDER_ID;
    let turn_req = ChatTurnRequest {
        session_id: existing_session_id.clone(),
        turn_id: None,
        mode: AgentMode::StudioPptx {
            project_id: project_id.clone(),
            export_dir: export_dir.clone(),
            phase,
        },
        provider,
        fallback_provider,
        primary_is_local,
        user_message: phase_payload.clone(),
        profile_summary: None,
        methodology_names: Vec::new(),
        attached_wiki_slugs: Vec::new(),
        attached_feed_item_id: None,
        attached_feed_context: None,
        studio_topic: Some(req.topic.clone()),
        studio_target_audience: Some(req.audience.clone()),
        studio_expected_slides: Some(req.target_slides),
        studio_phase_payload: Some(phase_payload),
        max_tool_iterations: Some(16),
        python_bin: load_settings(&paths).ok().and_then(|s| s.python_path),
    };

    let mut rx = state
        .pi_host
        .send_turn(turn_req)
        .await
        .map_err(|e| e.to_string())?;

    let mut resolved_session_id = existing_session_id
        .unwrap_or_else(|| format!("sess_ppt_{}", Uuid::new_v4().simple()));
    if let Some(first_ev) = rx.recv().await {
        match first_ev {
            PiStreamEvent::SessionReady { session_id, .. } => {
                resolved_session_id = session_id;
            }
            other => {
                emit_studio_pptx_log(&app, &project_id, &other);
            }
        }
    }

    let proj_row = StudioProjectRow {
        id: project_id.clone(),
        topic: req.topic.clone(),
        output_kind: "ppt".to_owned(),
        pi_session_id: Some(resolved_session_id.clone()),
        blueprint_json: existing_row.and_then(|r| r.blueprint_json),
        draft_md: None,
        last_export_path: None,
        updated_at: Utc::now().to_rfc3339(),
    };
    db.upsert_studio_project(&proj_row)
        .map_err(|e| e.to_string())?;

    let mut meta = state
        .studio_pptx_meta
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&project_id)
        .cloned()
        .unwrap_or_default();
    meta.pptx_phase = Some(phase.as_str().to_owned());
    if let Some(outline) = req.outline.clone() {
        meta.pptx_outline = outline;
    }
    state.save_studio_pptx_meta(&project_id, meta);

    let bg_project_id = project_id.clone();
    let bg_phase = req.phase;
    let bg_export_dir = export_dir;
    let state_arc = Arc::clone(state.inner());

    tokio::spawn(async move {
        let mut full_text = String::new();
        while let Some(ev) = rx.recv().await {
            match &ev {
                PiStreamEvent::TextDelta { delta, .. } => {
                    full_text.push_str(delta);
                    emit_studio_pptx_log(&app, &bg_project_id, &ev);
                }
                PiStreamEvent::ToolStart { .. } | PiStreamEvent::ToolEnd { .. } => {
                    emit_studio_pptx_log(&app, &bg_project_id, &ev);
                }
                PiStreamEvent::TurnComplete { full_text: final_txt, .. } => {
                    let combined = if final_txt.trim().is_empty() {
                        full_text.clone()
                    } else {
                        final_txt.clone()
                    };
                    if bg_phase == StudioPptxPhaseDto::Outline {
                        let outline = parse_slide_outline_from_text(&combined);
                        let mut cur_meta = state_arc
                            .studio_pptx_meta
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .get(&bg_project_id)
                            .cloned()
                            .unwrap_or_default();
                        cur_meta.pptx_phase = Some("outline".to_owned());
                        cur_meta.pptx_outline = outline.clone();
                        state_arc.save_studio_pptx_meta(&bg_project_id, cur_meta);
                        let _ = app.emit(
                            "studio_event",
                            StudioEvent {
                                project_id: bg_project_id.clone(),
                                kind: StudioEventKind::PptxOutline,
                                text: Some(combined),
                                outline: Some(outline),
                                pptx_path: None,
                                slide_summaries: None,
                                error: None,
                            },
                        );
                    } else {
                        let after_pptx = pptx_artifact_signature(&bg_export_dir);
                        let produced_fresh = match (&before_pptx, &after_pptx) {
                            (_, None) => false,
                            (_, Some((_, _, len))) if *len == 0 => false,
                            (None, Some(_)) => true,
                            (Some((bp, bm, bl)), Some((ap, am, al))) => {
                                bp != ap || bm != am || bl != al
                            }
                        };
                        if !produced_fresh {
                            let _ = app.emit(
                                "studio_event",
                                StudioEvent {
                                    project_id: bg_project_id.clone(),
                                    kind: StudioEventKind::Error,
                                    text: None,
                                    outline: None,
                                    pptx_path: None,
                                    slide_summaries: None,
                                    error: Some(
                                        "PPTX generation did not produce an updated .pptx artifact"
                                            .to_owned(),
                                    ),
                                },
                            );
                            continue;
                        }
                        let pptx_path_str = after_pptx
                            .as_ref()
                            .map(|(p, _, _)| p.display().to_string());
                        let mut cur_meta = state_arc
                            .studio_pptx_meta
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .get(&bg_project_id)
                            .cloned()
                            .unwrap_or_default();
                        cur_meta.pptx_phase = Some(match bg_phase {
                            StudioPptxPhaseDto::Revise => "revise".to_owned(),
                            _ => "build".to_owned(),
                        });
                        cur_meta.pptx_path = pptx_path_str.clone();
                        let summaries: Vec<String> = if !cur_meta.pptx_outline.is_empty() {
                            cur_meta
                                .pptx_outline
                                .iter()
                                .map(|s| format!("P{} {}：{}", s.index, s.title, s.core_claim))
                                .collect()
                        } else {
                            combined
                                .lines()
                                .map(str::trim)
                                .filter(|l| !l.is_empty())
                                .take(12)
                                .map(str::to_owned)
                                .collect()
                        };
                        cur_meta.pptx_slide_summaries = summaries.clone();
                        state_arc.save_studio_pptx_meta(&bg_project_id, cur_meta);

                        if let Some(ref p_str) = pptx_path_str
                            && let Ok(Some(mut row)) = state_arc.db().get_studio_project(&bg_project_id)
                        {
                            row.last_export_path = Some(p_str.clone());
                            row.updated_at = Utc::now().to_rfc3339();
                            let _ = state_arc.db().upsert_studio_project(&row);
                        }

                        let _ = app.emit(
                            "studio_event",
                            StudioEvent {
                                project_id: bg_project_id.clone(),
                                kind: StudioEventKind::PptxDone,
                                text: Some(combined),
                                outline: None,
                                pptx_path: pptx_path_str,
                                slide_summaries: Some(summaries),
                                error: None,
                            },
                        );
                    }
                }
                PiStreamEvent::Error { message, .. } => {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id: bg_project_id.clone(),
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(message.clone()),
                        },
                    );
                }
                _ => {}
            }
        }
    });

    Ok(StartPptxResult {
        project_id,
        session_id: resolved_session_id,
        phase: req.phase,
    })
}

fn emit_studio_pptx_log(app: &AppHandle, project_id: &str, ev: &PiStreamEvent) {
    let text = match ev {
        PiStreamEvent::TextDelta { delta, .. } => Some(delta.clone()),
        PiStreamEvent::ToolStart { tool_name, .. } => Some(format!("[tool] {tool_name}...\n")),
        PiStreamEvent::ToolEnd {
            tool_name,
            is_error,
            ..
        } => Some(format!(
            "[tool] {tool_name} {}\n",
            if *is_error { "failed" } else { "done" }
        )),
        _ => None,
    };
    if let Some(t) = text {
        let _ = app.emit(
            "studio_event",
            StudioEvent {
                project_id: project_id.to_owned(),
                kind: StudioEventKind::PptxLog,
                text: Some(t),
                outline: None,
                pptx_path: None,
                slide_summaries: None,
                error: None,
            },
        );
    }
}

fn map_studio_project_row(
    row: StudioProjectRow,
    pptx_meta_map: &HashMap<String, StudioPptxMeta>,
) -> StudioProject {
    let blueprint = row
        .blueprint_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<DocumentBlueprint>(raw).ok())
        .map(|bp| core_to_dto_blueprint(&bp));

    let meta = pptx_meta_map.get(&row.id);
    let pptx_phase = meta.and_then(|m| m.pptx_phase.as_deref()).map(|s| match s {
        "build" => StudioPptxPhaseDto::Build,
        "revise" => StudioPptxPhaseDto::Revise,
        _ => StudioPptxPhaseDto::Outline,
    });

    StudioProject {
        id: row.id.clone(),
        topic: row.topic,
        output_kind: match row.output_kind.as_str() {
            "report" => OutputKind::Report,
            "speech" => OutputKind::Speech,
            "ppt" => OutputKind::Ppt,
            _ => OutputKind::Article,
        },
        pi_session_id: row.pi_session_id,
        blueprint,
        draft_md: row.draft_md.unwrap_or_default(),
        pptx_phase,
        pptx_outline: meta.map(|m| m.pptx_outline.clone()).unwrap_or_default(),
        pptx_path: meta
            .and_then(|m| m.pptx_path.clone())
            .or_else(|| (row.output_kind == "ppt").then(|| row.last_export_path.clone()).flatten()),
        pptx_slide_summaries: meta
            .map(|m| m.pptx_slide_summaries.clone())
            .unwrap_or_default(),
        last_export_path: row.last_export_path,
        updated_at: row.updated_at,
    }
}

fn core_to_dto_blueprint(bp: &DocumentBlueprint) -> DocumentBlueprintDto {
    DocumentBlueprintDto {
        thesis: bp.core_thesis.clone(),
        methodology_lenses: bp.methodology_lenses.clone(),
        sections: bp
            .sections
            .iter()
            .enumerate()
            .map(|(i, s)| BlueprintSectionDto {
                id: format!("sec_{}", i + 1),
                heading: s.heading.clone(),
                key_points: s.key_points.clone(),
                citations: s.evidence_refs.clone(),
            })
            .collect(),
        counter_arguments: bp
            .counterarguments_to_address
            .iter()
            .map(|c| {
                if c.response_strategy.is_empty() {
                    c.view.clone()
                } else {
                    format!("{} — {}", c.view, c.response_strategy)
                }
            })
            .collect(),
        references: bp
            .references
            .iter()
            .map(|r| BlueprintRefDto {
                id: r.ref_id.clone(),
                label: r.label.clone(),
                locator: r.locator.clone(),
            })
            .collect(),
    }
}

fn dto_to_core_blueprint(dto: &DocumentBlueprintDto) -> DocumentBlueprint {
    DocumentBlueprint {
        title_candidates: Vec::new(),
        core_thesis: dto.thesis.clone(),
        methodology_lenses: dto.methodology_lenses.clone(),
        sections: dto
            .sections
            .iter()
            .map(|s| BlueprintSection {
                heading: s.heading.clone(),
                key_points: s.key_points.clone(),
                evidence_refs: s.citations.clone(),
                suggested_table_or_callout: None,
            })
            .collect(),
        counterarguments_to_address: dto
            .counter_arguments
            .iter()
            .map(|c| BlueprintCounterargument {
                view: c.clone(),
                response_strategy: String::new(),
                evidence_refs: Vec::new(),
            })
            .collect(),
        references: dto
            .references
            .iter()
            .map(|r| BlueprintReference {
                ref_id: r.id.clone(),
                label: r.label.clone(),
                locator: r.locator.clone(),
            })
            .collect(),
    }
}

fn parse_slide_outline_from_text(text: &str) -> Vec<SlideOutlineItemDto> {
    if let Ok(json_str) = ideadig_core::extract_json_payload(text) {
        if let Ok(list) = serde_json::from_str::<Vec<SlideOutlineItemDto>>(&json_str)
            && !list.is_empty()
        {
            return list;
        }
        if let Ok(val) = serde_json::from_str::<Value>(&json_str)
            && let Some(arr) = val
                .get("slides")
                .or_else(|| val.get("outline"))
                .and_then(Value::as_array)
        {
            let parsed: Vec<SlideOutlineItemDto> = arr
                .iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let title = v.get("title").and_then(Value::as_str)?.to_owned();
                    Some(SlideOutlineItemDto {
                        index: v
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|n| n as u32)
                            .unwrap_or((i + 1) as u32),
                        title,
                        core_claim: v
                            .get("core_claim")
                            .or_else(|| v.get("claim"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        visual_suggestion: v
                            .get("visual_suggestion")
                            .or_else(|| v.get("visual"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        citations: extract_string_list(v, "citations"),
                        speaker_notes: v
                            .get("speaker_notes")
                            .or_else(|| v.get("notes"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                })
                .collect();
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }

    // Fallback: extract Markdown headings as slide items.
    let mut slides = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(title) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
        {
            let idx = (slides.len() + 1) as u32;
            slides.push(SlideOutlineItemDto {
                index: idx,
                title: title.trim().to_owned(),
                core_claim: String::new(),
                visual_suggestion: String::new(),
                citations: Vec::new(),
                speaker_notes: String::new(),
            });
        }
    }
    slides
}

fn pptx_artifact_signature(export_dir: &Path) -> Option<(PathBuf, std::time::SystemTime, u64)> {
    let path = find_generated_pptx(export_dir)?;
    let meta = fs::metadata(&path).ok()?;
    let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    Some((path, modified, meta.len()))
}

fn find_generated_pptx(export_dir: &Path) -> Option<PathBuf> {
    let default_deck = export_dir.join("deck.pptx");
    if default_deck.is_file() {
        return Some(default_deck);
    }
    let entries = fs::read_dir(export_dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"))
        {
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| modified >= *t) {
                best = Some((modified, path));
            }
        }
    }
    best.map(|(_, p)| p)
}
