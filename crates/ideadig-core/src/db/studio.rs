//! Document Studio project persistence and storage-directory path remapping.

use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Database;
use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StudioProjectRow {
    pub id: String,
    pub topic: String,
    pub output_kind: String,
    pub pi_session_id: Option<String>,
    pub blueprint_json: Option<String>,
    pub draft_md: Option<String>,
    pub last_export_path: Option<String>,
    pub updated_at: String,
}


impl Database {
    pub fn upsert_studio_project(&self, project: &StudioProjectRow) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO studio_projects (
                id, topic, output_kind, pi_session_id, blueprint_json, draft_md, last_export_path, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                topic = excluded.topic,
                output_kind = excluded.output_kind,
                pi_session_id = COALESCE(excluded.pi_session_id, studio_projects.pi_session_id),
                blueprint_json = COALESCE(excluded.blueprint_json, studio_projects.blueprint_json),
                draft_md = COALESCE(excluded.draft_md, studio_projects.draft_md),
                last_export_path = COALESCE(excluded.last_export_path, studio_projects.last_export_path),
                updated_at = excluded.updated_at",
            params![
                project.id,
                project.topic,
                project.output_kind,
                project.pi_session_id,
                project.blueprint_json,
                project.draft_md,
                project.last_export_path,
                project.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_studio_projects(&self) -> Result<Vec<StudioProjectRow>> {
        self.query_studio_projects(false)
    }

    pub fn query_studio_projects(&self, summaries_only: bool) -> Result<Vec<StudioProjectRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(if summaries_only {
            "SELECT id, topic, output_kind, NULL, NULL, NULL, NULL, updated_at
             FROM studio_projects ORDER BY updated_at DESC, id"
        } else {
            "SELECT id, topic, output_kind, pi_session_id, blueprint_json, draft_md, last_export_path, updated_at
             FROM studio_projects ORDER BY updated_at DESC, id"
        })?;
        let rows = stmt.query_map([], map_studio_project_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn get_studio_project(&self, id: &str) -> Result<Option<StudioProjectRow>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, topic, output_kind, pi_session_id, blueprint_json, draft_md, last_export_path, updated_at
                 FROM studio_projects WHERE id = ?1",
                params![id],
                map_studio_project_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Remaps `studio_projects.last_export_path` entries residing under `old_exports_dir`
    /// onto `new_exports_dir`, returning the number of updated rows.
    pub fn remap_studio_export_paths(
        &self,
        old_exports_dir: &Path,
        new_exports_dir: &Path,
    ) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, last_export_path FROM studio_projects WHERE last_export_path IS NOT NULL",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut list = Vec::new();
            for item in mapped {
                list.push(item?);
            }
            list
        };
        let mut updated = 0usize;
        for (id, old_path_str) in rows {
            if let Some(new_path) =
                remap_path_prefix(Path::new(&old_path_str), old_exports_dir, new_exports_dir)
            {
                let new_str = new_path.display().to_string();
                tx.execute(
                    "UPDATE studio_projects SET last_export_path = ?1 WHERE id = ?2",
                    params![new_str, id],
                )?;
                updated += 1;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Remaps `corpus_docs.path` entries for uploaded documents residing under `old_uploads_dir`
    /// onto `new_uploads_dir`, returning the number of updated rows.
    pub fn remap_uploaded_corpus_paths(
        &self,
        old_uploads_dir: &Path,
        new_uploads_dir: &Path,
    ) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let rows: Vec<(String, String)> = {
            let mut stmt =
                tx.prepare("SELECT id, path FROM corpus_docs WHERE origin = 'uploaded'")?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut list = Vec::new();
            for item in mapped {
                list.push(item?);
            }
            list
        };
        let mut updated = 0usize;
        for (id, old_path_str) in rows {
            if let Some(new_path) =
                remap_path_prefix(Path::new(&old_path_str), old_uploads_dir, new_uploads_dir)
            {
                let new_str = new_path.display().to_string();
                tx.execute(
                    "UPDATE corpus_docs SET path = ?1 WHERE id = ?2",
                    params![new_str, id],
                )?;
                updated += 1;
            }
        }
        tx.commit()?;
        Ok(updated)
    }
}

fn map_studio_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StudioProjectRow> {
    Ok(StudioProjectRow {
        id: row.get(0)?,
        topic: row.get(1)?,
        output_kind: row.get(2)?,
        pi_session_id: row.get(3)?,
        blueprint_json: row.get(4)?,
        draft_md: row.get(5)?,
        last_export_path: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

fn remap_path_prefix(path: &Path, old_dir: &Path, new_dir: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(old_dir) {
        return Some(new_dir.join(rel));
    }
    let old_canon = strip_verbatim_prefix(std::fs::canonicalize(old_dir).ok()?);
    let path_clean = strip_verbatim_prefix(path.to_path_buf());
    if let Ok(rel) = path_clean.strip_prefix(&old_canon) {
        return Some(new_dir.join(rel));
    }
    if let Ok(path_canon) = std::fs::canonicalize(path) {
        let path_canon = strip_verbatim_prefix(path_canon);
        if let Ok(rel) = path_canon.strip_prefix(&old_canon) {
            return Some(new_dir.join(rel));
        }
    }
    None
}
