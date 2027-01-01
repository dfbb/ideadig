//! Host event port seam (`HostEvent`) decoupling background orchestration from Tauri windows.
//!
//! Production callers inject [`TauriHostEventAdapter`] (forwarding events to `AppHandle` and
//! deduplicated native OS anomaly notifications via [`crate::notify_os`]). Headless tests inject
//! [`MemoryHostEventAdapter`] to assert exact event ordering without spawning a desktop window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use crate::commands::{
    ContentTranslationEvent, GuiFeedReadStateEvent, InterestGenerationEvent,
    InterestGenerationEventKind, JobErrorEvent, JobKind, PiApprovalRequestEvent, PiChatEvent,
    StudioEvent, SyncProgressEvent, UiPrefsDto, WidgetOpenItemEvent, WikiEvolvedEvent,
};
use crate::notify_os;

/// Collection track identifier for progress events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTrack {
    Rss,
    ActiveSearch,
    Bookmarks,
}

impl SyncTrack {
    pub fn tauri_event_name(self) -> &'static str {
        match self {
            Self::Rss => "sync_progress",
            Self::ActiveSearch => "active_search_progress",
            Self::Bookmarks => "bookmark_sync_progress",
        }
    }
}

/// Host-agnostic background job kind used in error notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostJobKind {
    ColdStart,
    DailySync,
    ActiveSearch,
    BookmarkSync,
    PersonaEvolve,
}

impl HostJobKind {
    fn to_tauri_job_kind(self) -> JobKind {
        match self {
            Self::ColdStart | Self::PersonaEvolve => JobKind::ColdStart,
            Self::DailySync => JobKind::DailySync,
            Self::ActiveSearch => JobKind::ActiveSearch,
            Self::BookmarkSync => JobKind::BookmarkSync,
        }
    }
}

/// Host-agnostic lifecycle kind for interest generation / cold-start events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterestGenEventKind {
    Started,
    Progress,
    Queued,
    Completed,
    Failed,
    Cancelled,
}

impl From<InterestGenerationEventKind> for InterestGenEventKind {
    fn from(kind: InterestGenerationEventKind) -> Self {
        match kind {
            InterestGenerationEventKind::Started => Self::Started,
            InterestGenerationEventKind::Progress => Self::Progress,
            InterestGenerationEventKind::Queued => Self::Queued,
            InterestGenerationEventKind::Completed => Self::Completed,
            InterestGenerationEventKind::Failed => Self::Failed,
            InterestGenerationEventKind::Cancelled => Self::Cancelled,
        }
    }
}

impl From<InterestGenEventKind> for InterestGenerationEventKind {
    fn from(kind: InterestGenEventKind) -> Self {
        match kind {
            InterestGenEventKind::Started => Self::Started,
            InterestGenEventKind::Progress => Self::Progress,
            InterestGenEventKind::Queued => Self::Queued,
            InterestGenEventKind::Completed => Self::Completed,
            InterestGenEventKind::Failed => Self::Failed,
            InterestGenEventKind::Cancelled => Self::Cancelled,
        }
    }
}

/// Host-agnostic payload for interest generation / cold-start progress events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterestGenerationPayload {
    pub kind: InterestGenEventKind,
    pub stage: String,
    pub detail: String,
    pub completed: u32,
    pub total: u32,
    pub queued_count: u32,
    pub directions_count: u32,
    pub nodes_count: u32,
    pub interests_ready: bool,
    pub error: Option<String>,
}

impl From<InterestGenerationEvent> for InterestGenerationPayload {
    fn from(ev: InterestGenerationEvent) -> Self {
        Self {
            kind: ev.kind.into(),
            stage: ev.stage,
            detail: ev.detail,
            completed: ev.completed,
            total: ev.total,
            queued_count: ev.queued_count,
            directions_count: ev.directions_count,
            nodes_count: ev.nodes_count,
            interests_ready: ev.interests_ready,
            error: ev.error,
        }
    }
}

