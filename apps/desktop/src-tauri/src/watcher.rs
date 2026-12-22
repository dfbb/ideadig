//! 2-second debounced filesystem watcher (`notify`) for configured personal corpus directories.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ideadig_core::{AppPaths, ColdStartService, CorpusDocRow, Database, LlmClient};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher, recommended_watcher};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

const DEBOUNCE_WINDOW: Duration = Duration::from_secs(2);

/// Handle keeping a `notify` directory watcher and its 2-second debounce loop alive.
/// Dropping or calling [`CorpusWatcherHandle::stop`] cleanly shuts down the watcher.
pub struct CorpusWatcherHandle {
    _watcher: Option<RecommendedWatcher>,
    cancel_tx: watch::Sender<bool>,
}

impl CorpusWatcherHandle {
    pub fn stop(&self) {
        let _ = self.cancel_tx.send(true);
    }
}

impl Drop for CorpusWatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts watching `watched_dirs` recursively and triggers `ColdStartService::reconcile_watched_dirs`
/// after a 2-second quiet window following any filesystem change.
///
/// When `on_docs_ingested` is provided and newly added or modified documents are reconciled,
/// the callback is invoked with the newly ingested document rows so the app can incrementally
/// enqueue them into `WikiUpdater` (or trigger icebreaker when interests are not ready yet).
pub fn start_corpus_watcher(
    paths: AppPaths,
    db: Arc<Database>,
    watched_dirs: Vec<PathBuf>,
    on_docs_ingested: Option<Arc<dyn Fn(Vec<CorpusDocRow>) + Send + Sync>>,
) -> CorpusWatcherHandle {
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let existing_dirs: Vec<PathBuf> = watched_dirs
        .into_iter()
        .filter(|dir| dir.is_dir())
        .collect();

    if existing_dirs.is_empty() {
        return CorpusWatcherHandle {
            _watcher: None,
            cancel_tx,
        };
    }

    let (fs_tx, mut fs_rx) = mpsc::channel::<()>(64);
    let watcher_res = recommended_watcher(move |res: notify::Result<Event>| match res {
        Ok(event) => {
            if matches!(
                event.kind,
                notify::EventKind::Create(_)
                    | notify::EventKind::Modify(_)
                    | notify::EventKind::Remove(_)
            ) {
                let _ = fs_tx.try_send(());
            }
        }
        Err(err) => {
            warn!("corpus watcher error: {err}");
        }
    });

    let mut watcher = match watcher_res {
        Ok(w) => w,
        Err(err) => {
            warn!("failed to create corpus filesystem watcher: {err}");
            return CorpusWatcherHandle {
                _watcher: None,
                cancel_tx,
            };
        }
    };

    for dir in &existing_dirs {
        if let Err(err) = watcher.watch(dir, RecursiveMode::Recursive) {
            warn!(dir = %dir.display(), "failed to watch corpus dir: {err}");
        } else {
            info!(dir = %dir.display(), "watching personal corpus directory");
        }
    }

    tokio::spawn(async move {
        let mut dirty = false;
        let sleep = tokio::time::sleep(DEBOUNCE_WINDOW);
        tokio::pin!(sleep);

        loop {
            tokio::select! {
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        break;
                    }
                }
                ev = fs_rx.recv() => {
                    match ev {
                        Some(()) => {
                            dirty = true;
                            sleep.as_mut().reset(tokio::time::Instant::now() + DEBOUNCE_WINDOW);
                        }
                        None => break,
                    }
                }
                () = &mut sleep, if dirty => {
                    dirty = false;
                    let reconcile_paths = paths.clone();
                    let reconcile_db = Arc::clone(&db);
                    let dirs = existing_dirs.clone();

                    let res = tokio::task::spawn_blocking(move || {
                        let dummy_llm = LlmClient::new("", "", "")?;
                        let svc = ColdStartService::new(
                            reconcile_paths,
                            reconcile_db,
                            dummy_llm,
                            None,
                            None,
                        );
                        svc.reconcile_watched_dirs(&dirs)
                    })
                    .await;

                    match res {
                        Ok(Ok(report)) => {
                            if report.newly_ingested > 0 || report.marked_missing > 0 {
                                info!(
                                    newly_ingested = report.newly_ingested,
                                    marked_missing = report.marked_missing,
                                    "corpus watcher reconciled watched directories"
                                );
                            }
                            if !report.newly_ingested_docs.is_empty()
                                && let Some(ref cb) = on_docs_ingested
                            {
                                cb(report.newly_ingested_docs);
                            }
                        }
                        Ok(Err(err)) => {
                            warn!("corpus watcher reconciliation failed: {err}");
                        }
                        Err(err) => {
                            warn!("corpus watcher reconcile task panicked: {err}");
                        }
                    }
                }
            }
        }
    });

    CorpusWatcherHandle {
        _watcher: Some(watcher),
        cancel_tx,
    }
}
