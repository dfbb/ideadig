//! External bookmark sync into SQLite and batched Wiki seeding during cold start.

use chrono::Utc;
use ideadig_connectors::{
    SocialConnector, derive_non_url_title_from_markdown, is_bare_url_title,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::warn;

use super::{ColdStartService, emit_progress};
use crate::config::{MAX_BOOKMARKS_HARD_CAP, load_settings};
use crate::daily_sync::SyncProgress;
use crate::db::{NewFeedItem, UpsertOutcome};
use crate::dedupe::canonicalize_url;
use crate::error::Result;
use crate::filter_log::{FilterLogSession, FilterScoreEntry, FilterStepRecord, FilterTrack};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BookmarkSyncSummary {
    pub fetched_count: usize,
    pub total_bookmarks: usize,
    pub per_platform_totals: std::collections::BTreeMap<String, usize>,
    pub bridge_connected: bool,
    pub synced_item_ids: Vec<String>,
    pub unauthenticated_platforms: Vec<String>,
    pub errors: Vec<String>,
}

/// Summary returned by [`ColdStartService::reconcile_watched_dirs`].

impl ColdStartService {
    /// Incrementally syncs social bookmarks from the Chrome OpenCLI bridge into SQLite
    /// (`is_bookmark = 1`) without running daily RSS/active-search pipelines.
    pub async fn sync_bookmarks_for_interests(
        &self,
        bookmark_platforms: &[String],
        max_bookmarks_per_platform: usize,
    ) -> Result<BookmarkSyncSummary> {
        self.sync_bookmarks_for_interests_with_progress(
            bookmark_platforms,
            max_bookmarks_per_platform,
            None,
        )
        .await
    }

    /// Same as [`Self::sync_bookmarks_for_interests`], streaming per-platform progress updates.
    pub async fn sync_bookmarks_for_interests_with_progress(
        &self,
        bookmark_platforms: &[String],
        max_bookmarks_per_platform: usize,
        progress: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<BookmarkSyncSummary> {
        self.paths.ensure_dirs()?;
        let mut summary = BookmarkSyncSummary::default();
        let debug_filter_log = load_settings(&self.paths)
            .map(|s| s.debug_recommendation_log)
            .unwrap_or(false);
        let bm_feed_date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let bm_run_id = format!("{}_bookmarks_ingest", Utc::now().format("%Y%m%dT%H%M%SZ"));
        let mut filter_log = FilterLogSession::new(
            &self.paths,
            debug_filter_log,
            &bm_run_id,
            &bm_feed_date,
        );

        if bookmark_platforms.is_empty() {
            summary.per_platform_totals = self.db.count_bookmarks_by_platform()?;
            summary.total_bookmarks = summary.per_platform_totals.values().sum();
            return Ok(summary);
        }

        let Some(social) = &self.social else {
            summary.errors.push("未配置社媒连接器".to_owned());
            emit_progress(&progress, "bookmark_cluster", 0, 1, "未配置社媒连接器，跳过收藏抓取");
            return Ok(summary);
        };

        let total_platforms = bookmark_platforms.len().max(1);
        emit_progress(
            &progress,
            "bookmark_cluster",
            0,
            total_platforms,
            format!(
                "正在检测 Chrome OpenCLI 扩展桥，准备抓取 {} 个平台收藏（{}）…",
                bookmark_platforms.len(),
                bookmark_platforms.join(" / ")
            ),
        );

        let bridge = social
            .wait_for_bridge_connected(std::time::Duration::from_secs(3))
            .await;
        summary.bridge_connected = bridge.connected;
        let mut synced_bookmark_ids: Vec<String> = Vec::new();
        if !bridge.connected {
            let msg = format!(
                "Chrome OpenCLI 扩展桥未连接（127.0.0.1:{}），跳过社媒收藏抓取",
                bridge.port
            );
            warn!("{msg}");
            summary.errors.push(msg.clone());
            emit_progress(&progress, "bookmark_cluster", total_platforms, total_platforms, msg);
        } else {
            let normalize_bm_platform = |p: &str| -> String {
                match p.trim().to_ascii_lowercase().as_str() {
                    "x" => "twitter".to_owned(),
                    other => other.to_owned(),
                }
            };
            let mut auth_targets_owned: Vec<String> = Vec::new();
            for p in bookmark_platforms {
                let norm = normalize_bm_platform(p);
                if !norm.is_empty() && !auth_targets_owned.contains(&norm) {
                    auth_targets_owned.push(norm);
                }
            }
            let auth_targets: Vec<&str> = auth_targets_owned.iter().map(String::as_str).collect();
            let mut unauth_set = std::collections::HashSet::new();
            if !auth_targets.is_empty() {
                match social.auth_status(&auth_targets).await {
                    Ok(rows) => {
                        for row in rows {
                            if row.logged_in == Some(false) {
                                let norm = normalize_bm_platform(&row.site);
                                if unauth_set.insert(norm.clone()) {
                                    summary.unauthenticated_platforms.push(norm.clone());
                                    let msg = format!("{norm} 未登录，跳过收藏抓取");
                                    warn!("{msg}");
                                    summary.errors.push(msg);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        warn!("bookmark auth_status check failed, continuing anyway: {err}");
                    }
                }
            }

            let cap = max_bookmarks_per_platform.clamp(1, MAX_BOOKMARKS_HARD_CAP);
            for (idx, platform) in bookmark_platforms.iter().enumerate() {
                let norm_plat = normalize_bm_platform(platform);
                if unauth_set.contains(&norm_plat) {
                    emit_progress(
                        &progress,
                        "bookmark_cluster",
                        idx + 1,
                        total_platforms,
                        format!("{platform} 未登录，跳过收藏抓取（{}/{total_platforms}）", idx + 1),
                    );
                    continue;
                }
                emit_progress(
                    &progress,
                    "bookmark_cluster",
                    idx,
                    total_platforms,
                    format!(
                        "正在抓取 {platform} 社媒收藏（{}/{}，上限 {cap} 条）…",
                        idx + 1,
                        total_platforms
                    ),
                );
                let seen = self.db.get_seen_external_ids(platform, true)?;
                let seen_urls = self.db.get_seen_bookmark_urls(platform)?;
                match social.sync_bookmarks(platform, cap, &seen).await {
                    Ok(report) => {
                        if let Some(remote_total) = report.remote_total {
                            let _ = self
                                .db
                                .set_bookmark_remote_total(&report.platform, Some(remote_total));
                        }
                        if !report.seen_only_ids.is_empty() {
                            let _ = self
                                .db
                                .record_seen_bookmark_ids(&report.platform, &report.seen_only_ids);
                        }
                        let mut inserted_this = 0usize;
                        for item in report.items.into_iter().rev() {
                            let canonical = canonicalize_url(&item.url);
                            if !canonical.is_empty() && seen_urls.contains(&canonical) {
                                if filter_log.is_enabled() {
                                    filter_log.ensure_item(
                                        &canonical,
                                        FilterTrack::Bookmarks,
                                        &item.title,
                                        &item.platform,
                                        None,
                                    );
                                    let reason =
                                        "收藏 URL 已存在，跳过重复入库（外部收藏默认跳过推荐过滤）"
                                            .to_owned();
                                    filter_log.record_step(
                                        &canonical,
                                        FilterStepRecord {
                                            stage: "bookmark_ingest".to_owned(),
                                            stage_label: "外部收藏入库".to_owned(),
                                            outcome: "skipped".to_owned(),
                                            algorithm: "外部收藏直通入库".to_owned(),
                                            model: None,
                                            scores: vec![FilterScoreEntry::new(
                                                "platform",
                                                "平台",
                                                item.platform.clone(),
                                            )],
                                            reason: reason.clone(),
                                            prompt_system: None,
                                            prompt_user: None,
                                            raw_output: None,
                                            batch_ref: None,
                                            duration_ms: None,
                                            recorded_at: Utc::now().to_rfc3339_opts(
                                                chrono::SecondsFormat::Secs,
                                                true,
                                            ),
                                        },
                                    );
                                    filter_log.set_final(&canonical, "bookmarked", reason, None, None);
                                }
                                let _ = self.db.record_seen_bookmark_ids(
                                    &report.platform,
                                    std::slice::from_ref(&item.external_id),
                                );
                                continue;
                            }
                            let outcome = self.db.upsert_feed_item(&NewFeedItem {
                                external_id: item.external_id.clone(),
                                canonical_url: canonical.clone(),
                                title: item.title.clone(),
                                author: item.author.clone(),
                                platform: item.platform.clone(),
                                published_at: item.published_at.clone(),
                                raw_text: item.content.clone(),
                                full_text_fetched: !item.needs_full_text,
                                is_bookmark: true,
                                ..Default::default()
                            })?;
                            let item_id = outcome.item_id().to_owned();
                            let log_url = if filter_log.is_enabled()
                                && matches!(
                                    outcome,
                                    UpsertOutcome::BookmarkMerged(_)
                                        | UpsertOutcome::DuplicateSkipped(_)
                                ) {
                                self.db
                                    .get_feed_item(&item_id)
                                    .ok()
                                    .flatten()
                                    .map(|r| r.canonical_url)
                                    .filter(|u| !u.trim().is_empty())
                                    .unwrap_or_else(|| canonical.clone())
                            } else {
                                canonical.clone()
                            };
                            if matches!(outcome, UpsertOutcome::DuplicateSkipped(_)) {
                                if filter_log.is_enabled() {
                                    filter_log.ensure_item(
                                        &log_url,
                                        FilterTrack::Bookmarks,
                                        &item.title,
                                        &item.platform,
                                        None,
                                    );
                                    let reason =
                                        "命中已入库重复收藏，跳过重复入库（外部收藏默认跳过推荐过滤）"
                                            .to_owned();
                                    filter_log.set_item_id(&log_url, &item_id);
                                    filter_log.record_step(
                                        &log_url,
                                        FilterStepRecord {
                                            stage: "bookmark_ingest".to_owned(),
                                            stage_label: "外部收藏入库".to_owned(),
                                            outcome: "skipped".to_owned(),
                                            algorithm: "外部收藏直通入库".to_owned(),
                                            model: None,
                                            scores: vec![FilterScoreEntry::new(
                                                "platform",
                                                "平台",
                                                item.platform.clone(),
                                            )],
                                            reason: reason.clone(),
                                            prompt_system: None,
                                            prompt_user: None,
                                            raw_output: None,
                                            batch_ref: None,
                                            duration_ms: None,
                                            recorded_at: Utc::now().to_rfc3339_opts(
                                                chrono::SecondsFormat::Secs,
                                                true,
                                            ),
                                        },
                                    );
                                    filter_log.set_final(&log_url, "bookmarked", reason, None, None);
                                }
                                continue;
                            }
                            if filter_log.is_enabled() {
                                filter_log.ensure_item(
                                    &log_url,
                                    FilterTrack::Bookmarks,
                                    &item.title,
                                    &item.platform,
                                    None,
                                );
                                let reason =
                                    "新收藏已直接入库（外部收藏默认跳过推荐过滤）".to_owned();
                                filter_log.set_item_id(&log_url, &item_id);
                                filter_log.record_step(
                                    &log_url,
                                    FilterStepRecord {
                                        stage: "bookmark_ingest".to_owned(),
                                        stage_label: "外部收藏入库".to_owned(),
                                        outcome: "passed".to_owned(),
                                        algorithm: "外部收藏直通入库".to_owned(),
                                        model: None,
                                        scores: vec![FilterScoreEntry::new(
                                            "platform",
                                            "平台",
                                            item.platform.clone(),
                                        )],
                                        reason: reason.clone(),
                                        prompt_system: None,
                                        prompt_user: None,
                                        raw_output: None,
                                        batch_ref: None,
                                        duration_ms: None,
                                        recorded_at: Utc::now().to_rfc3339_opts(
                                            chrono::SecondsFormat::Secs,
                                            true,
                                        ),
                                    },
                                );
                                filter_log.set_final(&log_url, "bookmarked", reason, None, None);
                            }
                            synced_bookmark_ids.push(item_id);
                            inserted_this += 1;
                            summary.fetched_count += 1;
                        }
                        let platform_counts = self.db.count_bookmarks_by_platform()?;
                        let platform_total = platform_counts
                            .get(&report.platform)
                            .copied()
                            .unwrap_or(0);
                        emit_progress(
                            &progress,
                            "bookmark_cluster",
                            idx + 1,
                            total_platforms,
                            format!(
                                "{platform} 收藏抓取完成：新增 {inserted_this} 条，库中累计 {platform_total} 条（{}/{}）",
                                idx + 1,
                                total_platforms
                            ),
                        );
                    }
                    Err(err) => {
                        let msg = format!("{platform} 收藏同步跳过：{err}");
                        warn!("{msg}");
                        summary.errors.push(msg.clone());
                        emit_progress(
                            &progress,
                            "bookmark_cluster",
                            idx + 1,
                            total_platforms,
                            msg,
                        );
                        if SocialConnector::is_bridge_unavailable_error(&err) {
                            break;
                        }
                    }
                }
            }

            // Hydrate truncated new bookmarks before P19 translation and Wiki ingestion.
            for id in &synced_bookmark_ids {
                if let Ok(Some(row)) = self.db.get_feed_item(id)
                    && !row.full_text_fetched
                    && !row.canonical_url.trim().is_empty()
                {
                    match social
                        .hydrate_full_text(&row.canonical_url, &row.platform)
                        .await
                    {
                        Ok(full_text) if !full_text.trim().is_empty() => {
                            let persist_res = if is_bare_url_title(&row.title)
                                && let Some(resolved_title) =
                                    derive_non_url_title_from_markdown(&full_text)
                            {
                                self.db.update_feed_item_title_and_full_text(
                                    &row.id,
                                    &resolved_title,
                                    &full_text,
                                )
                            } else {
                                self.db.update_feed_item_full_text(&row.id, &full_text)
                            };
                            if let Err(err) = persist_res {
                                warn!(id = %row.id, "failed to persist hydrated bookmark text: {err}");
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            warn!(
                                id = %row.id,
                                platform = %row.platform,
                                "failed to hydrate truncated bookmark full text: {err}"
                            );
                        }
                    }
                }
            }
        }

        filter_log.flush();
        summary.synced_item_ids = synced_bookmark_ids;
        summary.per_platform_totals = self.db.count_bookmarks_by_platform()?;
        summary.total_bookmarks = summary.per_platform_totals.values().sum();
        Ok(summary)
    }
}
