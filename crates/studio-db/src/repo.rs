//! Core thread-safe SQLite repository mirroring `app/repository.py` and job-stream queries from `app/main.py`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::types::ValueRef;
use rusqlite::{
    params, params_from_iter, Connection, OpenFlags, OptionalExtension, ToSql, TransactionBehavior,
};
use serde_json::{json, Map, Number, Value};
use studio_core::domain::{
    approved_status, can_transition, rejected_status, review_gate_status, utc_now_py_iso,
    EpisodeStatus, PRODUCTION_MODES,
};
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::schema;

/// Thread-safe handle to the Nightmare Studio SQLite database.
#[derive(Clone)]
pub struct StudioRepository {
    conn: Arc<Mutex<Connection>>,
    path: Option<PathBuf>,
    read_only: bool,
}

impl std::fmt::Debug for StudioRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioRepository")
            .field("path", &self.path)
            .field("read_only", &self.read_only)
            .finish()
    }
}

impl StudioRepository {
    /// Open (or create) a writable SQLite database, enable WAL + foreign keys, and run migrations.
    pub fn open(path: impl AsRef<Path>) -> DbResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    DbError::InvalidInput(format!(
                        "failed to create database directory '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        let conn = Connection::open(&path)?;
        configure_writable(&conn)?;
        schema::migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: Some(path),
            read_only: false,
        })
    }

    /// Open an isolated in-memory database with full schema migrations applied.
    pub fn open_in_memory() -> DbResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        schema::migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: None,
            read_only: false,
        })
    }

    /// Open an existing SQLite database strictly read-only, skipping all migrations and writes.
    pub fn open_read_only(path: impl AsRef<Path>) -> DbResult<Self> {
        let path = path.as_ref().to_path_buf();
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&path, flags)?;
        conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: Some(path),
            read_only: true,
        })
    }

    /// Return the configured database file path, or `None` for in-memory instances.
    pub fn database_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Return `true` when opened via [`Self::open_read_only`].
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub(crate) fn lock_conn(&self) -> DbResult<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| DbError::Conflict("database connection mutex poisoned".to_string()))
    }

    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> DbResult<T>) -> DbResult<T> {
        let guard = self.lock_conn()?;
        f(&guard)
    }

    pub(crate) fn with_conn_mut<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> DbResult<T>,
    ) -> DbResult<T> {
        if self.read_only {
            return Err(DbError::PermissionDenied(
                "repository is opened read-only".to_string(),
            ));
        }
        let mut guard = self.lock_conn()?;
        f(&mut guard)
    }

    // ── Projects ────────────────────────────────────────────────────────────

    pub fn create_project(
        &self,
        name: &str,
        description: &str,
        brand_bible: &str,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let project_id = new_uuid();
        let clean_name = name.trim();
        let clean_desc = description.trim();
        let clean_bible = brand_bible.trim();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO projects(id, name, description, brand_bible, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![project_id, clean_name, clean_desc, clean_bible, now, now],
            )?;
            query_row_opt(conn, "SELECT * FROM projects WHERE id = ?1", &[&project_id])?
                .map(Value::Object)
                .ok_or_else(|| DbError::NotFound(format!("project {project_id}")))
        })
    }

    pub fn list_projects(&self) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT p.*, COUNT(e.id) AS episode_count \
                 FROM projects p LEFT JOIN episodes e ON e.project_id = p.id \
                 GROUP BY p.id ORDER BY p.updated_at DESC",
                &[],
            )?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn get_project(&self, project_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(
                query_row_opt(conn, "SELECT * FROM projects WHERE id = ?1", &[&project_id])?
                    .map(Value::Object),
            )
        })
    }

    pub fn find_project_by_name(&self, name: &str) -> DbResult<Option<Value>> {
        let clean = name.trim();
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM projects WHERE name = ?1 ORDER BY created_at LIMIT 1",
                &[&clean],
            )?
            .map(Value::Object))
        })
    }

    pub fn update_project(&self, project_id: &str, changes: &Value) -> DbResult<Option<Value>> {
        let Some(obj) = changes.as_object() else {
            return Err(DbError::InvalidInput(
                "project changes must be a JSON object".to_string(),
            ));
        };
        let mut assignments: Vec<(&str, String)> = Vec::new();
        for key in ["name", "description", "brand_bible"] {
            if let Some(val) = obj.get(key) {
                if !val.is_null() {
                    let s = json_value_to_string(val).trim().to_string();
                    assignments.push((key, s));
                }
            }
        }
        if assignments.is_empty() {
            return self.get_project(project_id);
        }
        self.with_conn_mut(|conn| {
            let mut set_clauses: Vec<String> = assignments
                .iter()
                .enumerate()
                .map(|(i, (col, _))| format!("{col} = ?{}", i + 1))
                .collect();
            let now = utc_now_py_iso();
            set_clauses.push(format!("updated_at = ?{}", assignments.len() + 1));
            let id_idx = assignments.len() + 2;
            let sql = format!(
                "UPDATE projects SET {} WHERE id = ?{id_idx}",
                set_clauses.join(", ")
            );
            let mut bound: Vec<&dyn ToSql> = Vec::with_capacity(assignments.len() + 2);
            for (_, v) in &assignments {
                bound.push(v);
            }
            bound.push(&now);
            bound.push(&project_id);
            conn.execute(&sql, bound.as_slice())?;
            Ok(
                query_row_opt(conn, "SELECT * FROM projects WHERE id = ?1", &[&project_id])?
                    .map(Value::Object),
            )
        })
    }

    // ── Episodes ────────────────────────────────────────────────────────────

    pub fn create_episode(
        &self,
        project_id: &str,
        title: &str,
        source_url: &str,
        source_text: &str,
        production_mode: &str,
    ) -> DbResult<Value> {
        let raw_mode = if production_mode.trim().is_empty() {
            "flow".to_string()
        } else {
            production_mode.trim().to_lowercase()
        };
        if !PRODUCTION_MODES.contains(&raw_mode.as_str()) {
            return Err(DbError::InvalidInput(format!(
                "Invalid production_mode: '{production_mode}'. Expected one of {PRODUCTION_MODES:?}"
            )));
        }
        let now = utc_now_py_iso();
        let episode_id = new_uuid();
        let clean_title = title.trim();
        let clean_url = source_url.trim();
        let clean_text = source_text.trim();
        self.with_conn_mut(|conn| {
            let exists = row_exists(conn, "projects", "id", project_id)?;
            if !exists {
                return Err(DbError::NotFound(format!(
                    "Project does not exist: {project_id}"
                )));
            }
            conn.execute(
                "INSERT INTO episodes(\
                     id, project_id, title, source_url, source_text, status, \
                     created_at, updated_at, starting_frame_count, production_mode, blocked_reason\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, '')",
                params![
                    episode_id,
                    project_id,
                    clean_title,
                    clean_url,
                    clean_text,
                    EpisodeStatus::Discovered.as_str(),
                    now,
                    now,
                    raw_mode,
                ],
            )?;
            let row = query_row_opt(conn, "SELECT * FROM episodes WHERE id = ?1", &[&episode_id])?
                .ok_or_else(|| DbError::NotFound(format!("episode {episode_id}")))?;
            Ok(map_episode_row(row))
        })
    }

    /// Create or return the manual fallback task for a Mode A scene.
    pub fn create_manual_task(&self, episode_id: &str, scene_number: i64, shot_id: &str, reason: &str, image_prompt: &str, video_prompt: &str, references: &Value) -> DbResult<Value> {
        if scene_number < 1 || reason.trim().is_empty() { return Err(DbError::InvalidInput("scene_number and fallback reason are required".into())); }
        let now = utc_now_py_iso();
        let id = new_uuid();
        let refs = serde_json::to_string(references).map_err(|e| DbError::InvalidInput(e.to_string()))?;
        self.with_conn_mut(|conn| {
            let mode: String = conn.query_row("SELECT production_mode FROM episodes WHERE id=?1", params![episode_id], |r| r.get(0)).map_err(|_| DbError::NotFound(format!("episode {episode_id}")))?;
            if mode.to_ascii_lowercase() != "flow" { return Err(DbError::InvalidInput("manual tasks require Mode A (flow)".into())); }
            conn.execute("INSERT INTO manual_tasks(id,episode_id,scene_number,shot_id,fallback_reason,image_prompt_snapshot,video_prompt_snapshot,expected_references_json,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9) ON CONFLICT(episode_id,scene_number,shot_id) DO UPDATE SET fallback_reason=excluded.fallback_reason", params![id,episode_id,scene_number,shot_id,reason,image_prompt,video_prompt,refs,now])?;
            let row = query_row_opt(conn,"SELECT * FROM manual_tasks WHERE episode_id=?1 AND scene_number=?2 AND shot_id=?3",&[&episode_id,&scene_number,&shot_id])?.ok_or_else(|| DbError::NotFound("manual task".into()))?;
            Ok(map_manual_task(row, conn, None))
        })
    }

    pub fn get_manual_workspace(&self, episode_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            let ep = query_row_opt(conn,"SELECT * FROM episodes WHERE id=?1",&[&episode_id])?;
            let Some(ep) = ep else { return Ok(None); };
            let mode = ep.get("production_mode").map(json_value_to_string).unwrap_or_default();
            if mode.to_ascii_lowercase() != "flow" { return Err(DbError::InvalidInput("manual workspace requires Mode A (flow)".into())); }
            let rows = query_rows(conn,"SELECT * FROM manual_tasks WHERE episode_id=?1 ORDER BY scene_number, shot_id",&[&episode_id])?;
            let tasks = rows.into_iter().map(|r| map_manual_task(r, conn, None)).collect::<Vec<_>>();
            Ok(Some(json!({"episode": map_episode_row(ep), "tasks": tasks, "mode":"A"})))
        })
    }

    pub fn add_manual_artifact(&self, task_id: &str, role: &str, filename: &str, mime: &str, size: u64, checksum: &str, path: &str, metadata: &Value) -> DbResult<Value> {
        if !["background","character","reference","output_image","output_video"].contains(&role) { return Err(DbError::InvalidInput("invalid manual artifact role".into())); }
        let id = new_uuid(); let now = utc_now_py_iso(); let meta = serde_json::to_string(metadata)?;
        self.with_conn_mut(|conn| {
            let episode_id: String = conn.query_row("SELECT episode_id FROM manual_tasks WHERE id=?1",params![task_id],|r|r.get(0)).map_err(|_|DbError::NotFound(format!("manual task {task_id}")))?;
            let mode: String = conn.query_row("SELECT production_mode FROM episodes WHERE id=?1",params![episode_id],|r|r.get(0))?;
            if mode.to_ascii_lowercase() != "flow" { return Err(DbError::InvalidInput("manual artifacts require Mode A (flow)".into())); }
            conn.execute("INSERT INTO manual_artifacts(id,task_id,episode_id,role,filename,mime_type,size_bytes,checksum_sha256,storage_path,metadata_json,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ON CONFLICT(task_id,role) DO UPDATE SET filename=excluded.filename,mime_type=excluded.mime_type,size_bytes=excluded.size_bytes,checksum_sha256=excluded.checksum_sha256,storage_path=excluded.storage_path,metadata_json=excluded.metadata_json",params![id,task_id,episode_id,role,filename,mime,size as i64,checksum,path,meta,now])?;
            query_row_opt(conn,"SELECT * FROM manual_artifacts WHERE task_id=?1 AND role=?2",&[&task_id,&role])?.map(Value::Object).ok_or_else(||DbError::NotFound("manual artifact".into()))
        })
    }

    pub fn confirm_manual_task(&self, task_id: &str) -> DbResult<Value> {
        self.with_conn_mut(|conn| {
            let task = query_row_opt(conn,"SELECT * FROM manual_tasks WHERE id=?1",&[&task_id])?.ok_or_else(||DbError::NotFound(format!("manual task {task_id}")))?;
            let status = task.get("status").map(json_value_to_string).unwrap_or_default();
            if status == "accepted" { return Ok(map_manual_task(task, conn, None)); }
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM manual_artifacts WHERE task_id=?1 AND role IN ('output_image','output_video')",params![task_id],|r|r.get(0))?;
            if count < 2 { return Err(DbError::Conflict("missing required output_image or output_video artifact".into())); }
            conn.execute("UPDATE manual_tasks SET status='accepted', updated_at=?1 WHERE id=?2 AND status <> 'accepted'",params![utc_now_py_iso(),task_id])?;
            let row = query_row_opt(conn,"SELECT * FROM manual_tasks WHERE id=?1",&[&task_id])?.ok_or_else(||DbError::NotFound("manual task".into()))?;
            Ok(map_manual_task(row, conn, None))
        })
    }

    pub fn list_manual_artifacts(&self, task_id: &str) -> DbResult<Vec<Value>> { self.with_conn(|conn| Ok(query_rows(conn,"SELECT * FROM manual_artifacts WHERE task_id=?1 ORDER BY role",&[&task_id])?.into_iter().map(Value::Object).collect())) }

    /// Return scene numbers that are waiting for operator-created media.
    pub fn open_manual_scene_numbers(&self, episode_id: &str) -> DbResult<Vec<i64>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT DISTINCT scene_number FROM manual_tasks WHERE episode_id=?1 AND status='needs_manual_media'")?;
            let rows = stmt.query_map(params![episode_id], |row| row.get::<_, i64>(0))?;
            Ok(rows.filter_map(Result::ok).collect())
        })
    }

    /// Mark any open `needs_manual_media` tasks for a scene as resolved once the pipeline
    /// generates the media automatically (manual assist is optional, never blocking).
    pub fn auto_resolve_manual_tasks(&self, episode_id: &str, scene_number: i64) -> DbResult<usize> {
        self.with_conn_mut(|conn| {
            let changed = conn.execute(
                "UPDATE manual_tasks SET status = 'auto_resolved', updated_at = ?3 \
                 WHERE episode_id = ?1 AND scene_number = ?2 AND status = 'needs_manual_media'",
                params![episode_id, scene_number, utc_now_py_iso()],
            )?;
            Ok(changed)
        })
    }

    pub fn list_episodes(&self, project_id: Option<&str>) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = match project_id {
                Some(pid) if !pid.is_empty() => query_rows(
                    conn,
                    "SELECT * FROM episodes WHERE project_id = ?1 ORDER BY updated_at DESC",
                    &[&pid],
                )?,
                _ => query_rows(conn, "SELECT * FROM episodes ORDER BY updated_at DESC", &[])?,
            };
            Ok(rows.into_iter().map(map_episode_row).collect())
        })
    }

    pub fn get_episode(&self, episode_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(
                query_row_opt(conn, "SELECT * FROM episodes WHERE id = ?1", &[&episode_id])?
                    .map(map_episode_row),
            )
        })
    }

    pub fn get_project_episode(
        &self,
        project_id: &str,
        episode_id: &str,
    ) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM episodes WHERE id = ?1 AND project_id = ?2",
                &[&episode_id, &project_id],
            )?
            .map(map_episode_row))
        })
    }

    pub fn delete_episode(&self, episode_id: &str) -> DbResult<bool> {
        self.with_conn_mut(|conn| {
            let tx = conn.unchecked_transaction()?;
            // Tables without ON DELETE CASCADE but keyed by episode_id.
            tx.execute(
                "DELETE FROM rule_findings WHERE episode_id = ?1",
                params![episode_id],
            )?;
            tx.execute(
                "UPDATE production_schedule_runs SET episode_id = NULL WHERE episode_id = ?1",
                params![episode_id],
            )?;
            {
                let mut stmt = tx.prepare("SELECT id, episode_ids_json FROM episode_batches")?;
                let batches: Vec<(String, String)> = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                drop(stmt);
                for (batch_id, raw) in batches {
                    let Ok(mut ids) = serde_json::from_str::<Vec<String>>(&raw) else {
                        continue;
                    };
                    let before = ids.len();
                    ids.retain(|id| id != episode_id);
                    if ids.len() != before {
                        tx.execute(
                            "UPDATE episode_batches SET episode_ids_json = ?1 WHERE id = ?2",
                            params![json!(ids).to_string(), batch_id],
                        )?;
                    }
                }
            }
            let changed = tx.execute("DELETE FROM episodes WHERE id = ?1", params![episode_id])?;
            tx.commit()?;
            Ok(changed > 0)
        })
    }

    pub fn episode_has_active_jobs(&self, episode_id: &str) -> DbResult<bool> {
        self.with_conn(|conn| {
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM jobs WHERE episode_id = ?1 AND status IN ('running','queued')",
                params![episode_id],
                |row| row.get(0),
            )?;
            Ok(n > 0)
        })
    }

    pub fn find_episode_by_source_url(&self, source_url: &str) -> DbResult<Option<Value>> {
        let clean = source_url.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM episodes WHERE source_url = ?1 ORDER BY created_at DESC LIMIT 1",
                &[&clean],
            )?
            .map(map_episode_row))
        })
    }

    pub fn source_urls(&self) -> DbResult<HashSet<String>> {
        self.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT source_url FROM episodes WHERE source_url <> ''")?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<HashSet<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn update_episode(&self, episode_id: &str, changes: &Value) -> DbResult<Option<Value>> {
        let Some(obj) = changes.as_object() else {
            return Err(DbError::InvalidInput(
                "episode changes must be a JSON object".to_string(),
            ));
        };
        self.with_conn_mut(|conn| {
            if let Some(mode_val) = obj.get("production_mode") {
                if !mode_val.is_null() {
                    let requested = json_value_to_string(mode_val).trim().to_lowercase();
                    let current: Option<String> = conn
                        .query_row(
                            "SELECT production_mode FROM episodes WHERE id = ?1",
                            params![episode_id],
                            |r| r.get(0),
                        )
                        .ok();
                    if let Some(curr) = current {
                        let curr_norm = if curr.is_empty() {
                            "flow".to_string()
                        } else {
                            curr
                        };
                        if requested != curr_norm {
                            return Err(DbError::InvalidInput(
                                "Episode production_mode is immutable once set (D-32)".to_string(),
                            ));
                        }
                    }
                }
            }

            let mut set_clauses: Vec<String> = Vec::new();
            let mut values: Vec<rusqlite::types::Value> = Vec::new();

            for key in [
                "title",
                "source_url",
                "source_text",
                "script_draft",
                "script_final",
                "cost_total",
                "output_path",
                "blocked_reason",
            ] {
                if let Some(val) = obj.get(key) {
                    set_clauses.push(format!("{key} = ?{}", values.len() + 1));
                    values.push(json_to_sql_value(val));
                }
            }
            if let Some(storyboard) = obj.get("storyboard") {
                let serialized = serde_json::to_string(storyboard)?;
                set_clauses.push(format!("storyboard_json = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Text(serialized));
            }
            if set_clauses.is_empty() {
                return Ok(query_row_opt(
                    conn,
                    "SELECT * FROM episodes WHERE id = ?1",
                    &[&episode_id],
                )?
                .map(map_episode_row));
            }

            let now = utc_now_py_iso();
            set_clauses.push(format!("updated_at = ?{}", values.len() + 1));
            values.push(rusqlite::types::Value::Text(now));
            let id_idx = values.len() + 1;
            values.push(rusqlite::types::Value::Text(episode_id.to_string()));
            let sql = format!(
                "UPDATE episodes SET {} WHERE id = ?{id_idx}",
                set_clauses.join(", ")
            );
            conn.execute(&sql, params_from_iter(values))?;
            Ok(
                query_row_opt(conn, "SELECT * FROM episodes WHERE id = ?1", &[&episode_id])?
                    .map(map_episode_row),
            )
        })
    }

    pub fn update_episode_status(&self, episode_id: &str, status: &str) -> DbResult<Value> {
        let parsed = EpisodeStatus::from_str(status).map_err(DbError::InvalidInput)?;
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let changed = conn.execute(
                "UPDATE episodes SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![parsed.as_str(), now, episode_id],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            }
            let row = query_row_opt(conn, "SELECT * FROM episodes WHERE id = ?1", &[&episode_id])?
                .ok_or_else(|| DbError::NotFound(format!("episode {episode_id}")))?;
            Ok(map_episode_row(row))
        })
    }

    pub fn transition_episode(
        &self,
        episode_id: &str,
        target: &str,
        note: &str,
    ) -> DbResult<Value> {
        let target_status = EpisodeStatus::from_str(target).map_err(DbError::InvalidInput)?;
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: Option<String> = tx
                .query_row(
                    "SELECT status FROM episodes WHERE id = ?1",
                    params![episode_id],
                    |r| r.get(0),
                )
                .ok();
            let Some(current_status) = current else {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            };
            if !can_transition(&current_status, target_status.as_str()) {
                return Err(DbError::InvalidTransition(format!(
                    "Cannot transition from {current_status} to {}",
                    target_status.as_str()
                )));
            }
            let now = utc_now_py_iso();
            tx.execute(
                "UPDATE episodes SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![target_status.as_str(), now, episode_id],
            )?;
            if !note.is_empty() {
                tx.execute(
                    "INSERT INTO episode_events(id, episode_id, level, message, created_at) \
                     VALUES (?1, ?2, 'workflow', ?3, ?4)",
                    params![new_uuid(), episode_id, note, now],
                )?;
            }
            let row = query_row_opt(&tx, "SELECT * FROM episodes WHERE id = ?1", &[&episode_id])?
                .ok_or_else(|| DbError::NotFound(format!("episode {episode_id}")))?;
            tx.commit()?;
            Ok(map_episode_row(row))
        })
    }

    pub fn update_episode_storyboard(
        &self,
        episode_id: &str,
        storyboard: &Value,
    ) -> DbResult<Option<Value>> {
        if !storyboard.is_array() {
            return Err(DbError::InvalidInput(
                "storyboard must be a JSON array".to_string(),
            ));
        }
        let serialized = serde_json::to_string(storyboard)?;
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "UPDATE episodes SET storyboard_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![serialized, now, episode_id],
            )?;
            Ok(
                query_row_opt(conn, "SELECT * FROM episodes WHERE id = ?1", &[&episode_id])?
                    .map(map_episode_row),
            )
        })
    }

    pub fn set_episode_blocked_reason(
        &self,
        episode_id: &str,
        reason: &str,
    ) -> DbResult<Option<Value>> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "UPDATE episodes SET blocked_reason = ?1, updated_at = ?2 WHERE id = ?3",
                params![reason, now, episode_id],
            )?;
            Ok(
                query_row_opt(conn, "SELECT * FROM episodes WHERE id = ?1", &[&episode_id])?
                    .map(map_episode_row),
            )
        })
    }

    pub fn dashboard(&self) -> DbResult<Value> {
        let projects = self.list_projects()?;
        let episodes = self.list_episodes(None)?;
        let mut status_counts: BTreeMap<String, i64> = BTreeMap::new();
        let mut cost_sum = 0.0_f64;
        for ep in &episodes {
            if let Some(status) = ep.get("status").and_then(Value::as_str) {
                *status_counts.entry(status.to_string()).or_insert(0) += 1;
            }
            if let Some(cost) = ep.get("cost_total").and_then(Value::as_f64) {
                cost_sum += cost;
            }
        }
        let cost_total = (cost_sum * 100.0).round() / 100.0;
        let recent_episodes: Vec<Value> = episodes.iter().take(8).cloned().collect();
        Ok(json!({
            "project_count": projects.len(),
            "episode_count": episodes.len(),
            "cost_total": cost_total,
            "status_counts": status_counts,
            "recent_episodes": recent_episodes,
        }))
    }

    pub fn episode_manifest(&self, episode_id: &str) -> DbResult<Option<Value>> {
        let Some(episode) = self.get_episode(episode_id)? else {
            return Ok(None);
        };
        let project = match episode.get("project_id").and_then(Value::as_str) {
            Some(pid) => self.get_project(pid)?,
            None => None,
        };
        let reviews = self.list_reviews(episode_id)?;
        let jobs = self.list_jobs(episode_id)?;
        let activity = self.list_activity(episode_id)?;
        Ok(Some(json!({
            "generated_at": utc_now_py_iso(),
            "project": project,
            "episode": episode,
            "reviews": reviews,
            "jobs": jobs,
            "activity": activity,
        })))
    }

    // ── Reviews & Activity ──────────────────────────────────────────────────

    pub fn create_review(
        &self,
        episode_id: &str,
        gate: &str,
        decision: &str,
        note: &str,
    ) -> DbResult<Value> {
        let verb = match decision {
            "approved" => "approved",
            "changes_requested" => "changes requested",
            _ => {
                return Err(DbError::InvalidInput(
                    "Review decision must be approved or changes_requested".to_string(),
                ));
            }
        };
        let review_id = new_uuid();
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let ep_status: Option<String> = tx
                .query_row(
                    "SELECT status FROM episodes WHERE id = ?1",
                    params![episode_id],
                    |r| r.get(0),
                )
                .ok();
            let Some(current_status) = ep_status else {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            };
            tx.execute(
                "INSERT INTO reviews(id, episode_id, gate, decision, note, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![review_id, episode_id, gate, decision, note, now],
            )?;
            // Only workflow gates (`script`, `assets`, `final`) transition episode status.
            // `operator_feedback` and other non-gate entries are record-only.
            if let Some(expected) = review_gate_status(gate) {
                if current_status == expected.as_str() {
                    let target = if decision == "approved" {
                        approved_status(gate).map_err(DbError::InvalidInput)?
                    } else {
                        rejected_status(gate).map_err(DbError::InvalidInput)?
                    };
                    if !can_transition(&current_status, target.as_str()) {
                        return Err(DbError::InvalidTransition(format!(
                            "Cannot transition from {current_status} to {}",
                            target.as_str()
                        )));
                    }
                    let tx_now = utc_now_py_iso();
                    tx.execute(
                        "UPDATE episodes SET status = ?1, updated_at = ?2 WHERE id = ?3",
                        params![target.as_str(), tx_now, episode_id],
                    )?;
                    let activity_note = format!("{} review {verb}", title_case(gate));
                    tx.execute(
                        "INSERT INTO episode_events(id, episode_id, level, message, created_at) \
                         VALUES (?1, ?2, 'workflow', ?3, ?4)",
                        params![new_uuid(), episode_id, activity_note, tx_now],
                    )?;
                }
            }
            let row = query_row_opt(&tx, "SELECT * FROM reviews WHERE id = ?1", &[&review_id])?
                .ok_or_else(|| DbError::NotFound(format!("review {review_id}")))?;
            tx.commit()?;
            Ok(Value::Object(row))
        })
    }

    pub fn list_reviews(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM reviews WHERE episode_id = ?1 ORDER BY created_at DESC, rowid DESC",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn add_activity(&self, episode_id: &str, level: &str, message: &str) -> DbResult<()> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO episode_events(id, episode_id, level, message, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![new_uuid(), episode_id, level, message, now],
            )?;
            Ok(())
        })
    }

    pub fn list_activity(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM episode_events WHERE episode_id = ?1 ORDER BY created_at DESC, rowid DESC",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    // ── Production schedule runs ────────────────────────────────────────────

    /// Ensure a cron run row exists for `(project, mode, local_date)`.
    /// Returns the existing row if already present (max 1 cron row/day/mode/project).
    pub fn ensure_cron_schedule_run(
        &self,
        project_id: &str,
        mode: &str,
        local_date: &str,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let id = new_uuid();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO production_schedule_runs(\
                     id, project_id, mode, local_date, trigger, status, created_at, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, 'cron', 'waiting', ?5, ?5)",
                params![id, project_id, mode, local_date, now],
            )?;
            let row = query_row_opt(
                conn,
                "SELECT * FROM production_schedule_runs \
                 WHERE project_id = ?1 AND mode = ?2 AND local_date = ?3 AND trigger = 'cron'",
                &[&project_id, &mode, &local_date],
            )?
            .ok_or_else(|| DbError::NotFound("production_schedule_runs cron row".into()))?;
            Ok(Value::Object(row))
        })
    }

    /// Always create a fresh manual run row.
    pub fn create_manual_schedule_run(
        &self,
        project_id: &str,
        mode: &str,
        local_date: &str,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let id = new_uuid();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO production_schedule_runs(\
                     id, project_id, mode, local_date, trigger, status, created_at, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, 'manual', 'waiting', ?5, ?5)",
                params![id, project_id, mode, local_date, now],
            )?;
            let row = query_row_opt(
                conn,
                "SELECT * FROM production_schedule_runs WHERE id = ?1",
                &[&id],
            )?
            .ok_or_else(|| DbError::NotFound("production_schedule_runs manual row".into()))?;
            Ok(Value::Object(row))
        })
    }

    pub fn get_schedule_run(&self, id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM production_schedule_runs WHERE id = ?1",
                &[&id],
            )?
            .map(Value::Object))
        })
    }

    /// Update mutable fields of a run row. Missing keys are left unchanged;
    /// null clears nullable text columns (`gate_retry_at`, `episode_id`, timestamps).
    pub fn update_schedule_run(&self, id: &str, changes: &Value) -> DbResult<Option<Value>> {
        let Some(patch) = changes.as_object() else {
            return Err(DbError::InvalidInput("schedule run update must be an object".into()));
        };
        let text_fields = [
            "status",
            "gate_code",
            "gate_detail",
            "gate_retry_at",
            "episode_id",
            "action",
            "error",
            "started_at",
            "finished_at",
        ];
        self.with_conn_mut(|conn| {
            let Some(current) = query_row_opt(
                conn,
                "SELECT * FROM production_schedule_runs WHERE id = ?1",
                &[&id],
            )?
            else {
                return Ok(None);
            };
            let field_str = |key: &str| -> Option<String> {
                current.get(key).and_then(|v| match v {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    other => Some(other.to_string()),
                })
            };
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            for field in text_fields {
                let v = match patch.get(field) {
                    Some(Value::Null) | Some(Value::String(_)) | Some(Value::Number(_)) => {
                        if patch.get(field) == Some(&Value::Null) {
                            None
                        } else {
                            Some(match patch.get(field).unwrap() {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                        }
                    }
                    Some(_) => field_str(field),
                    None => field_str(field),
                };
                values.push(match v {
                    Some(s) => rusqlite::types::Value::Text(s),
                    None => rusqlite::types::Value::Null,
                });
            }
            let attempts = match patch.get("attempts").and_then(|v| v.as_i64()) {
                Some(a) => a,
                None => current
                    .get("attempts")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
            };
            values.push(rusqlite::types::Value::Integer(attempts));
            values.push(rusqlite::types::Value::Text(utc_now_py_iso()));
            values.push(rusqlite::types::Value::Text(id.to_string()));
            conn.execute(
                "UPDATE production_schedule_runs SET \
                     status = ?1, gate_code = ?2, gate_detail = ?3, gate_retry_at = ?4, \
                     episode_id = ?5, action = ?6, error = ?7, started_at = ?8, \
                     finished_at = ?9, attempts = ?10, updated_at = ?11 \
                 WHERE id = ?12",
                params_from_iter(values),
            )?;
            let row = query_row_opt(
                conn,
                "SELECT * FROM production_schedule_runs WHERE id = ?1",
                &[&id],
            )?;
            Ok(row.map(Value::Object))
        })
    }

    /// Mark rows left `running` by a previous process as `failed` so a crash mid-run
    /// does not block that mode for the rest of the day.
    pub fn fail_orphaned_schedule_runs(&self, error: &str) -> DbResult<usize> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let n = conn.execute(
                "UPDATE production_schedule_runs SET status = 'failed', error = ?1, \
                     gate_code = 'server_restarted', gate_detail = ?1, finished_at = ?2, updated_at = ?2 \
                 WHERE status = 'running'",
                params![error, now],
            )?;
            Ok(n)
        })
    }

    pub fn list_schedule_runs(
        &self,
        project_id: Option<&str>,
        mode: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let mut sql = String::from("SELECT * FROM production_schedule_runs WHERE 1=1");
            let mut binds: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(pid) = project_id.filter(|s| !s.is_empty()) {
                sql.push_str(" AND project_id = ?");
                binds.push(rusqlite::types::Value::Text(pid.to_string()));
            }
            if let Some(m) = mode.filter(|s| !s.is_empty()) {
                sql.push_str(" AND mode = ?");
                binds.push(rusqlite::types::Value::Text(m.to_string()));
            }
            sql.push_str(" ORDER BY local_date DESC, created_at DESC, rowid DESC LIMIT ?");
            binds.push(rusqlite::types::Value::Integer(limit.max(1) as i64));
            let rows = query_rows_owned(conn, &sql, binds)?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn latest_schedule_run(
        &self,
        project_id: &str,
        mode: &str,
    ) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM production_schedule_runs \
                 WHERE project_id = ?1 AND mode = ?2 \
                 ORDER BY local_date DESC, created_at DESC, rowid DESC LIMIT 1",
                &[&project_id, &mode],
            )?
            .map(Value::Object))
        })
    }

    pub fn get_schedule_run_by_key(
        &self,
        project_id: &str,
        mode: &str,
        local_date: &str,
        trigger: &str,
    ) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM production_schedule_runs \
                 WHERE project_id = ?1 AND mode = ?2 AND local_date = ?3 AND trigger = ?4 \
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                &[&project_id, &mode, &local_date, &trigger],
            )?
            .map(Value::Object))
        })
    }

    // ── Jobs & Events ───────────────────────────────────────────────────────

    pub fn create_job(
        &self,
        episode_id: &str,
        kind: &str,
        priority: Option<i64>,
        resource: Option<&str>,
        dedupe_key: Option<&str>,
    ) -> DbResult<Value> {
        let job_id = new_uuid();
        let now = utc_now_py_iso();
        let prio = priority.unwrap_or(0);
        let res = resource.unwrap_or("");
        let msg = format!("Queued {kind} job");
        self.with_conn_mut(|conn| {
            if !row_exists(conn, "episodes", "id", episode_id)? {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO jobs(\
                     id, episode_id, kind, status, created_at, priority, resource, dedupe_key\
                 ) VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?7)",
                params![job_id, episode_id, kind, now, prio, res, dedupe_key],
            )?;
            tx.execute(
                "INSERT INTO job_events(id, job_id, level, message, created_at) \
                 VALUES (?1, ?2, 'info', ?3, ?4)",
                params![new_uuid(), job_id, msg, now],
            )?;
            let row = query_row_opt(&tx, "SELECT * FROM jobs WHERE id = ?1", &[&job_id])?
                .ok_or_else(|| DbError::NotFound(format!("job {job_id}")))?;
            tx.commit()?;
            Ok(map_job_row(row))
        })
    }

    pub fn get_job(&self, job_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(
                query_row_opt(conn, "SELECT * FROM jobs WHERE id = ?1", &[&job_id])?
                    .map(map_job_row),
            )
        })
    }

    pub fn list_jobs(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM jobs WHERE episode_id = ?1 ORDER BY created_at DESC, rowid DESC",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(map_job_row).collect())
        })
    }

    pub fn list_all_jobs(
        &self,
        status: Option<&str>,
        episode_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let statuses: Vec<String> = status
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        self.with_conn(|conn| {
            let mut clauses: Vec<String> = Vec::new();
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(ep_id) = episode_id.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(ep_id.to_string()));
                clauses.push(format!("j.episode_id = ?{}", values.len()));
            }
            if !statuses.is_empty() {
                let placeholders: Vec<String> = statuses
                    .iter()
                    .map(|s| {
                        values.push(rusqlite::types::Value::Text(s.clone()));
                        format!("?{}", values.len())
                    })
                    .collect();
                clauses.push(format!("j.status IN ({})", placeholders.join(", ")));
            }
            let where_sql = if clauses.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", clauses.join(" AND "))
            };
            values.push(rusqlite::types::Value::Integer(limit as i64));
            let sql = format!(
                "SELECT j.*, e.title AS episode_title, e.status AS episode_status \
                 FROM jobs j LEFT JOIN episodes e ON e.id = j.episode_id{where_sql} \
                 ORDER BY j.created_at DESC, j.rowid DESC LIMIT ?{}",
                values.len()
            );
            let rows = query_rows_owned(conn, &sql, values)?;
            Ok(rows.into_iter().map(map_job_row).collect())
        })
    }

    pub fn update_job(
        &self,
        job_id: &str,
        status: Option<&str>,
        progress: Option<i64>,
        error: Option<&str>,
        result: Option<&Value>,
    ) -> DbResult<Option<Value>> {
        let mut set_clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        let now = utc_now_py_iso();

        if let Some(st) = status {
            set_clauses.push(format!("status = ?{}", values.len() + 1));
            values.push(rusqlite::types::Value::Text(st.to_string()));
            if st == "running" {
                set_clauses.push(format!("started_at = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Text(now.clone()));
            }
            if matches!(st, "completed" | "failed" | "cancelled") {
                set_clauses.push(format!("finished_at = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Text(now));
            }
        }
        if let Some(p) = progress {
            set_clauses.push(format!("progress = ?{}", values.len() + 1));
            values.push(rusqlite::types::Value::Integer(p.clamp(0, 100)));
        }
        if let Some(err) = error {
            set_clauses.push(format!("error = ?{}", values.len() + 1));
            values.push(rusqlite::types::Value::Text(err.to_string()));
        }
        if let Some(res) = result {
            let serialized = serde_json::to_string(res)?;
            set_clauses.push(format!("result_json = ?{}", values.len() + 1));
            values.push(rusqlite::types::Value::Text(serialized));
        }
        if set_clauses.is_empty() {
            return self.get_job(job_id);
        }
        values.push(rusqlite::types::Value::Text(job_id.to_string()));
        let sql = format!(
            "UPDATE jobs SET {} WHERE id = ?{}",
            set_clauses.join(", "),
            values.len()
        );
        self.with_conn_mut(|conn| {
            conn.execute(&sql, params_from_iter(values))?;
            Ok(
                query_row_opt(conn, "SELECT * FROM jobs WHERE id = ?1", &[&job_id])?
                    .map(map_job_row),
            )
        })
    }

    pub fn add_job_event(&self, job_id: &str, level: &str, message: &str) -> DbResult<()> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO job_events(id, job_id, level, message, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![new_uuid(), job_id, level, message, now],
            )?;
            Ok(())
        })
    }

    pub fn list_job_events(&self, job_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM job_events WHERE job_id = ?1 ORDER BY created_at, rowid",
                &[&job_id],
            )?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn read_job_events_after_seq(
        &self,
        after_seq: i64,
        episode_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        let lim = limit.max(1) as i64;
        self.with_conn(|conn| {
            let rows = match episode_id.filter(|s| !s.is_empty()) {
                Some(ep_id) => query_rows(
                    conn,
                    "SELECT e.rowid AS seq, e.id, e.job_id, e.level, e.message, e.created_at, \
                     j.episode_id AS episode_id FROM job_events e \
                     LEFT JOIN jobs j ON j.id = e.job_id \
                     WHERE e.rowid > ?1 AND j.episode_id = ?2 \
                     ORDER BY e.rowid LIMIT ?3",
                    &[&after_seq, &ep_id, &lim],
                )?,
                None => query_rows(
                    conn,
                    "SELECT e.rowid AS seq, e.id, e.job_id, e.level, e.message, e.created_at, \
                     j.episode_id AS episode_id FROM job_events e \
                     LEFT JOIN jobs j ON j.id = e.job_id \
                     WHERE e.rowid > ?1 \
                     ORDER BY e.rowid LIMIT ?2",
                    &[&after_seq, &lim],
                )?,
            };
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn recent_job_events(
        &self,
        episode_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        let lim = limit.max(1) as i64;
        self.with_conn(|conn| {
            let mut rows = match episode_id.filter(|s| !s.is_empty()) {
                Some(ep_id) => query_rows(
                    conn,
                    "SELECT e.rowid AS seq, e.id, e.job_id, e.level, e.message, e.created_at, \
                     j.episode_id AS episode_id FROM job_events e \
                     LEFT JOIN jobs j ON j.id = e.job_id \
                     WHERE j.episode_id = ?1 \
                     ORDER BY e.rowid DESC LIMIT ?2",
                    &[&ep_id, &lim],
                )?,
                None => query_rows(
                    conn,
                    "SELECT e.rowid AS seq, e.id, e.job_id, e.level, e.message, e.created_at, \
                     j.episode_id AS episode_id FROM job_events e \
                     LEFT JOIN jobs j ON j.id = e.job_id \
                     ORDER BY e.rowid DESC LIMIT ?1",
                    &[&lim],
                )?,
            };
            rows.reverse();
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn current_job_event_seq(&self, episode_id: Option<&str>) -> DbResult<i64> {
        self.with_conn(|conn| {
            let seq: i64 = match episode_id.filter(|s| !s.is_empty()) {
                Some(ep_id) => conn.query_row(
                    "SELECT COALESCE(MAX(e.rowid), 0) FROM job_events e \
                     LEFT JOIN jobs j ON j.id = e.job_id WHERE j.episode_id = ?1",
                    params![ep_id],
                    |r| r.get(0),
                )?,
                None => conn.query_row(
                    "SELECT COALESCE(MAX(e.rowid), 0) FROM job_events e \
                     LEFT JOIN jobs j ON j.id = e.job_id",
                    [],
                    |r| r.get(0),
                )?,
            };
            Ok(seq)
        })
    }

    pub fn claim_next_job(
        &self,
        worker_id: &str,
        resource: Option<&str>,
        lease_seconds: i64,
    ) -> DbResult<Option<Value>> {
        let now = Utc::now();
        let now_iso = format_py_iso(now);
        let lease_until = format_py_iso(now + Duration::seconds(lease_seconds));
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let job_id: Option<String> = match resource.filter(|s| !s.is_empty()) {
                Some(res) => tx
                    .query_row(
                        "SELECT id FROM jobs \
                         WHERE status = 'queued' \
                           AND (lease_until IS NULL OR lease_until = '' OR lease_until < ?1) \
                           AND resource = ?2 \
                         ORDER BY priority DESC, created_at ASC, rowid ASC LIMIT 1",
                        params![now_iso, res],
                        |r| r.get(0),
                    )
                    .ok(),
                None => tx
                    .query_row(
                        "SELECT id FROM jobs \
                         WHERE status = 'queued' \
                           AND (lease_until IS NULL OR lease_until = '' OR lease_until < ?1) \
                         ORDER BY priority DESC, created_at ASC, rowid ASC LIMIT 1",
                        params![now_iso],
                        |r| r.get(0),
                    )
                    .ok(),
            };
            let Some(job_id) = job_id else {
                return Ok(None);
            };
            let changed = tx.execute(
                "UPDATE jobs \
                 SET status = 'running', claimed_by = ?1, lease_until = ?2, \
                     attempts = attempts + 1, \
                     started_at = COALESCE(started_at, ?3) \
                 WHERE id = ?4 AND status = 'queued'",
                params![worker_id, lease_until, now_iso, job_id],
            )?;
            if changed != 1 {
                return Ok(None);
            }
            let row = query_row_opt(&tx, "SELECT * FROM jobs WHERE id = ?1", &[&job_id])?;
            tx.commit()?;
            Ok(row.map(map_job_row))
        })
    }

    pub fn claim_job_by_id(
        &self,
        job_id: &str,
        worker_id: &str,
        lease_seconds: i64,
    ) -> DbResult<Option<Value>> {
        let now = Utc::now();
        let now_iso = format_py_iso(now);
        let lease_until = format_py_iso(now + Duration::seconds(lease_seconds));
        self.with_conn_mut(|conn| {
            let changed = conn.execute(
                "UPDATE jobs \
                 SET status = 'running', claimed_by = ?1, lease_until = ?2, \
                     attempts = attempts + 1, \
                     started_at = COALESCE(started_at, ?3) \
                 WHERE id = ?4 AND status = 'queued'",
                params![worker_id, lease_until, now_iso, job_id],
            )?;
            if changed != 1 {
                return Ok(None);
            }
            Ok(
                query_row_opt(conn, "SELECT * FROM jobs WHERE id = ?1", &[&job_id])?
                    .map(map_job_row),
            )
        })
    }

    pub fn reclaim_expired_job_leases(&self, max_attempts: i64) -> DbResult<usize> {
        let now_iso = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let requeued = tx.execute(
                "UPDATE jobs \
                 SET status = 'queued', claimed_by = NULL, lease_until = NULL \
                 WHERE status = 'running' \
                   AND lease_until IS NOT NULL AND lease_until != '' \
                   AND lease_until < ?1 AND attempts < ?2",
                params![now_iso, max_attempts],
            )?;
            tx.execute(
                "UPDATE jobs \
                 SET status = 'failed', lease_until = NULL, \
                     error = CASE WHEN error = '' THEN 'lease_expired' ELSE error END \
                 WHERE status = 'running' \
                   AND lease_until IS NOT NULL AND lease_until != '' \
                   AND lease_until < ?1 AND attempts >= ?2",
                params![now_iso, max_attempts],
            )?;
            tx.commit()?;
            Ok(requeued)
        })
    }

    pub fn count_running_jobs_for_resources(
        &self,
        resources: &[&str],
        exclude_job_id: Option<&str>,
    ) -> DbResult<usize> {
        if resources.is_empty() {
            return Ok(0);
        }
        self.with_conn(|conn| {
            let mut values: Vec<rusqlite::types::Value> = resources
                .iter()
                .map(|r| rusqlite::types::Value::Text((*r).to_string()))
                .collect();
            let placeholders: Vec<String> = (1..=values.len()).map(|i| format!("?{i}")).collect();
            let mut sql = format!(
                "SELECT COUNT(*) FROM jobs WHERE status = 'running' AND resource IN ({})",
                placeholders.join(", ")
            );
            if let Some(ex) = exclude_job_id.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(ex.to_string()));
                sql.push_str(&format!(" AND id != ?{}", values.len()));
            }
            let count: i64 = conn.query_row(&sql, params_from_iter(values), |r| r.get(0))?;
            Ok(count.max(0) as usize)
        })
    }

    pub fn yield_episode_jobs_priority(
        &self,
        episode_id: &str,
        resource: &str,
        priority: i64,
    ) -> DbResult<usize> {
        self.with_conn_mut(|conn| {
            let changed = conn.execute(
                "UPDATE jobs SET priority = ?1 \
                 WHERE episode_id = ?2 AND resource = ?3 AND status = 'queued'",
                params![priority, episode_id, resource],
            )?;
            Ok(changed)
        })
    }

    // ── Assets ──────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_asset(
        &self,
        episode_id: &str,
        kind: &str,
        label: &str,
        path: &str,
        scene_number: Option<i64>,
        prompt: &str,
        status: &str,
        metadata: Option<&Value>,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let meta_json = match metadata {
            Some(m) => serde_json::to_string(m)?,
            None => "{}".to_string(),
        };
        let status_val = if status.is_empty() { "ready" } else { status };
        self.with_conn_mut(|conn| {
            let existing: Option<String> = conn
                .query_row(
                    "SELECT id FROM assets \
                     WHERE episode_id = ?1 AND kind = ?2 AND label = ?3 \
                       AND ((scene_number IS NULL AND ?4 IS NULL) OR scene_number = ?4)",
                    params![episode_id, kind, label, scene_number],
                    |r| r.get(0),
                )
                .ok();
            let asset_id = match existing {
                None => {
                    let id = new_uuid();
                    conn.execute(
                        "INSERT INTO assets(\
                             id, episode_id, kind, scene_number, label, path, prompt, \
                             status, metadata_json, created_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            id,
                            episode_id,
                            kind,
                            scene_number,
                            label,
                            path,
                            prompt,
                            status_val,
                            meta_json,
                            now,
                        ],
                    )?;
                    id
                }
                Some(id) => {
                    conn.execute(
                        "UPDATE assets \
                         SET path = ?1, prompt = ?2, status = ?3, metadata_json = ?4 \
                         WHERE id = ?5",
                        params![path, prompt, status_val, meta_json, id],
                    )?;
                    id
                }
            };
            query_row_opt(conn, "SELECT * FROM assets WHERE id = ?1", &[&asset_id])?
                .map(Value::Object)
                .ok_or_else(|| DbError::NotFound(format!("asset {asset_id}")))
        })
    }

    pub fn list_assets(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM assets WHERE episode_id = ?1 ORDER BY kind, scene_number, label",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    // ── Starting Frames ─────────────────────────────────────────────────────

    pub fn list_starting_frames(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM starting_frames WHERE episode_id = ?1 ORDER BY scene_number",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn starting_frame_paths(&self, episode_id: &str) -> DbResult<BTreeMap<i64, String>> {
        let frames = self.list_starting_frames(episode_id)?;
        let mut out = BTreeMap::new();
        for frame in frames {
            let path = frame
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !path.is_empty() {
                if let Some(num) = frame.get("scene_number").and_then(Value::as_i64) {
                    out.insert(num, path.to_string());
                }
            }
        }
        Ok(out)
    }

    pub fn get_starting_frame(&self, frame_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM starting_frames WHERE id = ?1",
                &[&frame_id],
            )?
            .map(Value::Object))
        })
    }

    /// Approve a starting frame by `(episode_id, scene_number)`.
    pub fn approve_starting_frame(&self, episode_id: &str, scene_number: i64) -> DbResult<Value> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let updated = conn.execute(
                "UPDATE starting_frames \
                 SET status = 'approved', approved_at = ?1, updated_at = ?1 \
                 WHERE episode_id = ?2 AND scene_number = ?3 AND kind = 'starting_frame'",
                params![now, episode_id, scene_number],
            )?;
            if updated == 0 {
                return Err(DbError::NotFound(format!(
                    "starting_frame episode={episode_id} scene={scene_number}"
                )));
            }
            query_row_opt(
                conn,
                "SELECT * FROM starting_frames \
                 WHERE episode_id = ?1 AND scene_number = ?2 AND kind = 'starting_frame'",
                params![episode_id, scene_number],
            )?
            .map(Value::Object)
            .ok_or_else(|| {
                DbError::NotFound(format!(
                    "starting_frame episode={episode_id} scene={scene_number}"
                ))
            })
        })
    }

    /// Reject a starting frame by `(episode_id, scene_number)`, marking it `regenerated`
    /// and incrementing `regeneration_count`.
    pub fn reject_starting_frame(&self, episode_id: &str, scene_number: i64) -> DbResult<Value> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let updated = conn.execute(
                "UPDATE starting_frames \
                 SET status = 'regenerated', regeneration_count = regeneration_count + 1, \
                     approved_at = NULL, updated_at = ?1 \
                 WHERE episode_id = ?2 AND scene_number = ?3 AND kind = 'starting_frame'",
                params![now, episode_id, scene_number],
            )?;
            if updated == 0 {
                return Err(DbError::NotFound(format!(
                    "starting_frame episode={episode_id} scene={scene_number}"
                )));
            }
            query_row_opt(
                conn,
                "SELECT * FROM starting_frames \
                 WHERE episode_id = ?1 AND scene_number = ?2 AND kind = 'starting_frame'",
                params![episode_id, scene_number],
            )?
            .map(Value::Object)
            .ok_or_else(|| {
                DbError::NotFound(format!(
                    "starting_frame episode={episode_id} scene={scene_number}"
                ))
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_starting_frame(
        &self,
        episode_id: &str,
        scene_number: i64,
        path: &str,
        prompt: &str,
        provider: &str,
        model: &str,
        status: &str,
        metadata: Option<&Value>,
        submitted_by: &str,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let mut payload = match metadata.and_then(Value::as_object) {
            Some(obj) => obj.clone(),
            None => Map::new(),
        };
        payload
            .entry("submitted_by".to_string())
            .or_insert_with(|| Value::String(submitted_by.to_string()));
        let meta_json = serde_json::to_string(&Value::Object(payload))?;
        let status_val = if status.is_empty() {
            "generated"
        } else {
            status
        };

        self.with_conn_mut(|conn| {
            let existing: Option<String> = conn
                .query_row(
                    "SELECT id FROM starting_frames \
                     WHERE episode_id = ?1 AND scene_number = ?2 AND kind = 'starting_frame'",
                    params![episode_id, scene_number],
                    |r| r.get(0),
                )
                .ok();
            let frame_id = match existing {
                None => {
                    let id = new_uuid();
                    conn.execute(
                        "INSERT INTO starting_frames(\
                             id, episode_id, scene_number, kind, path, prompt, provider, model, \
                             status, regeneration_count, metadata_json, created_at, updated_at\
                         ) VALUES (?1, ?2, ?3, 'starting_frame', ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?11)",
                        params![
                            id,
                            episode_id,
                            scene_number,
                            path,
                            prompt,
                            provider,
                            model,
                            status_val,
                            meta_json,
                            now,
                            now,
                        ],
                    )?;
                    id
                }
                Some(id) => {
                    conn.execute(
                        "UPDATE starting_frames \
                         SET path = ?1, prompt = ?2, provider = ?3, model = ?4, status = ?5, \
                             metadata_json = ?6, updated_at = ?7 \
                         WHERE id = ?8",
                        params![path, prompt, provider, model, status_val, meta_json, now, id],
                    )?;
                    id
                }
            };
            query_row_opt(
                conn,
                "SELECT * FROM starting_frames WHERE id = ?1",
                &[&frame_id],
            )?
            .map(Value::Object)
            .ok_or_else(|| DbError::NotFound(format!("starting_frame {frame_id}")))
        })
    }

    pub fn get_starting_frame_status(&self, episode_id: &str) -> DbResult<Value> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT scene_number, status FROM starting_frames \
                 WHERE episode_id = ?1 ORDER BY scene_number",
            )?;
            let rows: Vec<(i64, String)> = stmt
                .query_map(params![episode_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            let total = rows.len();
            let mut approved = 0usize;
            let mut generated = 0usize;
            let mut failed = 0usize;
            let mut never = 0usize;
            let mut unapproved_scenes: Vec<i64> = Vec::new();
            for (scene_number, st) in rows {
                match st.as_str() {
                    "approved" => approved += 1,
                    "generated" => generated += 1,
                    "failed" | "regenerated" => failed += 1,
                    "never_generated" | "pending" => never += 1,
                    _ => {}
                }
                if st != "approved" {
                    unapproved_scenes.push(scene_number);
                }
            }
            let all_approved = total > 0 && approved == total;
            Ok(json!({
                "approved": approved,
                "generated": generated,
                "failed": failed,
                "never": never,
                "total": total,
                "unapproved_scenes": unapproved_scenes,
                "all_approved": all_approved,
            }))
        })
    }

    pub fn are_all_starting_frames_approved(&self, episode_id: &str) -> DbResult<bool> {
        let status = self.get_starting_frame_status(episode_id)?;
        Ok(status
            .get("all_approved")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    // ── Scene Specs ─────────────────────────────────────────────────────────

    pub fn upsert_spec(
        &self,
        episode_id: &str,
        scene_number: i64,
        spec: &Value,
        template: &str,
    ) -> DbResult<Value> {
        if scene_number < 1 {
            return Err(DbError::InvalidInput(format!(
                "scene_number must be >= 1, got {scene_number}"
            )));
        }
        if !spec.is_object() {
            return Err(DbError::InvalidInput(
                "spec_json must decode to a JSON object".to_string(),
            ));
        }
        let serialized = serde_json::to_string(spec)?;
        let template_str = template.trim();
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            if !row_exists(conn, "episodes", "id", episode_id)? {
                return Err(DbError::NotFound(format!("Episode does not exist: {episode_id}")));
            }
            let existing: Option<String> = conn
                .query_row(
                    "SELECT id FROM scene_specs WHERE episode_id = ?1 AND scene_number = ?2",
                    params![episode_id, scene_number],
                    |r| r.get(0),
                )
                .ok();
            let spec_id = match existing {
                None => {
                    let id = new_uuid();
                    conn.execute(
                        "INSERT INTO scene_specs(\
                             id, episode_id, scene_number, spec_json, template, created_at, updated_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![id, episode_id, scene_number, serialized, template_str, now, now],
                    )?;
                    id
                }
                Some(id) => {
                    conn.execute(
                        "UPDATE scene_specs \
                         SET spec_json = ?1, template = ?2, updated_at = ?3 \
                         WHERE id = ?4",
                        params![serialized, template_str, now, id],
                    )?;
                    id
                }
            };
            let row = query_row_opt(conn, "SELECT * FROM scene_specs WHERE id = ?1", &[&spec_id])?
                .ok_or_else(|| DbError::NotFound(format!("scene_spec {spec_id}")))?;
            Ok(map_spec_row(row))
        })
    }

    pub fn get_spec(&self, episode_id: &str, scene_number: i64) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM scene_specs WHERE episode_id = ?1 AND scene_number = ?2",
                &[&episode_id, &scene_number],
            )?
            .map(map_spec_row))
        })
    }

    pub fn list_specs(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM scene_specs WHERE episode_id = ?1 ORDER BY scene_number ASC",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(map_spec_row).collect())
        })
    }

    // ── Rule Findings ───────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn save_rule_finding(
        &self,
        rule_id: &str,
        severity: &str,
        message: &str,
        stage: &str,
        scope: &str,
        episode_id: &str,
        job_id: &str,
        evidence: Option<&Value>,
    ) -> DbResult<Value> {
        let finding_id = new_uuid();
        let evidence_json = match evidence {
            Some(ev) => serde_json::to_string(ev)?,
            None => "{}".to_string(),
        };
        let created_at = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO rule_findings(\
                     id, rule_id, severity, stage, scope, episode_id, job_id, \
                     message, evidence_json, created_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    finding_id,
                    rule_id,
                    severity,
                    stage,
                    scope,
                    episode_id,
                    job_id,
                    message,
                    evidence_json,
                    created_at,
                ],
            )?;
            Ok(json!({
                "id": finding_id,
                "rule_id": rule_id,
                "severity": severity,
                "stage": stage,
                "scope": scope,
                "episode_id": episode_id,
                "job_id": job_id,
                "message": message,
                "evidence_json": evidence_json,
                "created_at": created_at,
            }))
        })
    }

    pub fn list_rule_findings(
        &self,
        episode_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = limit as i64;
        self.with_conn(|conn| {
            let rows = match episode_id.filter(|s| !s.is_empty()) {
                Some(ep_id) => query_rows(
                    conn,
                    "SELECT * FROM rule_findings WHERE episode_id = ?1 \
                     ORDER BY created_at DESC, rowid DESC LIMIT ?2",
                    &[&ep_id, &lim],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM rule_findings ORDER BY created_at DESC, rowid DESC LIMIT ?1",
                    &[&lim],
                )?,
            };
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    // ── LLM Call Traces ─────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn record_llm_call(
        &self,
        episode_id: &str,
        step: &str,
        provider: &str,
        model: &str,
        modality: &str,
        request: &Value,
        response: Option<&Value>,
        parsed: Option<&Value>,
        error: &str,
        duration_ms: i64,
        project_id: &str,
    ) -> DbResult<Value> {
        let trace_id = new_uuid();
        let now = utc_now_py_iso();
        let request_json = serde_json::to_string(request)?;
        let response_json = match response {
            Some(v) => serde_json::to_string(v)?,
            None => String::new(),
        };
        let parsed_json = match parsed {
            Some(v) => serde_json::to_string(v)?,
            None => String::new(),
        };
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO llm_call_traces(\
                     id, episode_id, project_id, step, provider, model, modality, \
                     request_json, response_json, parsed_json, error, duration_ms, created_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    trace_id,
                    episode_id,
                    project_id,
                    step,
                    provider,
                    model,
                    modality,
                    request_json,
                    response_json,
                    parsed_json,
                    error,
                    duration_ms,
                    now,
                ],
            )?;
            query_row_opt(
                conn,
                "SELECT * FROM llm_call_traces WHERE id = ?1",
                &[&trace_id],
            )?
            .map(Value::Object)
            .ok_or_else(|| DbError::NotFound(format!("llm_call_trace {trace_id}")))
        })
    }

    pub fn list_llm_calls(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM llm_call_traces WHERE episode_id = ?1 \
                 ORDER BY created_at DESC, rowid DESC",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    pub fn list_llm_call_traces(
        &self,
        episode_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = limit as i64;
        self.with_conn(|conn| {
            let rows = match episode_id.filter(|s| !s.is_empty()) {
                Some(ep_id) => query_rows(
                    conn,
                    "SELECT * FROM llm_call_traces WHERE episode_id = ?1 \
                     ORDER BY created_at DESC, rowid DESC LIMIT ?2",
                    &[&ep_id, &lim],
                )?,
                None => query_rows(
                    conn,
                    // `created_at` is stored after multi-MB `request_json`/`response_json` blobs,
                    // so ordering by `rowid DESC` avoids scanning 5.7 GB of overflow pages.
                    "SELECT * FROM llm_call_traces ORDER BY rowid DESC LIMIT ?1",
                    &[&lim],
                )?,
            };
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    // ── Providers ───────────────────────────────────────────────────────────

    pub fn upsert_provider(
        &self,
        id: Option<&str>,
        name: &str,
        kind: &str,
        enabled: bool,
        config: Option<&Value>,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let config_json = match config {
            Some(c) => serde_json::to_string(c)?,
            None => "{}".to_string(),
        };
        let enabled_i = i64::from(enabled);
        let provider_id = id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(new_uuid);
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO providers(id, name, kind, enabled, config_json, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(id) DO UPDATE SET \
                     name = excluded.name, \
                     kind = excluded.kind, \
                     enabled = excluded.enabled, \
                     config_json = excluded.config_json, \
                     updated_at = excluded.updated_at",
                params![provider_id, name.trim(), kind.trim(), enabled_i, config_json, now, now],
            )?;
            query_row_opt(conn, "SELECT * FROM providers WHERE id = ?1", &[&provider_id])?
                .map(Value::Object)
                .ok_or_else(|| DbError::NotFound(format!("provider {provider_id}")))
        })
    }

    pub fn get_provider(&self, provider_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM providers WHERE id = ?1",
                &[&provider_id],
            )?
            .map(Value::Object))
        })
    }

    pub fn list_providers(&self) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(conn, "SELECT * FROM providers ORDER BY name ASC", &[])?;
            Ok(rows.into_iter().map(Value::Object).collect())
        })
    }

    // ── Control Flags & Kill Switch ─────────────────────────────────────────

    pub fn get_control_flag(&self, name: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM control_flags WHERE name = ?1",
                &[&name],
            )?
            .map(Value::Object))
        })
    }

    pub fn set_control_flag(&self, name: &str, value: &str, reason: &str) -> DbResult<Value> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "control flag name must not be empty".to_string(),
            ));
        }
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO control_flags(name, value, reason, updated_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(name) DO UPDATE SET \
                     value = excluded.value, \
                     reason = excluded.reason, \
                     updated_at = excluded.updated_at",
                params![clean, value, reason, now],
            )?;
            query_row_opt(
                conn,
                "SELECT * FROM control_flags WHERE name = ?1",
                &[&clean],
            )?
            .map(Value::Object)
            .ok_or_else(|| DbError::NotFound(format!("control_flag {clean}")))
        })
    }

    pub fn delete_control_flag(&self, name: &str) -> DbResult<bool> {
        self.with_conn_mut(|conn| {
            let changed =
                conn.execute("DELETE FROM control_flags WHERE name = ?1", params![name])?;
            Ok(changed > 0)
        })
    }

    /// Persist the global cross-process kill switch state.
    pub fn set_kill_switch(&self, active: bool, reason: &str) -> DbResult<Value> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            if active {
                conn.execute(
                    "INSERT INTO control_flags(name, value, reason, updated_at) \
                     VALUES ('kill_switch', '1', ?1, ?2) \
                     ON CONFLICT(name) DO UPDATE SET \
                         value = '1', reason = excluded.reason, updated_at = excluded.updated_at",
                    params![reason, now],
                )?;
            } else {
                conn.execute("DELETE FROM control_flags WHERE name = 'kill_switch'", [])?;
            }
            read_kill_switch_from_conn(conn)
        })
    }

    /// Read global kill switch state with both `"active"` and `"enabled"` populated consistently.
    pub fn get_kill_switch(&self) -> DbResult<Value> {
        self.with_conn(read_kill_switch_from_conn)
    }
}

