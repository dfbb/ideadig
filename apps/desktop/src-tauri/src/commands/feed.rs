//! App status, cold start, sync triggers, feed listing, feedback, block rules, hydration, and directory trees.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use ideadig_core::{
    ArticleRow, BlockRuleKind, BlockRuleRow, FeedArticleView, FeedView, FeedViewQuery,
    MAX_BOOKMARKS_HARD_CAP, PoolFeedbackEvent, SyncTrigger, TranslatableKind,
    can_offer_item_translation, compute_next_scheduled_run, is_translatable_source, load_settings,
    needs_zh_translation, save_settings as core_save_settings,
};
use ideadig_ingest::parse_file;
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};
use tracing::warn;
use uuid::Uuid;

use super::dto::{
    AddBlockRuleRequest, AppStatus, BackgroundTaskStartResult, BlockRuleDto, BlockRuleKindDto,
    BookmarkTreeEntryDto, BookmarkTreeRequest, ClearFetchedActiveSearchResult,
    ClearFetchedFeedResult, ClusterRelatedArticleDto, ColdStartResultDto, DailySyncResultDto,
    EnrichmentDto, FeedComment, FeedFilterRequest, FeedItemDto, FeedTabFilter,
    FeedbackActionDto, FilterScoreEntryDto, GetFeedItemDetailRequest, GetItemFilterLogRequest,
    GuiFeedReadStateEvent, HydrateItemRequest, HydrateItemResult, InterestGenerationEvent,
    InterestGenerationEventKind, ItemFilterLogResponse, LoadCommentsRequest, MethodologyNoteDto,
    ReadState, RecordExposureRequest, RecordExposureResult, RecordReadingProgressRequest,
    ResolvedFilterRunDto, ResolvedFilterStepDto, RssDirectoryEntryDto, RssDirectoryRequest,
    RunColdStartRequest, SubmitFeedbackRequest, SubmitFeedbackResult, TriggerActiveSearchRequest,
    TriggerDailySyncRequest, VoteStateDto,
};
use super::settings::{dedup_dir_paths, diting_source_string};
use super::{clamp_i64_to_i32, clamp_u64_to_u32};
use crate::host_event::HostEventMessage;
use crate::state::{AppState, InterestGenTrigger};

pub async fn build_app_status(state: &Arc<AppState>) -> Result<AppStatus, String> {
    let st = Arc::clone(state);
    let (
        paths,
        interests_ready,
        corpus_count,
        wiki_page_count,
        unread_feed_count,
        runtime,
        active_search_runtime,
        bookmark_sync_runtime,
        interest_runtime,
        persona_evolve_running,
        active_persona_version,
        effective_interactions_since_persona,
    ) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let paths = st.paths();
        let db = st.db();
        let wiki_store = st.wiki_store();
        let interests_ready = st.task_coordinator().has_interests_ready();
        let (corpus_count, unread_feed_count) = db.sidebar_counts().map_err(|e| e.to_string())?;
        let wiki_page_count = wiki_store.page_count().map_err(|e| e.to_string())?;
        let runtime = st
            .sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let active_search_runtime = st
            .active_search_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let bookmark_sync_runtime = st
            .bookmark_sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let interest_runtime = st.task_coordinator().interest_gen_runtime();
        let persona_evolve_running = st.task_coordinator().is_persona_evolve_running();
        let active_persona_version = st.task_coordinator()
            .interest_domain()
            .active_persona()
            .ok()
            .flatten()
            .map(|p| clamp_i64_to_i32(p.version));
        let effective_interactions_since_persona = st.task_coordinator()
            .interest_domain()
            .effective_interactions_since_active()
            .map(clamp_u64_to_u32)
            .unwrap_or(0);
        Ok((
            paths,
            interests_ready,
            corpus_count,
            wiki_page_count,
            unread_feed_count,
            runtime,
            active_search_runtime,
            bookmark_sync_runtime,
            interest_runtime,
            persona_evolve_running,
            active_persona_version,
            effective_interactions_since_persona,
        ))
    })
    .await
    .map_err(|e| e.to_string())??;

    let bridge = state.social().bridge_status().await;
    let bridge_connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
    if bridge_connected {
        state.task_coordinator().mark_chrome_bridge_connected();
    }
    let (snapshot, _snap_settings) = state
        .build_orchestrator_snapshot(Utc::now(), Some(bridge_connected), false)
        .await
        .map_err(|e| e.to_string())?;
    let next_scheduled_sync =
        compute_next_scheduled_run(&snapshot, Some(state.task_coordinator().quiet_until_utc()))
            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string());
    let chrome_alert = state.task_coordinator().chrome_alert_snapshot();
    let content_translation = state.task_coordinator().translation_snapshot();

    Ok(AppStatus {
        initialized: interests_ready || corpus_count > 0 || wiki_page_count > 0,
        interests_ready,
        interest_gen_running: interest_runtime.running,
        interest_gen_queued: interest_runtime.queued_count,
        interest_gen_stage: interest_runtime.stage,
        data_dir: paths.root.display().to_string(),
        corpus_count,
        wiki_page_count,
        unread_feed_count,
        syncing: runtime.syncing,
        sync_stage: runtime.sync_stage,
        sync_progress_pct: runtime.sync_progress_pct,
        active_search_running: active_search_runtime.syncing,
        active_search_stage: active_search_runtime.sync_stage,
        active_search_progress_pct: active_search_runtime.sync_progress_pct,
        bookmark_sync_running: bookmark_sync_runtime.syncing,
        bookmark_sync_stage: bookmark_sync_runtime.sync_stage,
        bookmark_sync_progress_pct: bookmark_sync_runtime.sync_progress_pct,
        persona_evolve_running,
        active_persona_version,
        effective_interactions_since_persona,
        next_scheduled_sync,
        last_sync_at: runtime.last_sync_at,
        chrome_bridge_connected: bridge_connected,
        diting_running: bridge.diting_running,
        diting_version: bridge.diting_version,
        diting_source: bridge.diting_source.map(diting_source_string),
        extension_connected: bridge.extension_connected,
        chrome_unauthenticated_platforms: chrome_alert.unauthenticated_platforms,
        pending_chrome_disconnect_dialog: chrome_alert.pending_disconnect_dialog,
        content_translation,
    })
}

