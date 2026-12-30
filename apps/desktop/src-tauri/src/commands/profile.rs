//! Cognitive profile, interests skeleton, persona/rule version history, effectiveness, and methodology commands.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;

use chrono::Utc;
use ideadig_core::{
    CriterionItem, DailyMetricsRow, DiffLineKind, DirectionSkeleton, EffectivenessSummary,
    InterestNodeSkeleton, InterestPersonaVersionRow, InterestsSkeleton, PersonaEvolutionReport,
    ProfileConfig, ProfileScoringRuleVersionRow, StanceItem, VersionDiff, WorldviewItem,
    WritingSample, WritingStyle, load_methodology, load_profile,
    save_methodology as core_save_methodology, save_profile as core_save_profile,
};
use tauri::{AppHandle, Emitter, State};
use tracing::warn;
use uuid::Uuid;

use super::dto::{
    AcceptInterestCandidateRequest, DailyMetricsDto, DiffLineKindDto, EffectivenessSummaryDto,
    InterestDirectionDto, InterestNodeDto, InterestNodeOrigin, InterestPersonaVersionDto,
    InterestsConfigDto, MethodologyDoc, PendingInterestCandidateDto, PersonaEvolutionResultDto,
    ProfileConfigDto, ProfileScoringRuleVersionDto, ProfileStance, ProfileSuggestionDto,
    ProfileSuggestionStatus, RecommenderEffectivenessResponse, ResolveProfileSuggestionRequest,
    TextDiffLineDto, VersionDiffDto, WikiEvolvedEvent, WritingStyleProfile,
};
use super::{clamp_i64_to_i32, clamp_u64_to_u32};
use crate::profile_suggestion::{
    apply_profile_suggestion_to_config, format_profile_suggestion_display, parse_suggestion_kind,
};
use crate::state::AppState;

// 26. get_profile
#[tauri::command(rename_all = "snake_case")]
pub async fn get_profile(state: State<'_, Arc<AppState>>) -> Result<ProfileConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || build_profile_dto(&state))
        .await
        .map_err(|e| e.to_string())?
}