fn configure_writable(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

fn read_kill_switch_from_conn(conn: &Connection) -> DbResult<Value> {
    let row = query_row_opt(
        conn,
        "SELECT value, reason, updated_at FROM control_flags WHERE name = 'kill_switch'",
        &[],
    )?;
    match row {
        None => Ok(json!({
            "active": false,
            "enabled": false,
            "reason": "",
            "updated_at": "",
        })),
        Some(map) => {
            let active = map
                .get("value")
                .map(json_value_to_string)
                .is_some_and(|v| v == "1");
            let reason = map
                .get("reason")
                .map(json_value_to_string)
                .unwrap_or_default();
            let updated_at = map
                .get("updated_at")
                .map(json_value_to_string)
                .unwrap_or_default();
            Ok(json!({
                "active": active,
                "enabled": active,
                "reason": reason,
                "updated_at": updated_at,
            }))
        }
    }
}

pub(crate) fn new_uuid() -> String {
    Uuid::new_v4().to_string()
}

pub(crate) fn format_py_iso(dt: DateTime<Utc>) -> String {
    let s = dt.to_rfc3339_opts(SecondsFormat::Secs, false);
    if let Some(stripped) = s.strip_suffix('Z') {
        format!("{stripped}+00:00")
    } else {
        s
    }
}

pub(crate) fn row_exists(conn: &Connection, table: &str, column: &str, id: &str) -> DbResult<bool> {
    let sql = format!("SELECT 1 FROM {table} WHERE {column} = ?1 LIMIT 1");
    let found: Option<i64> = conn.query_row(&sql, params![id], |r| r.get(0)).optional()?;
    Ok(found.is_some())
}

pub(crate) fn sql_ref_to_json(val: ValueRef<'_>) -> Value {
    match val {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Number(Number::from(i)),
        ValueRef::Real(f) => Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::Array(
            bytes
                .iter()
                .map(|b| Value::Number(Number::from(*b)))
                .collect(),
        ),
    }
}

pub(crate) fn json_to_sql_value(val: &Value) -> rusqlite::types::Value {
    match val {
        Value::Null => rusqlite::types::Value::Null,
        Value::Bool(b) => rusqlite::types::Value::Integer(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                rusqlite::types::Value::Integer(i)
            } else if let Some(f) = n.as_f64() {
                rusqlite::types::Value::Real(f)
            } else {
                rusqlite::types::Value::Text(n.to_string())
            }
        }
        Value::String(s) => rusqlite::types::Value::Text(s.clone()),
        other => rusqlite::types::Value::Text(other.to_string()),
    }
}

