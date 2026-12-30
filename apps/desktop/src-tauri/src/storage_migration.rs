//! Storage directory status reporting, conflict preflight, atomic copy, and live root migration.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ideadig_core::{AppPaths, STORAGE_CONFIG_FILENAME, load_settings, write_file_atomic};
use tracing::warn;

use crate::commands::{
    StorageDirectoriesStatus, StorageSubdirectoryEntry, UpdateStorageDirectoryRequest,
    UpdateStorageDirectoryResult, build_app_status, build_settings_dto, read_ui_appearance,
};
use crate::host_event::HostEventMessage;
use crate::state::{AppState, StudioPptxMeta};

/// Builds a snapshot of the main data root directory and all read-only subdirectories derived from it.
pub fn build_storage_directories_status(
    paths: &AppPaths,
    bootstrap_dir: &Path,
) -> StorageDirectoriesStatus {
    let locale = crate::i18n::active_locale();
    let entry = |name: &str, path: PathBuf| StorageSubdirectoryEntry {
        label: crate::i18n::tr(locale, &format!("shell.storage.subdir.{name}.label")),
        description: crate::i18n::tr(locale, &format!("shell.storage.subdir.{name}.desc")),
        name: name.to_owned(),
        path: path.display().to_string(),
    };
    let subdirectories = vec![
        entry("config", paths.config_dir()),
        entry("db", paths.db_dir()),
        entry("wiki", paths.wiki_dir()),
        entry("cache", paths.cache_dir()),
        entry("media", paths.media_dir()),
        entry("uploads", paths.uploads_dir()),
        entry("exports", paths.exports_dir()),
        entry("sessions", paths.sessions_dir()),
        entry("filter-logs", paths.filter_logs_dir()),
    ];

    StorageDirectoriesStatus {
        bootstrap_config_path: AppPaths::storage_config_path_in(bootstrap_dir)
            .display()
            .to_string(),
        current_path: paths.root.display().to_string(),
        default_path: bootstrap_dir.display().to_string(),
        is_custom: !same_dir_path_normalized(&paths.root, bootstrap_dir),
        requires_restart: true,
        subdirectories,
    }
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_path_for_prefix(path: &Path) -> PathBuf {
    let clean = lexical_normalize_path(path);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = clean.as_path();
    loop {
        if cur.exists() {
            let mut base = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
            let s = base.to_string_lossy();
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                base = PathBuf::from(stripped);
            }
            for seg in tail.into_iter().rev() {
                base.push(seg);
            }
            return base;
        }
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => return clean,
        }
    }
}

fn same_dir_path_normalized(a: &Path, b: &Path) -> bool {
    normalize_path_for_prefix(a) == normalize_path_for_prefix(b)
}

fn is_descendant_path(candidate: &Path, ancestor: &Path) -> bool {
    let norm_cand = normalize_path_for_prefix(candidate);
    let norm_anc = normalize_path_for_prefix(ancestor);
    norm_cand != norm_anc && norm_cand.starts_with(&norm_anc)
}

#[derive(Default)]
struct MigrationCopyManifest {
    created_files: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
    source_files: Vec<PathBuf>,
    source_dirs: Vec<PathBuf>,
    wal_source_dirs: Vec<PathBuf>,
    copied_count: u32,
}

impl MigrationCopyManifest {
    /// Removes only files and directories newly created at the destination during this migration.
    fn rollback_targets(&self) {
        for file in self.created_files.iter().rev() {
            let _ = fs::remove_file(file);
        }
        for dir in self.created_dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }

    /// Cleans up migrated source files & empty source directories ONLY after the new paths have
    /// been live-reloaded and `storage.json` persisted.
    fn cleanup_sources(&self) {
        for src_file in &self.source_files {
            if let Err(err) = fs::remove_file(src_file) {
                warn!(
                    path = %src_file.display(),
                    "migrated source file could not be removed after switch: {err}"
                );
            }
        }
        for wal_dir in &self.wal_source_dirs {
            let _ = fs::remove_file(wal_dir.join("ideadig.db-wal"));
            let _ = fs::remove_file(wal_dir.join("ideadig.db-shm"));
        }
        for src_dir in self.source_dirs.iter().rev() {
            let _ = fs::remove_dir(src_dir);
        }
    }
}