// 27. save_profile
#[tauri::command(rename_all = "snake_case")]
pub async fn save_profile(
    profile: ProfileConfigDto,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<ProfileConfigDto, String> {
    let paths = state.paths();
    let before = load_profile(&paths).map_err(|e| e.to_string())?;
    let after = dto_to_core_profile(&profile, &before);
    core_save_profile(&paths, &after).map_err(|e| e.to_string())?;

    let updater = state.wiki_updater();
    tokio::spawn(async move {
        match updater.reconcile_profile(&before, &after).await {
            Ok(Some(report)) => {
                let _ = app.emit(
                    "wiki_evolved",
                    WikiEvolvedEvent {
                        commit_oid: report.commit_hash,
                        summary: report.commit_summary,
                        touched_pages: report.touched_slugs,
                        trigger_kind: "profile_reconcile".to_owned(),
                    },
                );
            }
            Ok(None) => {}
            Err(err) => warn!("profile reconcile skipped/failed: {err}"),
        }
    });

    build_profile_dto(&state)
}

// 28. resolve_profile_suggestion
#[tauri::command(rename_all = "snake_case")]
pub async fn resolve_profile_suggestion(
    req: ResolveProfileSuggestionRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<ProfileConfigDto, String> {
    let paths = state.paths();
    let db = state.db();
    let suggestions = db
        .list_profile_suggestions(Some("pending"))
        .map_err(|e| e.to_string())?;
    let target = suggestions
        .into_iter()
        .find(|s| s.id == req.suggestion_id)
        .ok_or_else(|| format!("Profile suggestion '{}' not found", req.suggestion_id))?;

    if req.accept {
        let before = load_profile(&paths).map_err(|e| e.to_string())?;
        let mut profile = before.clone();
        apply_profile_suggestion_to_config(
            &mut profile,
            &target.kind,
            &target.payload_json,
            &target.source_ref,
        );
        core_save_profile(&paths, &profile).map_err(|e| e.to_string())?;

        let updater = state.wiki_updater();
        tokio::spawn(async move {
            match updater.reconcile_profile(&before, &profile).await {
                Ok(Some(report)) => {
                    let _ = app.emit(
                        "wiki_evolved",
                        WikiEvolvedEvent {
                            commit_oid: report.commit_hash,
                            summary: report.commit_summary,
                            touched_pages: report.touched_slugs,
                            trigger_kind: "profile_reconcile".to_owned(),
                        },
                    );
                }
                Ok(None) => {}
                Err(err) => warn!("profile suggestion reconcile skipped/failed: {err}"),
            }
        });
    }

    let next_status = if req.accept { "accepted" } else { "dismissed" };
    db.update_profile_suggestion_status(&req.suggestion_id, next_status)
        .map_err(|e| e.to_string())?;

    build_profile_dto(&state)
}

// 29. get_interests
#[tauri::command(rename_all = "snake_case")]
pub async fn get_interests(state: State<'_, Arc<AppState>>) -> Result<InterestsConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let skeleton = state.task_coordinator().interest_domain().skeleton().map_err(|e| e.to_string())?;
        Ok(skeleton_to_dto_interests(&skeleton, &state.db()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn save_interests(
    interests: InterestsConfigDto,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestsConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let domain = state.task_coordinator().interest_domain();
        let existing = domain.skeleton().map_err(|e| e.to_string())?;
        let next = dto_to_skeleton_interests(&interests, &existing);
        let saved = domain.replace_skeleton(next).map_err(|e| e.to_string())?;
        Ok(skeleton_to_dto_interests(&saved, &state.db()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn accept_interest_candidate(
    req: AcceptInterestCandidateRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestsConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let saved = state.task_coordinator()
            .interest_domain()
            .accept_candidate(
                &req.candidate_id,
                req.accept,
                req.direction_id.as_deref(),
            )
            .map_err(|e| e.to_string())?;
        Ok(skeleton_to_dto_interests(&saved, &state.db()))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn persona_row_to_dto(row: InterestPersonaVersionRow) -> InterestPersonaVersionDto {
    InterestPersonaVersionDto {
        version: clamp_i64_to_i32(row.version),
        content_md: row.content_md,
        structured_json: row.structured_json,
        effective_n_baseline: clamp_u64_to_u32(row.effective_n_baseline),
        trigger_reason: row.trigger_reason,
        is_active: row.is_active,
        created_at: row.created_at,
    }
}

fn profile_rule_row_to_dto(row: ProfileScoringRuleVersionRow) -> ProfileScoringRuleVersionDto {
    ProfileScoringRuleVersionDto {
        profile_id: row.profile_id,
        version: clamp_i64_to_i32(row.version),
        rules_md: row.rules_md,
        effective_n_baseline: clamp_u64_to_u32(row.effective_n_baseline),
        trigger_reason: row.trigger_reason,
        is_active: row.is_active,
        created_at: row.created_at,
    }
}

fn version_diff_to_dto(diff: VersionDiff) -> VersionDiffDto {
    VersionDiffDto {
        from_version: clamp_i64_to_i32(diff.from_version),
        to_version: clamp_i64_to_i32(diff.to_version),
        lines: diff
            .lines
            .into_iter()
            .map(|l| TextDiffLineDto {
                kind: match l.kind {
                    DiffLineKind::Unchanged => DiffLineKindDto::Unchanged,
                    DiffLineKind::Added => DiffLineKindDto::Added,
                    DiffLineKind::Removed => DiffLineKindDto::Removed,
                },
                text: l.text,
            })
            .collect(),
    }
}

fn persona_report_to_dto(report: PersonaEvolutionReport) -> PersonaEvolutionResultDto {
    PersonaEvolutionResultDto {
        persona: persona_row_to_dto(report.persona),
        profile_rules: report
            .profile_rules
            .into_iter()
            .map(profile_rule_row_to_dto)
            .collect(),
        effective_n_baseline: clamp_u64_to_u32(report.effective_n_baseline),
        feedback_items_count: report.feedback_items_count.min(u32::MAX as usize) as u32,
    }
}

fn daily_metrics_row_to_dto(row: DailyMetricsRow) -> DailyMetricsDto {
    DailyMetricsDto {
        metric_date: row.metric_date,
        pool_size: clamp_u64_to_u32(row.pool_size),
        exposures: clamp_u64_to_u32(row.exposures),
        clicks: clamp_u64_to_u32(row.clicks),
        effective_reads: clamp_u64_to_u32(row.effective_reads),
        likes: clamp_u64_to_u32(row.likes),
        dislikes: clamp_u64_to_u32(row.dislikes),
        not_interested: clamp_u64_to_u32(row.not_interested),
        disagrees: clamp_u64_to_u32(row.disagrees),
        bookmarks: clamp_u64_to_u32(row.bookmarks),
        topic_dedup_ratio: row.topic_dedup_ratio,
        avg_pairwise_cosine_distance: row.avg_pairwise_cosine_distance,
        updated_at: row.updated_at,
    }
}

fn effectiveness_summary_to_dto(s: EffectivenessSummary) -> EffectivenessSummaryDto {
    EffectivenessSummaryDto {
        days: s.days,
        start_date: s.start_date,
        end_date: s.end_date,
        pool_size: clamp_u64_to_u32(s.pool_size),
        exposures: clamp_u64_to_u32(s.exposures),
        clicks: clamp_u64_to_u32(s.clicks),
        effective_reads: clamp_u64_to_u32(s.effective_reads),
        likes: clamp_u64_to_u32(s.likes),
        dislikes: clamp_u64_to_u32(s.dislikes),
        not_interested: clamp_u64_to_u32(s.not_interested),
        disagrees: clamp_u64_to_u32(s.disagrees),
        bookmarks: clamp_u64_to_u32(s.bookmarks),
        like_rate: s.like_rate,
        dislike_rate: s.dislike_rate,
        effective_read_rate: s.effective_read_rate,
        avg_topic_dedup_ratio: s.avg_topic_dedup_ratio,
        avg_pairwise_cosine_distance: s.avg_pairwise_cosine_distance,
        daily: s.daily.into_iter().map(daily_metrics_row_to_dto).collect(),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_persona_versions(
    limit: Option<u32>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<InterestPersonaVersionDto>, String> {
    let state = Arc::clone(state.inner());
    let capped = limit.unwrap_or(30).clamp(1, 30) as usize;
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .interest_domain()
            .list_persona_versions(capped)
            .map(|rows| rows.into_iter().map(persona_row_to_dto).collect())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn diff_persona_versions(
    from_version: i32,
    to_version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<VersionDiffDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .interest_domain()
            .diff_persona_versions(i64::from(from_version), i64::from(to_version))
            .map(version_diff_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn rollback_persona_version(
    version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestPersonaVersionDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .interest_domain()
            .rollback_persona(i64::from(version))
            .map(persona_row_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_profile_rule_versions(
    profile_id: String,
    limit: Option<u32>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<ProfileScoringRuleVersionDto>, String> {
    let state = Arc::clone(state.inner());
    let capped = limit.unwrap_or(30).clamp(1, 30) as usize;
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .interest_domain()
            .list_profile_rule_versions(&profile_id, capped)
            .map(|rows| rows.into_iter().map(profile_rule_row_to_dto).collect())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn diff_profile_rule_versions(
    profile_id: String,
    from_version: i32,
    to_version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<VersionDiffDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .interest_domain()
            .diff_profile_rule_versions(
                &profile_id,
                i64::from(from_version),
                i64::from(to_version),
            )
            .map(version_diff_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn rollback_profile_rule_version(
    profile_id: String,
    version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<ProfileScoringRuleVersionDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state.task_coordinator()
            .interest_domain()
            .rollback_profile_rule(&profile_id, i64::from(version))
            .map(profile_rule_row_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_persona_evolution(
    state: State<'_, Arc<AppState>>,
) -> Result<PersonaEvolutionResultDto, String> {
    let report = state
        .task_coordinator()
        .evolve_persona_now("manual_refresh")
        .await?;
    Ok(persona_report_to_dto(report))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_recommender_effectiveness(
    end_date: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<RecommenderEffectivenessResponse, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let effective_end = end_date
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(&today);
        if effective_end == today {
            let _ = state.task_coordinator().feed_pool().refresh_daily_metrics(effective_end);
        }
        let last_7 = state.task_coordinator()
            .feed_pool()
            .effectiveness(7, effective_end)
            .map_err(|e| e.to_string())?;
        let last_30 = state.task_coordinator()
            .feed_pool()
            .effectiveness(30, effective_end)
            .map_err(|e| e.to_string())?;
        Ok(RecommenderEffectivenessResponse {
            last_7_days: effectiveness_summary_to_dto(last_7),
            last_30_days: effectiveness_summary_to_dto(last_30),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 32. get_methodology
#[tauri::command(rename_all = "snake_case")]
pub async fn get_methodology(state: State<'_, Arc<AppState>>) -> Result<MethodologyDoc, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let paths = state.paths();
        let content_md = load_methodology(&paths).map_err(|e| e.to_string())?;
        let updated_at = fs::metadata(paths.methodology_path())
            .ok()
            .and_then(|m| m.modified().ok())
            .map(|t| chrono::DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        Ok(MethodologyDoc {
            content_md,
            updated_at,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 33. save_methodology
#[tauri::command(rename_all = "snake_case")]
pub async fn save_methodology(
    content_md: String,
    state: State<'_, Arc<AppState>>,
) -> Result<MethodologyDoc, String> {
    let paths = state.paths();
    core_save_methodology(&paths, &content_md).map_err(|e| e.to_string())?;
    Ok(MethodologyDoc {
        content_md,
        updated_at: Utc::now().to_rfc3339(),
    })
}

fn build_profile_dto(state: &AppState) -> Result<ProfileConfigDto, String> {
    let core = load_profile(&state.paths()).map_err(|e| e.to_string())?;
    let suggestions = state
        .db()
        .list_profile_suggestions(Some("pending"))
        .map_err(|e| e.to_string())?;

    Ok(ProfileConfigDto {
        worldview: core.worldview.into_iter().map(|w| w.statement).collect(),
        stances: core
            .stances
            .into_iter()
            .map(|s| ProfileStance {
                id: s.id,
                position: s.position,
                evidence_refs: s.source_doc_ids,
            })
            .collect(),
        criteria: core
            .criteria
            .into_iter()
            .map(|c| {
                if c.description.trim().is_empty() {
                    c.name
                } else {
                    format!("{}：{}", c.name, c.description)
                }
            })
            .collect(),
        writing_style: WritingStyleProfile {
            tone: core.writing_style.tone,
            structure_preferences: core.writing_style.structure_rules,
            ppt_guidelines: core.writing_style.ppt_rules.join("\n"),
            excerpts: core
                .writing_style
                .samples
                .into_iter()
                .map(|s| s.excerpt)
                .collect(),
        },
        pending_suggestions: suggestions
            .into_iter()
            .map(|s| {
                let kind = parse_suggestion_kind(&s.kind);
                let (summary, reason) = format_profile_suggestion_display(kind, &s.payload_json);
                ProfileSuggestionDto {
                    id: s.id,
                    kind,
                    summary,
                    reason,
                    detail_json: s.payload_json,
                    source_ref: s.source_ref,
                    status: parse_suggestion_status(&s.status),
                    created_at: s.created_at,
                }
            })
            .collect(),
    })
}

fn dto_to_core_profile(dto: &ProfileConfigDto, existing: &ProfileConfig) -> ProfileConfig {
    let mut used_wv: HashSet<usize> = HashSet::new();
    let worldview = dto
        .worldview
        .iter()
        .map(|stmt| {
            let matched = existing
                .worldview
                .iter()
                .enumerate()
                .find(|(idx, w)| !used_wv.contains(idx) && w.statement == *stmt);
            if let Some((idx, prev)) = matched {
                used_wv.insert(idx);
                WorldviewItem {
                    id: prev.id.clone(),
                    statement: stmt.clone(),
                    source_doc_ids: prev.source_doc_ids.clone(),
                }
            } else {
                WorldviewItem {
                    id: format!("wv_{}", Uuid::new_v4().simple()),
                    statement: stmt.clone(),
                    source_doc_ids: Vec::new(),
                }
            }
        })
        .collect();

    let mut used_cr: HashSet<usize> = HashSet::new();
    let criteria = dto
        .criteria
        .iter()
        .map(|line| {
            let (name, desc) = line
                .split_once('：')
                .or_else(|| line.split_once(':'))
                .map(|(a, b)| (a.trim().to_owned(), b.trim().to_owned()))
                .unwrap_or_else(|| (line.clone(), String::new()));
            let matched = existing
                .criteria
                .iter()
                .enumerate()
                .find(|(idx, c)| !used_cr.contains(idx) && c.name == name && c.description == desc);
            if let Some((idx, prev)) = matched {
                used_cr.insert(idx);
                CriterionItem {
                    id: prev.id.clone(),
                    name,
                    description: desc,
                    source_doc_ids: prev.source_doc_ids.clone(),
                }
            } else {
                CriterionItem {
                    id: format!("cr_{}", Uuid::new_v4().simple()),
                    name,
                    description: desc,
                    source_doc_ids: Vec::new(),
                }
            }
        })
        .collect();

    let summary = if !existing.writing_style.summary.trim().is_empty() {
        existing.writing_style.summary.clone()
    } else {
        dto.writing_style.tone.clone()
    };

    let mut used_samples: HashSet<usize> = HashSet::new();
    let samples = dto
        .writing_style
        .excerpts
        .iter()
        .map(|ex| {
            let matched = existing
                .writing_style
                .samples
                .iter()
                .enumerate()
                .find(|(idx, s)| !used_samples.contains(idx) && s.excerpt == *ex);
            if let Some((idx, prev)) = matched {
                used_samples.insert(idx);
                WritingSample {
                    doc_id: prev.doc_id.clone(),
                    excerpt: ex.clone(),
                }
            } else {
                WritingSample {
                    doc_id: format!("sample_{}", Uuid::new_v4().simple()),
                    excerpt: ex.clone(),
                }
            }
        })
        .collect();

    let stance_confidences: HashMap<&str, f64> = existing
        .stances
        .iter()
        .map(|s| (s.id.as_str(), s.confidence))
        .collect();

    ProfileConfig {
        worldview,
        stances: dto
            .stances
            .iter()
            .map(|s| StanceItem {
                id: s.id.clone(),
                position: s.position.clone(),
                confidence: stance_confidences
                    .get(s.id.as_str())
                    .copied()
                    .unwrap_or(0.80)
                    .clamp(0.0, 1.0),
                source_doc_ids: s.evidence_refs.clone(),
            })
            .collect(),
        criteria,
        writing_style: WritingStyle {
            summary,
            tone: dto.writing_style.tone.clone(),
            structure_rules: dto.writing_style.structure_preferences.clone(),
            ppt_rules: dto
                .writing_style
                .ppt_guidelines
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect(),
            samples,
        },
    }
}

fn skeleton_to_dto_interests(
    cfg: &InterestsSkeleton,
    db: &ideadig_core::Database,
) -> InterestsConfigDto {
    let default_dir_id = cfg
        .directions
        .first()
        .map(|d| d.id.clone())
        .unwrap_or_default();

    InterestsConfigDto {
        directions: cfg
            .directions
            .iter()
            .map(|d| InterestDirectionDto {
                id: d.id.clone(),
                name: d.name.clone(),
                description: d.description.clone(),
                nodes: d
                    .nodes
                    .iter()
                    .map(|n| InterestNodeDto {
                        id: n.id.clone(),
                        name: n.name.clone(),
                        origin: match n.source.as_str() {
                            "user" => InterestNodeOrigin::User,
                            "discovered" => InterestNodeOrigin::Discovered,
                            _ => InterestNodeOrigin::Seed,
                        },
                    })
                    .collect(),
            })
            .collect(),
        custom_keywords: cfg
            .custom_keywords
            .iter()
            .map(|n| InterestNodeDto {
                id: n.id.clone(),
                name: n.name.clone(),
                origin: match n.source.as_str() {
                    "user" => InterestNodeOrigin::User,
                    "discovered" => InterestNodeOrigin::Discovered,
                    _ => InterestNodeOrigin::Seed,
                },
            })
            .collect(),
        pending_candidates: cfg
            .pending_candidates
            .iter()
            .map(|c| {
                let source_title = c
                    .source_item_id
                    .as_deref()
                    .and_then(|id| db.get_article(id).ok().flatten())
                    .map(|it| it.title)
                    .unwrap_or_else(|| c.name.clone());
                PendingInterestCandidateDto {
                    id: c.id.clone(),
                    proposed_name: c.name.clone(),
                    suggested_direction_id: c
                        .suggested_direction_id
                        .clone()
                        .unwrap_or_else(|| default_dir_id.clone()),
                    rationale: if c.reason.is_empty() {
                        c.description.clone()
                    } else {
                        c.reason.clone()
                    },
                    source_title,
                    novel_signal: 0.80,
                    created_at: c.created_at.clone(),
                }
            })
            .collect(),
    }
}

pub fn dto_to_skeleton_interests(
    dto: &InterestsConfigDto,
    existing: &InterestsSkeleton,
) -> InterestsSkeleton {
    let existing_nodes: HashMap<&str, &InterestNodeSkeleton> = existing
        .directions
        .iter()
        .flat_map(|d| d.nodes.iter())
        .chain(existing.custom_keywords.iter())
        .map(|n| (n.id.as_str(), n))
        .collect();

    let map_node = |n: &InterestNodeDto, force_user: bool| -> InterestNodeSkeleton {
        let prev = existing_nodes.get(n.id.as_str()).copied();
        let is_new_or_renamed = match prev {
            None => true,
            Some(old) => old.name.trim() != n.name.trim(),
        };
        let source = if force_user || is_new_or_renamed {
            "user".to_owned()
        } else {
            match n.origin {
                InterestNodeOrigin::Seed => "seed".to_owned(),
                InterestNodeOrigin::User => "user".to_owned(),
                InterestNodeOrigin::Discovered => "discovered".to_owned(),
            }
        };
        InterestNodeSkeleton {
            id: n.id.clone(),
            name: n.name.clone(),
            description: prev
                .map(|old| old.description.clone())
                .unwrap_or_default(),
            source,
        }
    };

    InterestsSkeleton {
        directions: dto
            .directions
            .iter()
            .map(|d| DirectionSkeleton {
                id: d.id.clone(),
                name: d.name.clone(),
                description: d.description.clone(),
                nodes: d.nodes.iter().map(|n| map_node(n, false)).collect(),
            })
            .collect(),
        custom_keywords: dto
            .custom_keywords
            .iter()
            .map(|n| map_node(n, true))
            .collect(),
        pending_candidates: existing.pending_candidates.clone(),
    }
}

fn parse_suggestion_status(raw: &str) -> ProfileSuggestionStatus {
    match raw {
        "accepted" => ProfileSuggestionStatus::Accepted,
        "dismissed" => ProfileSuggestionStatus::Dismissed,
        _ => ProfileSuggestionStatus::Pending,
    }
}
