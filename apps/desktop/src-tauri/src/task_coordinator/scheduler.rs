//! Periodic orchestrator scheduler, icebreaker trigger, and Chrome bridge alert state.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use ideadig_core::{
    ORCHESTRATOR_TICK_INTERVAL, OrchestratorSnapshot, SLEEP_WAKE_JUMP_THRESHOLD,
    STARTUP_WAKE_QUIET_DELAY, Settings, SyncTrigger, evaluate_orchestrator_tick, load_settings,
};
use tokio::sync::watch;
use tracing::{info, warn};

use super::{ChromeAlertState, InterestGenTrigger, TaskCoordinator, TranslationTrigger};
use crate::host_event::HostEventMessage;

impl TaskCoordinator {
    pub fn chrome_alert_snapshot(&self) -> ChromeAlertState {
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn mark_chrome_bridge_connected(&self) {
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_disconnect_dialog = false;
    }

    pub fn clear_pending_disconnect_dialog(&self) {
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_disconnect_dialog = false;
    }

    pub fn set_chrome_unauthenticated_platforms_for_scope(
        &self,
        scope: &[String],
        unauth: &[String],
        notify_skip: bool,
    ) {
        let scope_norm: HashSet<String> = scope
            .iter()
            .map(|p| normalize_social_alert_platform(p))
            .collect();
        let unauth_norm: Vec<String> = unauth
            .iter()
            .map(|p| normalize_social_alert_platform(p))
            .collect();
        let mut st = self
            .chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        st.unauthenticated_platforms
            .retain(|p| !scope_norm.contains(&normalize_social_alert_platform(p)));
        for p in &unauth_norm {
            if !st.unauthenticated_platforms.contains(p) {
                st.unauthenticated_platforms.push(p.clone());
            }
        }
        drop(st);
        if notify_skip && !unauth_norm.is_empty() {
            let locale = crate::i18n::active_locale();
            let platforms = unauth_norm.join(" / ");
            self.host_event.emit(HostEventMessage::AnomalyNotification {
                dedup_key: "chrome_or_auth_skip".to_owned(),
                title: crate::i18n::tr(locale, "shell.anomaly.socialAuthExpired.title"),
                body: crate::i18n::tr_args(
                    locale,
                    "shell.anomaly.socialAuthExpired.body",
                    &[("platforms", &platforms)],
                ),
            });
        }
    }

    pub fn record_chrome_bridge_offline_skip(&self, source_label: &str) {
        let locale = crate::i18n::active_locale();
        self.host_event.emit(HostEventMessage::AnomalyNotification {
            dedup_key: "chrome_or_auth_skip".to_owned(),
            title: crate::i18n::tr(locale, "shell.anomaly.chromeOffline.title"),
            body: crate::i18n::tr_args(
                locale,
                "shell.anomaly.chromeOffline.body",
                &[("source", source_label)],
            ),
        });
        let today = Local::now().format("%Y-%m-%d").to_string();
        let should_prompt = self
            .chrome_disconnect_gate
            .as_ref()
            .map(|gate| gate(&today))
            .unwrap_or(true);
        if !should_prompt {
            return;
        }
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_disconnect_dialog = true;
        self.host_event.emit(HostEventMessage::ChromeDisconnectPrompt);
    }


    pub async fn build_orchestrator_snapshot(
        &self,
        now: DateTime<Utc>,
        bridge_connected_override: Option<bool>,
        probe_bridge_if_offline_candidate: bool,
    ) -> Result<(OrchestratorSnapshot, Settings), String> {
        let paths = self.paths();
        let db = self.db();
        let settings = load_settings(&paths).map_err(|e| e.to_string())?;
        let interests_ready = self.has_interests_ready();
        let main_llm_usable = self.main_llm_usable();
        let interest_inputs_dirty = db.is_interest_inputs_dirty().unwrap_or(true);
        let has_resumable = self
            .cold_start_service()
            .find_best_resumable_job_id()
            .ok()
            .flatten()
            .is_some();
        let has_local_input = has_resumable
            || has_supported_corpus_doc(&settings.corpus_dirs)
            || db
                .list_corpus_docs(Some("active"))
                .map(|docs| !docs.is_empty())
                .unwrap_or(false)
            || db
                .count_bookmarks_by_platform()
                .map(|m| m.values().sum::<usize>() > 0)
                .unwrap_or(false);
        let has_bookmark_platforms = !settings.enabled_bookmark_platforms.is_empty();
        let has_active_search_platforms = !settings.enabled_search_platforms.is_empty();

        let can_icebreak = if has_local_input {
            true
        } else if !has_bookmark_platforms {
            false
        } else if let Some(connected) = bridge_connected_override {
            connected
        } else if probe_bridge_if_offline_candidate && !interests_ready && interest_inputs_dirty {
            let bridge = self.social().bridge_status().await;
            let connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
            if connected {
                self.mark_chrome_bridge_connected();
            } else {
                let src = crate::i18n::tr(
                    crate::i18n::active_locale(),
                    "shell.anomaly.chromeOffline.source.initialIcebreakLocal",
                );
                self.record_chrome_bridge_offline_skip(&src);
            }
            connected
        } else {
            false
        };

        let snapshot = OrchestratorSnapshot {
            now,
            in_quiet_window: now < self.quiet_until_utc(),
            storage_migrating: self.is_storage_migration_running(),
            main_llm_usable,
            interests_ready,
            can_icebreak,
            has_bookmark_platforms,
            has_active_search_platforms,
            interest_gen_running: self.is_interest_gen_running(),
            rss_running: self.is_rss_sync_running(),
            active_search_running: self.is_active_search_running(),
            bookmark_running: self.is_bookmark_sync_running(),
            interest_inputs_dirty,
            rss_interval_mins: settings.rss_interval_mins,
            bookmark_interval_mins: settings.bookmark_interval_mins,
            active_search_schedule_mins: settings.active_search_schedule_mins,
            last_rss_at: db.latest_track_run_timestamp("daily_sync").ok().flatten(),
            last_bookmark_at: db
                .latest_track_run_timestamp("bookmark_sync")
                .ok()
                .flatten(),
            last_active_search_at: db
                .latest_track_run_timestamp("active_search")
                .ok()
                .flatten(),
            last_cold_start_at: db.latest_track_run_timestamp("cold_start").ok().flatten(),
        };
        Ok((snapshot, settings))
    }

    pub async fn try_trigger_immediate_icebreaker_if_needed(self: &Arc<Self>, reason: &str) {
        if self.is_storage_migration_running()
            || self.has_interests_ready()
            || self.is_interest_gen_running()
            || !self.main_llm_usable()
        {
            return;
        }
        let Ok((snapshot, settings)) = self
            .build_orchestrator_snapshot(Utc::now(), None, true)
            .await
        else {
            return;
        };
        if !snapshot.can_icebreak {
            return;
        }
        let has_bookmarks = !settings.enabled_bookmark_platforms.is_empty();
        self.enqueue_interest_generation_if_idle(InterestGenTrigger {
            reason: reason.to_owned(),
            corpus_dirs: settings.corpus_dirs,
            include_bookmarks: has_bookmarks,
            bookmark_platforms: if has_bookmarks {
                settings.enabled_bookmark_platforms
            } else {
                Vec::new()
            },
            max_bookmarks_per_platform: settings.max_bookmarks_per_platform,
            resume_incomplete: true,
            auto_chain_collection: true,
            skip_wiki_seed: false,
        });
    }

    pub fn restart_scheduler(self: &Arc<Self>) {
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut guard = self
                .orchestrator_cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some((old_tx, old_flag)) = guard.replace((cancel_tx, Arc::clone(&cancel_flag))) {
                old_flag.store(true, Ordering::SeqCst);
                let _ = old_tx.send(true);
            }
        }

        let coord = Arc::clone(self);
        tokio::spawn(async move {
            let mut prev_tick = Utc::now();
            let mut interval = tokio::time::interval(ORCHESTRATOR_TICK_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let now = Utc::now();
                        if now.signed_duration_since(prev_tick) > SLEEP_WAKE_JUMP_THRESHOLD {
                            let new_quiet = now
                                + ChronoDuration::seconds(
                                    STARTUP_WAKE_QUIET_DELAY.as_secs() as i64,
                                );
                            coord.set_quiet_until_utc(new_quiet);
                            info!(
                                quiet_until = %new_quiet,
                                "sleep/wake wall-clock jump detected; delaying orchestrator for 5 minutes"
                            );
                        }
                        prev_tick = now;

                        if now < coord.quiet_until_utc() || coord.is_storage_migration_running() {
                            continue;
                        }

                        let Ok((snapshot, settings)) = coord
                            .build_orchestrator_snapshot(now, None, true)
                            .await
                        else {
                            continue;
                        };
                        if *cancel_rx.borrow() {
                            break;
                        }
                        let actions = evaluate_orchestrator_tick(&snapshot);

                        if actions.start_icebreaker {
                            let has_bookmarks = !settings.enabled_bookmark_platforms.is_empty();
                            coord.enqueue_interest_generation_if_idle(InterestGenTrigger {
                                reason: "首次配置自动破冰".to_owned(),
                                corpus_dirs: settings.corpus_dirs.clone(),
                                include_bookmarks: has_bookmarks,
                                bookmark_platforms: if has_bookmarks {
                                    settings.enabled_bookmark_platforms.clone()
                                } else {
                                    Vec::new()
                                },
                                max_bookmarks_per_platform: settings.max_bookmarks_per_platform,
                                resume_incomplete: true,
                                auto_chain_collection: true,
                                skip_wiki_seed: false,
                            });
                        }
                        if actions.start_bookmark_sync
                            && let Err(err) = coord.start_bookmark_sync_background(SyncTrigger::Scheduled, false)
                        {
                            warn!("orchestrator skipped bookmark sync: {err}");
                        }
                        if actions.start_interest_rebuild_7d {
                            coord.enqueue_interest_generation_if_idle(InterestGenTrigger {
                                reason: "7 天增量关注点重算".to_owned(),
                                corpus_dirs: settings.corpus_dirs.clone(),
                                include_bookmarks: false,
                                bookmark_platforms: Vec::new(),
                                max_bookmarks_per_platform: settings.max_bookmarks_per_platform,
                                resume_incomplete: false,
                                auto_chain_collection: false,
                                skip_wiki_seed: true,
                            });
                        }
                        if actions.start_rss_sync
                            && let Err(err) = coord.start_rss_sync_background(SyncTrigger::Scheduled, false)
                        {
                            warn!("orchestrator skipped RSS sync: {err}");
                        }
                        if actions.start_active_search
                            && let Err(err) = coord.start_active_search_background(SyncTrigger::Scheduled, None)
                        {
                            warn!("orchestrator skipped active search: {err}");
                        }
                        let coord_tq = Arc::clone(&coord);
                        let tick_cancel = Arc::clone(&cancel_flag);
                        tokio::spawn(async move {
                            let _ = coord_tq
                                .submit_translation_inner(
                                    TranslationTrigger::SchedulerTick,
                                    Some(tick_cancel),
                                )
                                .await;
                        });
                    }
                }
            }
        });
    }

    pub fn stop_scheduler_loop_only(&self) {
        if let Some((tx, flag)) = self
            .orchestrator_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            flag.store(true, Ordering::SeqCst);
            let _ = tx.send(true);
        }
    }

    pub fn stop_scheduler(&self) {
        self.stop_scheduler_loop_only();
        self.cancel_translation_queue();
    }

}

fn dir_contains_supported_doc(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            if dir_contains_supported_doc(&path) {
                return true;
            }
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(
            ext.as_str(),
            "md" | "markdown" | "txt" | "pdf" | "docx" | "html" | "htm"
        ) {
            return true;
        }
    }
    false
}

fn has_supported_corpus_doc(dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|d| dir_contains_supported_doc(d))
}


fn normalize_social_alert_platform(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "x" {
        "twitter".to_owned()
    } else {
        lower
    }
}