impl From<InterestGenerationPayload> for InterestGenerationEvent {
    fn from(ev: InterestGenerationPayload) -> Self {
        Self {
            kind: ev.kind.into(),
            stage: ev.stage,
            detail: ev.detail,
            completed: ev.completed,
            total: ev.total,
            queued_count: ev.queued_count,
            directions_count: ev.directions_count,
            nodes_count: ev.nodes_count,
            interests_ready: ev.interests_ready,
            error: ev.error,
        }
    }
}

/// Ordered host events emitted by [`crate::task_coordinator::TaskCoordinator`] and host services.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEventMessage {
    SyncProgress {
        track: SyncTrack,
        job_id: String,
        stage: String,
        detail: String,
        completed: u32,
        total: u32,
    },
    InterestGeneration(InterestGenerationPayload),
    PersonaEvolved {
        version: i64,
        trigger_reason: String,
        effective_n_baseline: u64,
    },
    WikiEvolved {
        commit_oid: String,
        summary: String,
        touched_pages: Vec<String>,
        trigger_kind: String,
    },
    JobError {
        job_id: String,
        job_kind: HostJobKind,
        message: String,
        recoverable: bool,
    },
    ChromeDisconnectPrompt,
    LocalModelHealthChanged,
    FeedTitlesTranslated,
    ContentTranslation(ContentTranslationEvent),
    PiChat(PiChatEvent),
    RssFeedCleared,
    RssSourcesChanged,
    UiPrefsUpdated(UiPrefsDto),
    WidgetItemRead {
        item_id: String,
    },
    GuiFeedReadState(GuiFeedReadStateEvent),
    WidgetOpenFeedItem(WidgetOpenItemEvent),
    PiApprovalRequest(PiApprovalRequestEvent),
    Studio(StudioEvent),
    AnomalyNotification {
        dedup_key: String,
        title: String,
        body: String,
    },
}

/// Explicit port seam for emitting background progress, state updates, and OS anomaly alerts.
pub trait HostEvent: Send + Sync {
    fn emit(&self, event: HostEventMessage);

    /// Returns `true` when an interactive desktop UI is attached and can answer approval prompts.
    /// Headless and test adapters default to `false` so approval gating fails closed in 0ms.
    fn can_prompt_approval(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, Serialize)]
struct PersonaEvolvedPayload {
    version: i64,
    trigger_reason: String,
    effective_n_baseline: u64,
}

#[derive(Debug, Clone, Serialize)]
struct AnomalyNotificationPayload<'a> {
    dedup_key: &'a str,
    title: &'a str,
    body: &'a str,
}

/// Production [`HostEvent`] adapter backed by a lazily attached Tauri `AppHandle` and OS alerts.
#[derive(Clone, Default)]
pub struct TauriHostEventAdapter {
    app_handle: Arc<Mutex<Option<AppHandle>>>,
}

impl TauriHostEventAdapter {
    pub fn new(app_handle: Arc<Mutex<Option<AppHandle>>>) -> Self {
        Self { app_handle }
    }

    pub fn attach_app_handle(&self, handle: AppHandle) {
        let mut guard = self.app_handle.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(handle);
    }

    pub fn app_handle(&self) -> Option<AppHandle> {
        self.app_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn handle_slot(&self) -> Arc<Mutex<Option<AppHandle>>> {
        Arc::clone(&self.app_handle)
    }
}

impl HostEvent for TauriHostEventAdapter {
    fn can_prompt_approval(&self) -> bool {
        self.app_handle().is_some()
    }