fn ensure_dir_tracked(dir: &Path, manifest: &mut MigrationCopyManifest) -> Result<(), String> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut to_create = Vec::new();
    let mut cur = dir;
    while !cur.exists() {
        to_create.push(cur.to_path_buf());
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => break,
        }
    }
    for next in to_create.into_iter().rev() {
        fs::create_dir(&next)
            .map_err(|e| format!("创建目标目录 {} 失败：{e}", next.display()))?;
        manifest.created_dirs.push(next);
    }
    Ok(())
}

fn preflight_check_dir_conflicts(
    src: &Path,
    dst: &Path,
    skip_sqlite_wal_sidecars: bool,
) -> Result<(), String> {
    if skip_sqlite_wal_sidecars {
        for db_file in ["ideadig.db", "ideadig.db-wal", "ideadig.db-shm"] {
            let candidate = dst.join(db_file);
            if fs::symlink_metadata(&candidate).is_ok() {
                return Err(format!(
                    "目标数据库目录已存在 {}；为避免覆盖已有数据，请选择空目录或选择「仅切换目录（不移动内容）」",
                    candidate.display()
                ));
            }
        }
    }

    if !src.is_dir() {
        return Ok(());
    }

    let entries = fs::read_dir(src)
        .map_err(|e| format!("读取原目录 {} 失败：{e}", src.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| format!("遍历目录项失败：{e}"))?;
        let name = entry.file_name();
        if let Some(name_str) = name.to_str() {
            if name_str == STORAGE_CONFIG_FILENAME {
                continue;
            }
            if skip_sqlite_wal_sidecars
                && (name_str.ends_with("-wal") || name_str.ends_with("-shm"))
            {
                continue;
            }
        }

        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let ft = entry
            .file_type()
            .map_err(|e| format!("读取文件类型 {} 失败：{e}", src_path.display()))?;

        if let Ok(dst_meta) = fs::symlink_metadata(&dst_path) {
            if ft.is_dir() && dst_meta.is_dir() && !dst_meta.file_type().is_symlink() {
                preflight_check_dir_conflicts(&src_path, &dst_path, skip_sqlite_wal_sidecars)?;
            } else {
                return Err(format!(
                    "目标目录已存在同名文件或目录：{}；为避免覆盖已有数据，请选择空目录或选择「仅切换目录（不移动内容）」",
                    dst_path.display()
                ));
            }
        }
    }

    Ok(())
}

fn copy_directory_tracked(
    src: &Path,
    dst: &Path,
    skip_sqlite_wal_sidecars: bool,
    manifest: &mut MigrationCopyManifest,
) -> Result<(), String> {
    if !src.is_dir() {
        return Ok(());
    }
    ensure_dir_tracked(dst, manifest)?;
    if skip_sqlite_wal_sidecars {
        manifest.wal_source_dirs.push(src.to_path_buf());
    }

    let entries = fs::read_dir(src)
        .map_err(|e| format!("读取原目录 {} 失败：{e}", src.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| format!("遍历目录项失败：{e}"))?;
        let name = entry.file_name();
        if let Some(name_str) = name.to_str() {
            if name_str == STORAGE_CONFIG_FILENAME {
                continue;
            }
            if skip_sqlite_wal_sidecars
                && (name_str.ends_with("-wal") || name_str.ends_with("-shm"))
            {
                continue;
            }
        }

        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let ft = entry
            .file_type()
            .map_err(|e| format!("读取文件类型 {} 失败：{e}", src_path.display()))?;

        if ft.is_dir() {
            manifest.source_dirs.push(src_path.clone());
            copy_directory_tracked(&src_path, &dst_path, skip_sqlite_wal_sidecars, manifest)?;
        } else {
            #[cfg(unix)]
            if ft.is_symlink() {
                let target = fs::read_link(&src_path)
                    .map_err(|e| format!("读取符号链接 {} 失败：{e}", src_path.display()))?;
                std::os::unix::fs::symlink(&target, &dst_path).map_err(|e| {
                    format!(
                        "复制符号链接 {} -> {} 失败：{e}",
                        src_path.display(),
                        dst_path.display()
                    )
                })?;
                manifest.created_files.push(dst_path);
                manifest.source_files.push(src_path);
                manifest.copied_count = manifest.copied_count.saturating_add(1);
                continue;
            }

            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "复制文件 {} -> {} 失败：{e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
            manifest.created_files.push(dst_path);
            manifest.source_files.push(src_path);
            manifest.copied_count = manifest.copied_count.saturating_add(1);
        }
    }

    Ok(())
}