pub(crate) fn json_value_to_string(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub(crate) fn parse_json_or(raw: Option<&str>, fallback: Value) -> Value {
    match raw {
        Some(s) if !s.is_empty() => serde_json::from_str(s).unwrap_or(fallback),
        _ => fallback,
    }
}

pub(crate) fn query_rows(
    conn: &Connection,
    sql: &str,
    bind: &[&dyn ToSql],
) -> DbResult<Vec<Map<String, Value>>> {
    let mut stmt = conn.prepare(sql)?;
    let col_names: Vec<String> = stmt
        .column_names()
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let iter = stmt.query_map(bind, |row| {
        let mut map = Map::with_capacity(col_names.len());
        for (i, name) in col_names.iter().enumerate() {
            let val = sql_ref_to_json(row.get_ref(i)?);
            map.insert(name.clone(), val);
        }
        Ok(map)
    })?;
    iter.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
}

pub(crate) fn query_rows_owned(
    conn: &Connection,
    sql: &str,
    bind: Vec<rusqlite::types::Value>,
) -> DbResult<Vec<Map<String, Value>>> {
    let mut stmt = conn.prepare(sql)?;
    let col_names: Vec<String> = stmt
        .column_names()
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let iter = stmt.query_map(params_from_iter(bind), |row| {
        let mut map = Map::with_capacity(col_names.len());
        for (i, name) in col_names.iter().enumerate() {
            let val = sql_ref_to_json(row.get_ref(i)?);
            map.insert(name.clone(), val);
        }
        Ok(map)
    })?;
    iter.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
}

pub(crate) fn query_row_opt(
    conn: &Connection,
    sql: &str,
    bind: &[&dyn ToSql],
) -> DbResult<Option<Map<String, Value>>> {
    let rows = query_rows(conn, sql, bind)?;
    Ok(rows.into_iter().next())
}

fn map_episode_row(mut row: Map<String, Value>) -> Value {
    let raw_sb = row
        .remove("storyboard_json")
        .map(|v| json_value_to_string(&v))
        .unwrap_or_default();
    let sb_src = if raw_sb.is_empty() { "[]" } else { &raw_sb };
    row.insert(
        "storyboard".to_string(),
        parse_json_or(Some(sb_src), json!([])),
    );

    let is_blocked_blank = row
        .get("blocked_reason")
        .map(json_value_to_string)
        .is_none_or(|s| s.trim().is_empty());
    if is_blocked_blank {
        row.remove("blocked_reason");
    }
    Value::Object(row)
}

fn map_manual_task(mut row: Map<String, Value>, conn: &Connection, _unused: Option<()>) -> Value {
    for key in ["expected_references_json", "required_roles_json", "confirmed_artifacts_json"] {
        let raw = row.remove(key).map(|v| json_value_to_string(&v)).unwrap_or_default();
        row.insert(key.trim_end_matches("_json").to_string(), parse_json_or(Some(&raw), json!([])));
    }
    let id = row.get("id").map(json_value_to_string).unwrap_or_default();
    let artifacts = query_rows(conn, "SELECT * FROM manual_artifacts WHERE task_id=?1 ORDER BY role", &[&id]).unwrap_or_default();
    row.insert("artifacts".into(), Value::Array(artifacts.into_iter().map(Value::Object).collect()));
    Value::Object(row)
}

fn map_job_row(mut row: Map<String, Value>) -> Value {
    let raw_res = row
        .remove("result_json")
        .map(|v| json_value_to_string(&v))
        .unwrap_or_default();
    let res_src = if raw_res.is_empty() { "{}" } else { &raw_res };
    row.insert(
        "result".to_string(),
        parse_json_or(Some(res_src), json!({})),
    );
    Value::Object(row)
}

fn map_spec_row(mut row: Map<String, Value>) -> Value {
    let raw_spec = row
        .get("spec_json")
        .map(json_value_to_string)
        .unwrap_or_default();
    let src = if raw_spec.is_empty() { "{}" } else { &raw_spec };
    row.insert("spec".to_string(), parse_json_or(Some(src), json!({})));
    Value::Object(row)
}

fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}