    fn emit(&self, event: HostEventMessage) {
        let maybe_app = self.app_handle();
        match event {
            HostEventMessage::SyncProgress {
                track,
                job_id,
                stage,
                detail,
                completed,
                total,
            } => {
                if let Some(app) = maybe_app {
                    let _ = app.emit(
                        track.tauri_event_name(),
                        SyncProgressEvent {
                            job_id,
                            stage,
                            detail,
                            completed,
                            total,
                        },
                    );
                }
            }
            HostEventMessage::InterestGeneration(payload) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit(
                        "interest_generation_event",
                        InterestGenerationEvent::from(payload),
                    );
                }
            }
            HostEventMessage::PersonaEvolved {
                version,
                trigger_reason,
                effective_n_baseline,
            } => {
                if let Some(app) = maybe_app {
                    let _ = app.emit(
                        "persona_evolved",
                        PersonaEvolvedPayload {
                            version,
                            trigger_reason,
                            effective_n_baseline,
                        },
                    );
                }
            }
            HostEventMessage::WikiEvolved {
                commit_oid,
                summary,
                touched_pages,
                trigger_kind,
            } => {
                if let Some(app) = maybe_app {
                    let _ = app.emit(
                        "wiki_evolved",
                        WikiEvolvedEvent {
                            commit_oid,
                            summary,
                            touched_pages,
                            trigger_kind,
                        },
                    );
                }
            }
            HostEventMessage::JobError {
                job_id,
                job_kind,
                message,
                recoverable,
            } => {
                if let Some(app) = maybe_app {
                    let _ = app.emit(
                        "job_error",
                        JobErrorEvent {
                            job_id,
                            job_kind: job_kind.to_tauri_job_kind(),
                            message,
                            recoverable,
                        },
                    );
                }
            }
            HostEventMessage::ChromeDisconnectPrompt => {
                if let Some(app) = maybe_app
                    && let Some(win) = app.get_webview_window("main")
                    && win.is_visible().unwrap_or(false)
                    && !win.is_minimized().unwrap_or(false)
                {
                    let _ = app.emit("chrome_disconnect_prompt", ());
                }
            }
            HostEventMessage::LocalModelHealthChanged => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("local_model_health_changed", ());
                }
            }
            HostEventMessage::FeedTitlesTranslated => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("feed_titles_translated", 1u32);
                }
            }
            HostEventMessage::ContentTranslation(event) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("content_translation_progress", event);
                }
            }
            HostEventMessage::PiChat(event) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("pi_chat_event", event);
                }
            }
            HostEventMessage::RssFeedCleared => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("rss_feed_cleared", ());
                }
            }
            HostEventMessage::RssSourcesChanged => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("rss_sources_changed", ());
                }
            }
            HostEventMessage::UiPrefsUpdated(prefs) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("ui_prefs_updated", prefs);
                }
            }
            HostEventMessage::WidgetItemRead { item_id } => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("widget_item_read", item_id);
                }
            }
            HostEventMessage::GuiFeedReadState(ev) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit_to(
                        crate::widget::WIDGET_WINDOW_LABEL,
                        "gui_feed_read_state",
                        ev,
                    );
                }
            }
            HostEventMessage::WidgetOpenFeedItem(ev) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit_to("main", "widget_open_feed_item", ev);
                }
            }
            HostEventMessage::PiApprovalRequest(ev) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("pi_approval_request", ev);
                }
            }
            HostEventMessage::Studio(ev) => {
                if let Some(app) = maybe_app {
                    let _ = app.emit("studio_event", ev);
                }
            }
            HostEventMessage::AnomalyNotification {
                dedup_key,
                title,
                body,
            } => {
                if notify_os::notify_anomaly(maybe_app.as_ref(), &dedup_key, &title, &body)
                    && let Some(app) = maybe_app
                {
                    let _ = app.emit(
                        "anomaly_notification",
                        AnomalyNotificationPayload {
                            dedup_key: &dedup_key,
                            title: &title,
                            body: &body,
                        },
                    );
                }
            }
        }
    }
}

/// Test [`HostEvent`] adapter recording every emitted event in exact chronological order.
#[derive(Clone, Default)]
pub struct MemoryHostEventAdapter {
    events: Arc<Mutex<Vec<HostEventMessage>>>,
    notify: Arc<Notify>,
    can_prompt_approval: Arc<AtomicBool>,
}

impl MemoryHostEventAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_can_prompt_approval(&self, allowed: bool) {
        self.can_prompt_approval.store(allowed, Ordering::SeqCst);
    }

    pub fn events(&self) -> Vec<HostEventMessage> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn drain(&self) -> Vec<HostEventMessage> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn clear(&self) {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    pub fn notified(&self) -> &Notify {
        &self.notify
    }
}

impl HostEvent for MemoryHostEventAdapter {
    fn can_prompt_approval(&self) -> bool {
        self.can_prompt_approval.load(Ordering::SeqCst)
    }

    fn emit(&self, event: HostEventMessage) {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event);
        self.notify.notify_waiters();
    }
}