fn remap_export_path(path_str: &str, old_exports: &Path, new_exports: &Path) -> Option<String> {
    let p = Path::new(path_str);
    if let Ok(rel) = p.strip_prefix(old_exports) {
        return Some(new_exports.join(rel).display().to_string());
    }
    let old_norm = normalize_path_for_prefix(old_exports);
    let p_norm = normalize_path_for_prefix(p);
    if let Ok(rel) = p_norm.strip_prefix(&old_norm) {
        return Some(new_exports.join(rel).display().to_string());
    }
    None
}

fn remap_studio_pptx_meta_files(
    new_exports_dir: &Path,
    old_exports_dir: &Path,
) -> Result<(), String> {
    let Ok(entries) = fs::read_dir(new_exports_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("studio-") {
            continue;
        }
        let meta_path = entry.path().join("meta.json");
        if !meta_path.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&meta_path)
            .map_err(|e| format!("读取导出元数据 {} 失败：{e}", meta_path.display()))?;
        let Ok(mut meta) = serde_json::from_str::<StudioPptxMeta>(&raw) else {
            continue;
        };
        if let Some(ref old_pptx_path) = meta.pptx_path
            && let Some(remapped) = remap_export_path(old_pptx_path, old_exports_dir, new_exports_dir)
        {
            meta.pptx_path = Some(remapped);
            let encoded = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
            write_file_atomic(&meta_path, &encoded).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn restart_background_tasks_for_paths(state: &Arc<AppState>, paths: &AppPaths) {
    let dirs = load_settings(paths)
        .map(|s| s.corpus_dirs)
        .unwrap_or_default();
    state.restart_watcher(dirs);
    state.task_coordinator().restart_scheduler();
}

/// Applies a main data root directory update (or reset to default), optionally migrating all
/// managed subdirectories via conflict-checked copy-first -> reload -> persist -> cleanup,
/// hot-reloading `AppState`, and persisting `<bootstrap_dir>/storage.json`.
pub async fn apply_storage_directory_update(
    state: &Arc<AppState>,
    bootstrap_dir: Option<&Path>,
    req: UpdateStorageDirectoryRequest,
) -> Result<UpdateStorageDirectoryResult, String> {
    let _migration_guard = state.task_coordinator().try_acquire_maintenance_guard()?;

    let bootstrap_dir_buf = bootstrap_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(AppPaths::default_user_dir);
    let old_paths = state.paths();

    let requested_path = req
        .new_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    if let Some(ref p) = requested_path {
        if !p.is_absolute() {
            return Err("存储目录路径必须是绝对路径".to_owned());
        }
        if p.exists() && !p.is_dir() {
            return Err(format!("目标路径 {} 已存在且不是目录", p.display()));
        }
    }

    let effective_override =
        requested_path.filter(|p| !same_dir_path_normalized(p, &bootstrap_dir_buf));
    let mut cfg = ideadig_core::StorageDirsConfig {
        data_root: effective_override,
    };
    cfg.normalize();

    let new_paths = AppPaths::from_storage_config(&bootstrap_dir_buf, cfg.clone());
    let old_dir = old_paths.root.clone();
    let new_dir = new_paths.root.clone();

    if same_dir_path_normalized(&old_dir, &new_dir) {
        AppPaths::save_storage_config_to(&bootstrap_dir_buf, &cfg).map_err(|e| e.to_string())?;
        let directories = build_storage_directories_status(&old_paths, &bootstrap_dir_buf);
        let app_status = build_app_status(state).await?;
        let st = Arc::clone(state);
        let settings = tokio::task::spawn_blocking(move || build_settings_dto(&st))
            .await
            .map_err(|e| e.to_string())??;
        return Ok(UpdateStorageDirectoryResult {
            directories,
            app_status,
            settings,
            moved_items_count: 0,
            requires_restart: false,
            restarting: false,
            message: "数据主目录路径未发生变化".to_owned(),
        });
    }

    if req.move_existing_contents && is_descendant_path(&new_dir, &old_dir) {
        return Err(format!(
            "不能将数据主目录内容移动到当前目录的子目录中（{} -> {}）",
            old_dir.display(),
            new_dir.display()
        ));
    }

    state.task_coordinator().cancel_translation_queue_for_migration();

    let old_exports_dir = old_paths.exports_dir();
    let new_exports_dir = new_paths.exports_dir();
    let old_uploads_dir = old_paths.uploads_dir();
    let new_uploads_dir = new_paths.uploads_dir();

    let migration_manifest: Option<MigrationCopyManifest> = if req.move_existing_contents {
        state.stop_scheduler_and_watcher();
        state.wiki_updater().abort_and_shutdown().await;
        if let Err(err) = state.db().checkpoint_wal() {
            restart_background_tasks_for_paths(state, &old_paths);
            return Err(format!("数据库 WAL 刷盘失败：{err}"));
        }

        let old_paths_move = old_paths.clone();
        let new_paths_move = new_paths.clone();
        let old_exports_move = old_exports_dir.clone();
        let new_exports_move = new_exports_dir.clone();

        let copy_res = tokio::task::spawn_blocking(move || -> Result<MigrationCopyManifest, String> {
            const MANAGED_SUBDIRS: [(&str, bool); 12] = [
                ("config", false),
                ("db", true),
                ("wiki", false),
                ("cache", false),
                ("media", false),
                ("uploads", false),
                ("exports", false),
                ("sessions", false),
                ("skills", false),
                ("pi-agent", false),
                ("adapters", false),
                ("filter-logs", false),
            ];

            let mut pairs: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
            for (subdir, skip_wal) in MANAGED_SUBDIRS {
                let src_sub = old_paths_move.root.join(subdir);
                let dst_sub = new_paths_move.root.join(subdir);
                if src_sub.is_dir() && !same_dir_path_normalized(&src_sub, &dst_sub) {
                    pairs.push((src_sub, dst_sub, skip_wal));
                }
            }

            // 1. Preflight conflict scan BEFORE writing a single byte to target.
            for (src, dst, skip_wal) in &pairs {
                preflight_check_dir_conflicts(src, dst, *skip_wal)?;
            }

            // 2. Copy all managed subdirectories into destination, rolling back on any error.
            let mut manifest = MigrationCopyManifest::default();
            if let Err(err) = ensure_dir_tracked(&new_paths_move.root, &mut manifest) {
                manifest.rollback_targets();
                return Err(err);
            }
            for (src, dst, skip_wal) in &pairs {
                manifest.source_dirs.push(src.clone());
                if let Err(err) = copy_directory_tracked(src, dst, *skip_wal, &mut manifest) {
                    manifest.rollback_targets();
                    return Err(err);
                }
            }

            // 3. Remap Studio PPTX `meta.json` paths on copied destination before live reload.
            if let Err(err) =
                remap_studio_pptx_meta_files(&new_exports_move, &old_exports_move)
            {
                manifest.rollback_targets();
                return Err(err);
            }

            Ok(manifest)
        })
        .await
        .map_err(|e| e.to_string())?;

        match copy_res {
            Ok(manifest) => Some(manifest),
            Err(err) => {
                restart_background_tasks_for_paths(state, &old_paths);
                return Err(err);
            }
        }
    } else {
        None
    };

    if let Err(err) = state.reload_storage_paths(new_paths.clone()).await {
        if let Some(ref manifest) = migration_manifest {
            manifest.rollback_targets();
        }
        restart_background_tasks_for_paths(state, &old_paths);
        return Err(err.to_string());
    }

    if let Err(err) = AppPaths::save_storage_config_to(&bootstrap_dir_buf, &cfg) {
        let _ = state.reload_storage_paths(old_paths.clone()).await;
        if let Some(ref manifest) = migration_manifest {
            manifest.rollback_targets();
        }
        return Err(err.to_string());
    }

    if req.move_existing_contents {
        if let Err(err) = state
            .db()
            .remap_studio_export_paths(&old_exports_dir, &new_exports_dir)
        {
            warn!("failed to remap studio_projects.last_export_path after export dir migration: {err}");
        }
        if let Err(err) = state
            .db()
            .remap_uploaded_corpus_paths(&old_uploads_dir, &new_uploads_dir)
        {
            warn!("failed to remap corpus_docs.path after uploads dir migration: {err}");
        }
    }

    let moved_items_count = if let Some(manifest) = migration_manifest {
        let count = manifest.copied_count;
        let _ = tokio::task::spawn_blocking(move || {
            manifest.cleanup_sources();
        })
        .await;
        count
    } else {
        0
    };

    drop(_migration_guard);
    let state_tq = Arc::clone(state);
    tokio::spawn(async move {
        let _ = state_tq.task_coordinator()
            .submit_translation(crate::task_coordinator::TranslationTrigger::Startup)
            .await;
    });

    let requires_restart = true;
    let directories = build_storage_directories_status(&new_paths, &bootstrap_dir_buf);
    let app_status = build_app_status(state).await?;
    let st = Arc::clone(state);
    let settings = tokio::task::spawn_blocking(move || build_settings_dto(&st))
        .await
        .map_err(|e| e.to_string())??;

    if let Some(app) = state.app_handle() {
        let next_locale = crate::i18n::active_locale();
        #[cfg(target_os = "macos")]
        if let Err(err) = crate::apply_macos_menu(&app, next_locale) {
            warn!("failed to refresh macOS menu after storage switch: {err}");
        }
        crate::tray::refresh_tray_menu(&app, next_locale);
        crate::widget::sync_desktop_widget_window_with_opts(&app, true);
    }
    let latest = read_ui_appearance(state);
    state
        .host_event()
        .emit(HostEventMessage::UiPrefsUpdated(latest));
    state.host_event().emit(HostEventMessage::RssFeedCleared);

    let locale = crate::i18n::active_locale();
    let dir_str = new_dir.display().to_string();
    let message = if req.move_existing_contents {
        let count_str = moved_items_count.to_string();
        crate::i18n::tr_args(
            locale,
            "shell.storage.switched.moved",
            &[("path", &dir_str), ("count", &count_str)],
        )
    } else {
        crate::i18n::tr_args(
            locale,
            "shell.storage.switched.unmoved",
            &[("path", &dir_str)],
        )
    };

    Ok(UpdateStorageDirectoryResult {
        directories,
        app_status,
        settings,
        moved_items_count,
        requires_restart,
        restarting: false,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_normalize_collapses_dot_and_parent_segments() {
        let p = Path::new("/tmp/ideadig/./cache/../data/sub");
        assert_eq!(lexical_normalize_path(p), PathBuf::from("/tmp/ideadig/data/sub"));
    }

    #[test]
    fn is_descendant_path_rejects_same_and_sibling_prefixes() {
        let root = Path::new("/tmp/ideadig_root");
        assert!(!is_descendant_path(root, root));
        assert!(!is_descendant_path(Path::new("/tmp/ideadig_root_other/child"), root));
        assert!(is_descendant_path(Path::new("/tmp/ideadig_root/nested/child"), root));
    }

    #[test]
    fn same_dir_path_normalized_matches_redundant_segments() {
        assert!(same_dir_path_normalized(
            Path::new("/tmp/ideadig-dir-a/./sub/.."),
            Path::new("/tmp/ideadig-dir-a"),
        ));
    }

    #[test]
    fn remap_export_path_rewrites_only_descendants_of_old_exports() {
        let old_dir = Path::new("/tmp/old_root/exports");
        let new_dir = Path::new("/tmp/new_root/exports");
        assert_eq!(
            remap_export_path("/tmp/old_root/exports/deck/out.pptx", old_dir, new_dir),
            Some("/tmp/new_root/exports/deck/out.pptx".to_owned()),
        );
        assert_eq!(
            remap_export_path("/tmp/other/exports/deck/out.pptx", old_dir, new_dir),
            None,
        );
    }
}