// 1. get_app_status
#[tauri::command(rename_all = "snake_case")]
pub async fn get_app_status(state: State<'_, Arc<AppState>>) -> Result<AppStatus, String> {
    build_app_status(state.inner()).await
}

// 2. run_cold_start
#[tauri::command(rename_all = "snake_case")]
pub async fn run_cold_start(
    req: RunColdStartRequest,
    _app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<ColdStartResultDto, String> {
    if state.task_coordinator().is_storage_migration_running() {
        return Err("存储目录正在切换中，请稍后再执行冷启动".to_owned());
    }
    if req.reset_existing {
        let daily_syncing = state
            .sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .syncing;
        if daily_syncing
            || state.task_coordinator().is_active_search_running()
            || state.task_coordinator().interest_gen_runtime().running
            || state.task_coordinator().is_bookmark_sync_running()
        {
            return Err(
                "RSS 采集、主动搜索、冷启动或社媒收藏抓取正在进行中，请等待完成后再清空重新冷启动"
                    .to_owned(),
            );
        }
        let (cleared_bm, cleared_docs, _preserved_kw) = state
            .reset_for_cold_start_rerun()
            .await
            .map_err(|e| e.to_string())?;
        state.emit_interest_event(InterestGenerationEvent {
            kind: InterestGenerationEventKind::Progress,
            stage: "corpus_scan".to_owned(),
            detail: format!(
                "已清空 {cleared_bm} 条已抓取社媒收藏、{cleared_docs} 条本地文档缓存、旧个人知识库与历史断点，重新开始分阶段认知冷启动…"
            ),
            completed: 0,
            total: 1,
            queued_count: 0,
            directions_count: 0,
            nodes_count: 0,
            interests_ready: state.task_coordinator().has_interests_ready(),
            error: None,
        });
    }
    let dirs: Vec<PathBuf> = dedup_dir_paths(&req.corpus_dirs);
    let paths = state.paths();
    if !dirs.is_empty()
        && let Ok(mut settings) = load_settings(&paths)
    {
        settings.corpus_dirs = dirs.clone();
        let _ = core_save_settings(&paths, &settings);
        state.inner().restart_watcher(dirs.clone());
    }

    let trigger = InterestGenTrigger {
        reason: if req.reset_existing {
            "清空已抓取数据并重新执行认知冷启动".to_owned()
        } else {
            "手动执行认知冷启动与关注点生成".to_owned()
        },
        corpus_dirs: dirs,
        include_bookmarks: req.include_bookmarks,
        bookmark_platforms: req.bookmark_platforms,
        max_bookmarks_per_platform: (req.max_bookmarks_per_platform as usize)
            .clamp(1, MAX_BOOKMARKS_HARD_CAP),
        resume_incomplete: !req.reset_existing,
        auto_chain_collection: false,
        skip_wiki_seed: false,
    };

    let res = state
        .inner().task_coordinator()
        .enqueue_interest_generation_and_wait(trigger)
        .await?;

    Ok(ColdStartResultDto {
        job_id: res.job_id,
        ingested_docs: res.docs_ingested as u32,
        bookmark_items: res.bookmarks_ingested as u32,
        directions_created: res.directions_count as u32,
        wiki_pages_created: res.wiki_commits as u32,
    })
}

// 3. trigger_daily_sync
#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_daily_sync(
    req: TriggerDailySyncRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<DailySyncResultDto, String> {
    let job_id = if req.rss_only {
        state.task_coordinator().start_rss_sync_background(SyncTrigger::Manual, req.force)?
    } else {
        state.task_coordinator()
            .start_all_collection_tracks_background(SyncTrigger::Manual, req.force, req.platforms)?
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("sync_{}", Uuid::new_v4().simple()))
    };
    Ok(DailySyncResultDto {
        job_id,
        fetched_total: 0,
        clustered_total: 0,
        new_bookmarks: 0,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_active_search(
    req: Option<TriggerActiveSearchRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<BackgroundTaskStartResult, String> {
    let platforms = req.and_then(|r| r.platforms);
    let job_id = state.task_coordinator().start_active_search_background(SyncTrigger::Manual, platforms)?;
    Ok(BackgroundTaskStartResult {
        job_id,
        started: true,
        message: crate::i18n::tr(crate::i18n::active_locale(), "shell.activeSearch.started"),
    })
}

fn parse_vote_state(raw: Option<&str>) -> Option<VoteStateDto> {
    match raw.map(str::trim) {
        Some("like") => Some(VoteStateDto::Like),
        Some("dislike") => Some(VoteStateDto::Dislike),
        Some("not_interested") => Some(VoteStateDto::NotInterested),
        Some("disagree") => Some(VoteStateDto::Disagree),
        _ => None,
    }
}

#[derive(Default)]
struct ParsedArticleFeatures {
    topics: Vec<String>,
    keywords: Vec<String>,
    claims: Vec<String>,
    innovation: Option<String>,
}

fn parse_article_features(raw: Option<&str>) -> ParsedArticleFeatures {
    let Some(text) = raw.filter(|s| !s.trim().is_empty()) else {
        return ParsedArticleFeatures::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return ParsedArticleFeatures::default();
    };
    let extract_vec = |key: &str| -> Vec<String> {
        val.get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let innovation = val
        .get("innovation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    ParsedArticleFeatures {
        topics: extract_vec("topics"),
        keywords: extract_vec("keywords"),
        claims: extract_vec("claims"),
        innovation,
    }
}

fn build_rss_source_title_map(db: &ideadig_core::Database) -> HashMap<String, String> {
    db.list_sources(Some("rss"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let title = serde_json::from_str::<Value>(&s.config_json)
                .ok()
                .and_then(|v| {
                    v.get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_owned)
                })?;
            Some((s.id, title))
        })
        .collect()
}

fn map_article_to_dto(
    row: ArticleRow,
    bookmarked_in_app: bool,
    cluster_related: Vec<ClusterRelatedArticleDto>,
    rss_source_titles: &HashMap<String, String>,
) -> FeedItemDto {
    let methodology_notes = parse_methodology_notes(row.methodology_notes_json.as_deref());
    let tags = parse_tags_json(row.tags_json.as_deref());
    let enrichment = parse_enrichment_json(row.enrichment_blocks_json.as_deref());
    let features = parse_article_features(row.features_json.as_deref());
    let topics = if !features.topics.is_empty() {
        features.topics
    } else {
        tags.clone()
    };
    let is_arxiv =
        row.platform.eq_ignore_ascii_case("arxiv") || row.canonical_url.contains("arxiv.org");
    let can_translate = can_offer_item_translation(
        &row.platform,
        &row.canonical_url,
        &row.title,
        &row.raw_text,
        row.full_text_fetched,
    );
    let source_title = if row.platform.eq_ignore_ascii_case("rss") {
        row.source_id
            .as_deref()
            .and_then(|id| rss_source_titles.get(id).cloned())
    } else {
        None
    };
    let mut cluster_sources = Vec::new();
    let mut seen_sources = HashSet::new();
    let primary_label = source_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(row.platform.as_str());
    if !primary_label.is_empty() && seen_sources.insert(primary_label.to_ascii_lowercase()) {
        cluster_sources.push(primary_label.to_owned());
    }
    for rel in &cluster_related {
        let label = rel
            .source_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(rel.platform.as_str());
        if !label.is_empty() && seen_sources.insert(label.to_ascii_lowercase()) {
            cluster_sources.push(label.to_owned());
        }
    }
    let vote_state = parse_vote_state(row.vote_state.as_deref());

    FeedItemDto {
        id: row.id,
        source_id: row.source_id.unwrap_or_default(),
        external_id: row.external_id,
        canonical_url: row.canonical_url,
        cluster_id: row.cluster_id,
        cluster_primary_id: row.cluster_primary_id,
        cluster_related,
        cluster_sources,
        simhash_hex: row.simhash.map(|s| format!("{s:016x}")),
        title: row.title,
        translated_title: row.translated_title,
        author: row.author,
        source_title,
        platform: row.platform,
        published_at: row.published_at,
        fetched_at: row.fetched_at,
        raw_text: row.raw_text,
        translated_text: row.translated_text,
        full_text_fetched: row.full_text_fetched,
        can_translate,
        summary_md: row.summary_md.unwrap_or_default(),
        summary_one_liner: row.summary_one_liner,
        recommend_reason: row.recommend_reason.unwrap_or_default(),
        methodology_notes,
        topics,
        keywords: features.keywords,
        claims: features.claims,
        innovation: features.innovation,
        quality_score_10: row.quality_score_10,
        importance_score_10: row.importance_score_10,
        originality_score_10: row.originality_score_10,
        info_gain_score_10: row.info_gain_score_10,
        quality_10: row.quality_10,
        score_quality: row.score_quality,
        score_local_interest: row.score_local_interest,
        score_llm_semantic: row.score_llm_semantic,
        score_info_gain: row.score_info_gain,
        score_explore: row.score_explore,
        score_freshness: row.score_freshness,
        score_penalty: row.score_penalty,
        rank_score: row.rank_score,
        is_bookmark: row.is_bookmark,
        bookmarked_in_app,
        in_pool: row.in_pool,
        read_state: parse_read_state(&row.read_state),
        vote_state,
        effective_read: row.effective_read,
        dwell_secs: row.dwell_secs,
        scroll_progress: row.scroll_progress,
        exposed_at: row.exposed_at,
        clicked_at: row.clicked_at,
        is_arxiv,
        feed_date: row.feed_date,
        widget_clicked: row.widget_clicked,
        profile_id: row.profile_id,
        profile_score: row.profile_score,
        profile_reason: row.profile_reason.unwrap_or_default(),
        tags,
        enrichment,
    }
}

fn build_cluster_related_dtos(
    related_rows: &[ArticleRow],
    exclude_id: &str,
    rss_source_titles: &HashMap<String, String>,
) -> Vec<ClusterRelatedArticleDto> {
    related_rows
        .iter()
        .filter(|r| r.id != exclude_id)
        .map(|r| {
            let source_title = if r.platform.eq_ignore_ascii_case("rss") {
                r.source_id
                    .as_deref()
                    .and_then(|id| rss_source_titles.get(id).cloned())
            } else {
                None
            };
            ClusterRelatedArticleDto {
                id: r.id.clone(),
                title: r.title.clone(),
                translated_title: r.translated_title.clone(),
                platform: r.platform.clone(),
                source_title,
                canonical_url: r.canonical_url.clone(),
                published_at: r.published_at.clone(),
            }
        })
        .collect()
}

fn map_view_list_to_dtos(
    db: &ideadig_core::Database,
    views: Vec<FeedArticleView>,
) -> Vec<FeedItemDto> {
    let resolved: Vec<(ArticleRow, bool)> = views
        .into_iter()
        .filter_map(|v| {
            let row = db.get_article(&v.id).ok().flatten()?;
            Some((row, v.bookmarked_in_app))
        })
        .collect();
    let mut related_by_primary: HashMap<String, Vec<ArticleRow>> = HashMap::new();
    for (row, _) in &resolved {
        let primary_id = row.cluster_primary_id.as_deref().unwrap_or(row.id.as_str());
        if !related_by_primary.contains_key(primary_id) {
            let rels = db
                .list_cluster_related_articles(primary_id)
                .unwrap_or_default();
            related_by_primary.insert(primary_id.to_owned(), rels);
        }
    }
    let need_rss_titles = resolved
        .iter()
        .any(|(r, _)| r.platform.eq_ignore_ascii_case("rss"))
        || related_by_primary
            .values()
            .flatten()
            .any(|r| r.platform.eq_ignore_ascii_case("rss"));
    let rss_source_titles = if need_rss_titles {
        build_rss_source_title_map(db)
    } else {
        HashMap::new()
    };
    resolved
        .into_iter()
        .map(|(row, bookmarked_in_app)| {
            let primary_id = row.cluster_primary_id.as_deref().unwrap_or(row.id.as_str());
            let cluster_related = related_by_primary
                .get(primary_id)
                .map(|rows| build_cluster_related_dtos(rows, &row.id, &rss_source_titles))
                .unwrap_or_default();
            map_article_to_dto(row, bookmarked_in_app, cluster_related, &rss_source_titles)
        })
        .collect()
}

fn query_pool_dtos_for_date(state: &AppState, feed_date: Option<&str>) -> Result<Vec<FeedItemDto>, String> {
    let query = FeedViewQuery {
        view: FeedView::Recommended,
        feed_date: feed_date
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned),
        limit: 200,
        ..Default::default()
    };
    let views = state.task_coordinator().feed_pool().query(&query).map_err(|e| e.to_string())?;
    Ok(map_view_list_to_dtos(&state.db(), views))
}

/// Queries authoritative feed views strictly through `FeedPoolAndFeedback::query_view`.
pub async fn query_feed_items(
    state: &Arc<AppState>,
    filter: FeedFilterRequest,
) -> Result<Vec<FeedItemDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let feed_date = filter
            .date
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned);
        let view = match filter.tab {
            FeedTabFilter::Recommended | FeedTabFilter::Unread => FeedView::Recommended,
            FeedTabFilter::All => {
                if feed_date.is_some() {
                    FeedView::AllRss
                } else {
                    FeedView::AllNonBookmark
                }
            }
            FeedTabFilter::HighGain => FeedView::HighGain,
            FeedTabFilter::Bookmarks => FeedView::Bookmarks,
            FeedTabFilter::ActiveSearch => FeedView::ActiveSearch,
        };
        let query = FeedViewQuery {
            view,
            feed_date,
            platform: filter.platform,
            feedback: filter.feedback,
            unread_only: filter.unread_only || filter.tab == FeedTabFilter::Unread,
            search_query: filter.query,
            limit: filter.limit.unwrap_or(100) as usize,
            offset: filter.offset.unwrap_or(0) as usize,
        };
        let views = state.task_coordinator().feed_pool().query(&query).map_err(|e| e.to_string())?;
        Ok(map_view_list_to_dtos(&state.db(), views))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_feed(
    filter: FeedFilterRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<FeedItemDto>, String> {
    query_feed_items(state.inner(), filter).await
}

fn build_submit_feedback_result(
    state: &AppState,
    outcome: ideadig_core::PoolFeedbackOutcome,
) -> Result<SubmitFeedbackResult, String> {
    let fb_state = state
        .db()
        .get_feedback_item_state(&outcome.item_id)
        .map_err(|e| e.to_string())?;
    let article = state
        .db()
        .get_article(&outcome.item_id)
        .map_err(|e| e.to_string())?;
    let pool_order = if outcome.reordered {
        let feed_date = article.as_ref().and_then(|a| a.feed_date.as_deref());
        Some(query_pool_dtos_for_date(state, feed_date)?)
    } else {
        None
    };
    Ok(SubmitFeedbackResult {
        item_id: outcome.item_id,
        recorded: outcome.recorded,
        read_state: parse_read_state(&outcome.read_state),
        vote_state: parse_vote_state(outcome.vote_state.as_deref()),
        bookmarked_in_app: fb_state.as_ref().is_some_and(|s| s.bookmarked_in_app),
        effective_read: outcome.effective_read,
        dwell_secs: fb_state.as_ref().map_or(0.0, |s| s.dwell_secs),
        scroll_progress: fb_state.as_ref().map_or(0.0, |s| s.scroll_progress),
        model_updated: outcome.model_updated,
        reordered: outcome.reordered,
        wiki_enqueued: outcome.pending_wiki.is_some(),
        pool_order,
    })
}

/// Applies a single `PoolFeedbackEvent`, spawns any async Wiki update, and returns the
/// latest authoritative **入选池** order whenever the unread pool is reordered.
pub async fn apply_pool_feedback(
    state: &Arc<AppState>,
    item_id: String,
    event: PoolFeedbackEvent,
) -> Result<SubmitFeedbackResult, String> {
    let st_record = Arc::clone(state);
    let item_for_record = item_id.clone();
    let (outcome, result) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let now = Utc::now();
        let pool_date = st_record
            .db()
            .get_article(&item_for_record)
            .ok()
            .flatten()
            .and_then(|a| a.feed_date);
        let outcome = st_record.task_coordinator()
            .feed_pool()
            .record_feedback(&item_for_record, event, now, pool_date.as_deref())
            .map_err(|e| e.to_string())?;
        let res = build_submit_feedback_result(&st_record, outcome.clone())?;
        Ok((outcome, res))
    })
    .await
    .map_err(|e| e.to_string())??;

    if let Some(pending) = outcome.pending_wiki {
        let feed_pool = state.task_coordinator().feed_pool();
        let host_event = state.host_event();
        let trigger_label = pending.job.trigger_kind.as_str().to_owned();
        tokio::spawn(async move {
            match feed_pool.run_pending_wiki(pending).await {
                Ok(report) => {
                    host_event.emit(HostEventMessage::WikiEvolved {
                        commit_oid: report.commit_hash,
                        summary: report.commit_summary,
                        touched_pages: report.touched_slugs,
                        trigger_kind: trigger_label,
                    });
                }
                Err(err) => {
                    warn!("background WikiUpdater evolution after feedback failed: {err}");
                }
            }
        });
    }

    Ok(result)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn record_feed_exposure(
    req: RecordExposureRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<RecordExposureResult, String> {
    let res = apply_pool_feedback(
        state.inner(),
        req.item_id,
        PoolFeedbackEvent::Exposure {
            date: req.date,
            visible_secs: req.visible_secs,
        },
    )
    .await?;
    Ok(RecordExposureResult {
        item_id: res.item_id,
        recorded: res.recorded,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn record_widget_click(
    item_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let res = apply_pool_feedback(state.inner(), item_id, PoolFeedbackEvent::WidgetClick).await?;
    Ok(res.recorded)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn record_reading_progress(
    req: RecordReadingProgressRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<SubmitFeedbackResult, String> {
    apply_pool_feedback(
        state.inner(),
        req.item_id,
        PoolFeedbackEvent::ReadingProgress {
            dwell_secs: req.dwell_secs,
            scroll_progress: req.scroll_progress,
            estimated_read_secs: req.estimated_read_secs,
            window_focused: req.window_focused,
            page_visible: req.page_visible,
        },
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn submit_feedback(
    req: SubmitFeedbackRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<SubmitFeedbackResult, String> {
    let note = req.note;
    let event = match req.action {
        FeedbackActionDto::Like => PoolFeedbackEvent::Like { note },
        FeedbackActionDto::Dislike => PoolFeedbackEvent::Dislike { note },
        FeedbackActionDto::NotInterested => PoolFeedbackEvent::NotInterested { note },
        FeedbackActionDto::Disagree => PoolFeedbackEvent::Disagree { note },
        FeedbackActionDto::ClearVote => PoolFeedbackEvent::ClearVote,
        FeedbackActionDto::Bookmark => PoolFeedbackEvent::Bookmark,
        FeedbackActionDto::Unbookmark => PoolFeedbackEvent::Unbookmark,
        FeedbackActionDto::Click => PoolFeedbackEvent::Click,
    };
    let result = apply_pool_feedback(state.inner(), req.item_id, event).await?;
    let _ = app.emit_to(
        crate::widget::WIDGET_WINDOW_LABEL,
        "gui_feed_read_state",
        GuiFeedReadStateEvent {
            item_id: result.item_id.clone(),
            read_state: result.read_state,
        },
    );
    Ok(result)
}

fn block_rule_kind_to_core(kind: BlockRuleKindDto) -> BlockRuleKind {
    match kind {
        BlockRuleKindDto::Source => BlockRuleKind::Source,
        BlockRuleKindDto::Topic => BlockRuleKind::Topic,
    }
}

fn block_rule_row_to_dto(row: BlockRuleRow) -> BlockRuleDto {
    let kind = if row.kind.eq_ignore_ascii_case("topic") {
        BlockRuleKindDto::Topic
    } else {
        BlockRuleKindDto::Source
    };
    BlockRuleDto {
        id: row.id,
        kind,
        value: row.value,
        label: row.label,
        created_at: row.created_at,
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_block_rules(
    kind: Option<BlockRuleKindDto>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<BlockRuleDto>, String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        ideadig_core::FeedPoolAndFeedback::list_block_rules(
            &db,
            kind.map(block_rule_kind_to_core),
        )
        .map(|rows| rows.into_iter().map(block_rule_row_to_dto).collect())
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn add_block_rule(
    req: AddBlockRuleRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<BlockRuleDto, String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        ideadig_core::FeedPoolAndFeedback::add_block_rule(
            &db,
            block_rule_kind_to_core(req.kind),
            &req.value,
            req.label.as_deref(),
        )
        .map(block_rule_row_to_dto)
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn remove_block_rule(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        ideadig_core::FeedPoolAndFeedback::remove_block_rule(&db, &id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub async fn hydrate_feed_item(
    state: &Arc<AppState>,
    req: HydrateItemRequest,
) -> Result<HydrateItemResult, String> {
    let db = state.db();
    let item = db
        .get_feed_item(&req.item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Feed item '{}' not found", req.item_id))?;

    let full_text = if req.parse_arxiv_pdf.unwrap_or(false)
        && item.canonical_url.contains("arxiv.org")
    {
        fetch_and_parse_arxiv_pdf(&state.paths().cache_dir(), &item.canonical_url).await?
    } else {
        state
            .social()
            .hydrate_full_text(&item.canonical_url, &item.platform)
            .await
            .map_err(|e| e.to_string())?
    };

    let (translated_title, translated_text) = if !full_text.trim().is_empty() {
        db.update_feed_item_full_text(&item.id, &full_text)
            .map_err(|e| e.to_string())?;
        let maybe_kind = is_translatable_source(&item.platform, &item.canonical_url).or_else(|| {
            item.platform
                .eq_ignore_ascii_case("rss")
                .then_some(TranslatableKind::General)
        });
        if let Some(kind) = maybe_kind
            && needs_zh_translation(&item.title, &full_text)
        {
            let translator = state.content_translator().map_err(|e| e.to_string())?;
            match translator.translate_item(kind, &item.title, &full_text).await {
                Ok(tr) => match db.update_feed_item_translation(
                    &item.id,
                    &full_text,
                    tr.translated_title.as_deref(),
                    &tr.translated_text,
                ) {
                    Ok(true) => (tr.translated_title, Some(tr.translated_text)),
                    Ok(false) => {
                        warn!(
                            item_id = %item.id,
                            "discarded stale post-hydrate translation because raw_text changed concurrently"
                        );
                        (item.translated_title, None)
                    }
                    Err(err) => {
                        warn!(item_id = %item.id, "failed to persist translation after hydrate: {err}");
                        (item.translated_title, None)
                    }
                },
                Err(err) => {
                    warn!(item_id = %item.id, "auto-translation after hydrate failed: {err}");
                    (
                        item.translated_title,
                        if full_text == item.raw_text {
                            item.translated_text
                        } else {
                            None
                        },
                    )
                }
            }
        } else if full_text == item.raw_text {
            (item.translated_title, item.translated_text)
        } else {
            (item.translated_title, None)
        }
    } else {
        (item.translated_title, item.translated_text)
    };

    let final_text = if full_text.trim().is_empty() {
        item.raw_text
    } else {
        full_text
    };
    let char_count = final_text.chars().count() as u32;
    let can_translate = can_offer_item_translation(
        &item.platform,
        &item.canonical_url,
        &item.title,
        &final_text,
        true,
    );

    Ok(HydrateItemResult {
        item_id: item.id,
        full_text: final_text,
        full_text_fetched: true,
        char_count,
        translated_title,
        translated_text,
        can_translate,
    })
}

// 6. hydrate_item
#[tauri::command(rename_all = "snake_case")]
pub async fn hydrate_item(
    req: HydrateItemRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<HydrateItemResult, String> {
    hydrate_feed_item(state.inner(), req).await
}

// 7. load_comments
#[tauri::command(rename_all = "snake_case")]
pub async fn load_comments(
    req: LoadCommentsRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<FeedComment>, String> {
    let item = state
        .db()
        .get_feed_item(&req.item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Feed item '{}' not found", req.item_id))?;

    let limit = req.limit.unwrap_or(20).clamp(1, 100) as usize;
    let comments = state
        .social()
        .fetch_comments(&item.canonical_url, &item.platform, limit)
        .await
        .map_err(|e| e.to_string())?;

    Ok(comments
        .into_iter()
        .enumerate()
        .map(|(idx, c)| FeedComment {
            id: c.id.unwrap_or_else(|| format!("c-{}", idx + 1)),
            author: c.author.unwrap_or_else(|| "匿名用户".to_owned()),
            body: c.content,
            score: c.likes.map(|n| n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32),
            created_at: c.published_at,
        })
        .collect())
}

pub async fn query_bookmark_tree(
    state: &Arc<AppState>,
    req: BookmarkTreeRequest,
) -> Result<Vec<BookmarkTreeEntryDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let rows = state
            .db()
            .list_bookmark_tree(req.query.as_deref())
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| BookmarkTreeEntryDto {
                id: row.id,
                platform: row.platform,
                title: row.title,
                translated_title: row.translated_title,
                author: row.author,
                published_at: row.published_at,
                fetched_at: row.fetched_at,
                read_state: parse_read_state(&row.read_state),
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 47. list_bookmark_tree
#[tauri::command(rename_all = "snake_case")]
pub async fn list_bookmark_tree(
    req: BookmarkTreeRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<BookmarkTreeEntryDto>, String> {
    query_bookmark_tree(state.inner(), req).await
}

pub async fn load_feed_item_detail(
    state: &Arc<AppState>,
    req: GetFeedItemDetailRequest,
) -> Result<FeedItemDto, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let db = state.db();
        let row = db
            .get_article(&req.item_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "未找到对应条目".to_owned())?;
        let bookmarked_in_app = db
            .get_feedback_item_state(&row.id)
            .map_err(|e| e.to_string())?
            .is_some_and(|s| s.bookmarked_in_app);
        let primary_id = row.cluster_primary_id.as_deref().unwrap_or(row.id.as_str());
        let related_rows = db
            .list_cluster_related_articles(primary_id)
            .unwrap_or_default();
        let need_rss_titles = row.platform.eq_ignore_ascii_case("rss")
            || related_rows
                .iter()
                .any(|r| r.platform.eq_ignore_ascii_case("rss"));
        let rss_source_titles = if need_rss_titles {
            build_rss_source_title_map(&db)
        } else {
            HashMap::new()
        };
        let cluster_related = build_cluster_related_dtos(&related_rows, &row.id, &rss_source_titles);
        Ok(map_article_to_dto(
            row,
            bookmarked_in_app,
            cluster_related,
            &rss_source_titles,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_feed_item_detail(
    req: GetFeedItemDetailRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<FeedItemDto, String> {
    load_feed_item_detail(state.inner(), req).await
}

pub fn resolve_item_filter_log(
    state: &Arc<AppState>,
    req: GetItemFilterLogRequest,
) -> Result<ItemFilterLogResponse, String> {
    let mut canonical_url = req
        .canonical_url
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut platform = req
        .platform
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let mut is_bookmark = req.is_bookmark.unwrap_or(false);
    let mut feed_date = req
        .feed_date
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut item_title: Option<String> = None;

    if let Some(item_id) = req
        .item_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(row) = state.db().get_feed_item(item_id).map_err(|e| e.to_string())?
    {
        let row_url = row.canonical_url.trim();
        if !row_url.is_empty() {
            canonical_url = Some(row_url.to_owned());
        }
        platform = row.platform;
        is_bookmark = row.is_bookmark;
        feed_date = row
            .feed_date
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or(feed_date);
        if !row.title.is_empty() {
            item_title = Some(row.title);
        }
    }

    let Some(url) = canonical_url else {
        return Ok(ItemFilterLogResponse {
            found: false,
            log_file_path: None,
            item_title,
            canonical_url: None,
            runs: Vec::new(),
        });
    };

    let loaded = ideadig_core::load_item_filter_log(
        &state.paths(),
        &url,
        &platform,
        is_bookmark,
        feed_date.as_deref(),
    );
    Ok(ItemFilterLogResponse {
        found: loaded.found,
        log_file_path: loaded.log_file_path,
        item_title: loaded.item_title.or(item_title),
        canonical_url: loaded.canonical_url,
        runs: loaded
            .runs
            .into_iter()
            .map(|run| ResolvedFilterRunDto {
                run_id: run.run_id,
                track: run.track,
                started_at: run.started_at,
                feed_date: run.feed_date,
                item_id: run.item_id,
                final_outcome: run.final_outcome,
                final_reason: run.final_reason,
                final_profile_id: run.final_profile_id,
                final_rank_score: run.final_rank_score,
                log_file_path: run.log_file_path,
                steps: run
                    .steps
                    .into_iter()
                    .map(|step| ResolvedFilterStepDto {
                        stage: step.stage,
                        stage_label: step.stage_label,
                        outcome: step.outcome,
                        algorithm: step.algorithm,
                        model: step.model,
                        scores: step
                            .scores
                            .into_iter()
                            .map(|s| FilterScoreEntryDto {
                                key: s.key,
                                label: s.label,
                                value: s.value,
                            })
                            .collect(),
                        reason: step.reason,
                        prompt_system: step.prompt_system,
                        prompt_user: step.prompt_user,
                        raw_output: step.raw_output,
                        batch_ref: step.batch_ref,
                        retried: step.retried,
                        batch_error: step.batch_error,
                        duration_ms: step.duration_ms,
                        recorded_at: step.recorded_at,
                    })
                    .collect(),
            })
            .collect(),
    })
}

// 63. get_item_filter_log
#[tauri::command(rename_all = "snake_case")]
pub async fn get_item_filter_log(
    req: GetItemFilterLogRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ItemFilterLogResponse, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || resolve_item_filter_log(&state, req))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn clear_rss_feed(
    state: &Arc<AppState>,
) -> Result<ClearFetchedFeedResult, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let rss_st = state
            .sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if state.task_coordinator().is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再清除抓取".to_owned());
        }
        if rss_st.syncing {
            return Err("RSS 采集正在进行中，请等待完成后再清除 RSS 抓取".to_owned());
        }
        state.task_coordinator().evict_translation_source(ideadig_core::TranslationSource::Rss);
        let res = state
            .db()
            .clear_fetched_rss_items()
            .map_err(|e| e.to_string())?;
        let rss_dir = state.paths().rss_dir();
        if rss_dir.exists() {
            let _ = fs::remove_dir_all(&rss_dir);
        }
        let _ = fs::create_dir_all(&rss_dir);
        ideadig_core::clear_track_filter_logs(&state.paths(), ideadig_core::FilterTrack::Rss);
        drop(rss_st);
        if let Some(app) = state.app_handle() {
            let _ = app.emit("rss_feed_cleared", ());
        }
        Ok(ClearFetchedFeedResult {
            deleted_items: res.deleted_items as u32,
            reset_rss_sources: res.reset_rss_sources as u32,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 49. clear_fetched_feed
#[tauri::command(rename_all = "snake_case")]
pub async fn clear_fetched_feed(
    state: State<'_, Arc<AppState>>,
) -> Result<ClearFetchedFeedResult, String> {
    clear_rss_feed(state.inner()).await
}

pub async fn clear_active_search_feed(
    state: &Arc<AppState>,
) -> Result<ClearFetchedActiveSearchResult, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let search_st = state
            .active_search_status
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if state.task_coordinator().is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再清除主动搜索内容".to_owned());
        }
        if search_st.syncing {
            return Err("6 平台主动搜索正在进行中，请等待完成后再清除主动搜索内容".to_owned());
        }
        state.task_coordinator().evict_translation_source(ideadig_core::TranslationSource::ActiveSearch);
        let deleted = state
            .db()
            .clear_fetched_active_search_items()
            .map_err(|e| e.to_string())?;
        ideadig_core::clear_track_filter_logs(
            &state.paths(),
            ideadig_core::FilterTrack::ActiveSearch,
        );
        drop(search_st);
        if let Some(app) = state.app_handle() {
            let _ = app.emit("rss_feed_cleared", ());
        }
        Ok(ClearFetchedActiveSearchResult {
            deleted_items: deleted as u32,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 52. clear_fetched_active_search
#[tauri::command(rename_all = "snake_case")]
pub async fn clear_fetched_active_search(
    state: State<'_, Arc<AppState>>,
) -> Result<ClearFetchedActiveSearchResult, String> {
    clear_active_search_feed(state.inner()).await
}

pub async fn query_rss_directory_tree(
    state: &Arc<AppState>,
    req: RssDirectoryRequest,
) -> Result<Vec<RssDirectoryEntryDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let date = req.date.trim();
        let rows = state
            .db()
            .list_rss_directory(date, req.query.as_deref())
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| RssDirectoryEntryDto {
                id: row.id,
                source_id: row.source_id,
                source_title: row.source_title,
                source_category: row.source_category,
                feed_date: row.feed_date,
                title: row.title,
                translated_title: row.translated_title,
                author: row.author,
                published_at: row.published_at,
                fetched_at: row.fetched_at,
                read_state: parse_read_state(&row.read_state),
                is_recommended: row.is_recommended,
                url: row.url,
                widget_clicked: row.widget_clicked,
                rank_score: row.rank_score,
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 51. list_rss_directory_tree
#[tauri::command(rename_all = "snake_case")]
pub async fn list_rss_directory_tree(
    req: RssDirectoryRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<RssDirectoryEntryDto>, String> {
    query_rss_directory_tree(state.inner(), req).await
}

async fn fetch_and_parse_arxiv_pdf(cache_dir: &Path, url: &str) -> Result<String, String> {
    let pdf_url = if url.contains("/abs/") {
        format!("{}.pdf", url.replace("/abs/", "/pdf/"))
    } else if url.contains("/html/") {
        format!("{}.pdf", url.replace("/html/", "/pdf/"))
    } else if url.ends_with(".pdf") {
        url.to_owned()
    } else {
        format!("{url}.pdf")
    };

    let bytes = reqwest::get(&pdf_url)
        .await
        .map_err(|e| format!("failed to fetch arXiv PDF: {e}"))?
        .error_for_status()
        .map_err(|e| format!("arXiv PDF HTTP error: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("failed to read arXiv PDF bytes: {e}"))?;

    let pdf_dir = cache_dir.join("arxiv-pdf");
    fs::create_dir_all(&pdf_dir).map_err(|e| e.to_string())?;
    let tmp_pdf = pdf_dir.join(format!("{}.pdf", Uuid::new_v4().simple()));
    fs::write(&tmp_pdf, &bytes).map_err(|e| e.to_string())?;

    let parsed = parse_file(&tmp_pdf).map_err(|e| format!("arXiv PDF parse failed: {e}"));
    let _ = fs::remove_file(&tmp_pdf);
    parsed.map(|doc| doc.extracted_text)
}

fn parse_tags_json(raw: Option<&str>) -> Vec<String> {
    let Some(json_str) = raw.filter(|s| !s.trim().is_empty()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(json_str).unwrap_or_default()
}

fn parse_enrichment_json(raw: Option<&str>) -> Option<EnrichmentDto> {
    let json_str = raw.filter(|s| !s.trim().is_empty())?;
    serde_json::from_str::<EnrichmentDto>(json_str).ok()
}

fn parse_methodology_notes(raw: Option<&str>) -> Vec<MethodologyNoteDto> {
    let Some(json_str) = raw.filter(|s| !s.trim().is_empty()) else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(json_str) else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|v| {
            let method = v
                .get("method")
                .or_else(|| v.get("methodology"))
                .or_else(|| v.get("name"))
                .and_then(Value::as_str)?
                .to_owned();
            let insight = v
                .get("insight")
                .or_else(|| v.get("note"))
                .or_else(|| v.get("analysis"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some(MethodologyNoteDto { method, insight })
        })
        .collect()
}

fn parse_read_state(raw: &str) -> ReadState {
    match raw {
        "read" => ReadState::Read,
        "like" | "agreed" => ReadState::Like,
        "dislike" | "useless" => ReadState::Dislike,
        "not_interested" => ReadState::NotInterested,
        "disagree" | "disagreed" => ReadState::Disagree,
        _ => ReadState::Unread,
    }
}
