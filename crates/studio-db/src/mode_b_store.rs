//! Mode B v2 persistence: casts, YouTube packages, multi-episode batches,
//! and persistent ACP sessions/events (`app/mode_b_store.py`).

use rusqlite::{params, params_from_iter, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use studio_core::domain::utc_now_py_iso;
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::repo::{
    json_to_sql_value, json_value_to_string, new_uuid, parse_json_or, query_row_opt, query_rows,
    sql_ref_to_json, StudioRepository,
};

const SERIES_MODES: &[&str] = &["serialized", "anthology"];
const APPROVAL_POLICIES: &[&str] = &["trusted_studio", "full_auto", "strict"];

/// Partial update payload for [`StudioRepository::save_episode_package`].
/// Matches Python keyword-arg merge semantics: empty/unset fields preserve existing values.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct EpisodePackageInput {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub chapters: Vec<Value>,
    #[serde(default)]
    pub srt_text: String,
    #[serde(default)]
    pub thumbnail_a_path: String,
    #[serde(default)]
    pub thumbnail_b_path: String,
    pub scheduled_for: Option<String>,
    pub publish_status: Option<String>,
}

impl StudioRepository {
    // ── episode_casts ───────────────────────────────────────────────────────

    pub fn save_episode_cast(&self, episode_id: &str, cast: &[Value]) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let cast_json = serde_json::to_string(cast)?;
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO episode_casts(episode_id, cast_json, updated_at) \
                 VALUES (?1, ?2, ?3) \
                 ON CONFLICT(episode_id) DO UPDATE SET \
                     cast_json = excluded.cast_json, \
                     updated_at = excluded.updated_at",
                params![episode_id, cast_json, now],
            )?;
            Ok(json!({
                "episode_id": episode_id,
                "cast": cast,
                "count": cast.len(),
                "updated_at": now,
            }))
        })
    }

    pub fn get_episode_cast(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT cast_json FROM episode_casts WHERE episode_id = ?1",
                    params![episode_id],
                    |r| r.get(0),
                )
                .ok();
            let Some(raw) = raw else {
                return Ok(Vec::new());
            };
            let parsed = parse_json_or(Some(&raw), json!([]));
            Ok(parsed.as_array().cloned().unwrap_or_default())
        })
    }

    // ── episode_packages ────────────────────────────────────────────────────

    pub fn save_episode_package(
        &self,
        episode_id: &str,
        input: &EpisodePackageInput,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let existing = fetch_package_conn(conn, episode_id)?;
            let next_title = pick_non_empty(&input.title, existing.as_ref(), "title");
            let next_desc = pick_non_empty(&input.description, existing.as_ref(), "description");
            let next_tags = if !input.tags.is_empty() {
                json!(input.tags)
            } else {
                existing
                    .as_ref()
                    .and_then(|v| v.get("tags").cloned())
                    .unwrap_or_else(|| json!([]))
            };
            let next_chapters = if !input.chapters.is_empty() {
                json!(input.chapters)
            } else {
                existing
                    .as_ref()
                    .and_then(|v| v.get("chapters").cloned())
                    .unwrap_or_else(|| json!([]))
            };
            let next_srt = pick_non_empty(&input.srt_text, existing.as_ref(), "srt_text");
            let next_thumb_a = pick_non_empty(
                &input.thumbnail_a_path,
                existing.as_ref(),
                "thumbnail_a_path",
            );
            let next_thumb_b = pick_non_empty(
                &input.thumbnail_b_path,
                existing.as_ref(),
                "thumbnail_b_path",
            );
            let next_sched = match &input.scheduled_for {
                Some(s) => s.clone(),
                None => existing
                    .as_ref()
                    .and_then(|v| v.get("scheduled_for"))
                    .map(json_value_to_string)
                    .unwrap_or_default(),
            };
            let next_status = match &input.publish_status {
                Some(s) => s.clone(),
                None => existing
                    .as_ref()
                    .and_then(|v| v.get("publish_status"))
                    .map(json_value_to_string)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "draft".to_string()),
            };
            let tags_json = serde_json::to_string(&next_tags)?;
            let chapters_json = serde_json::to_string(&next_chapters)?;
            conn.execute(
                "INSERT INTO episode_packages(\
                     episode_id, title, description, tags_json, chapters_json, \
                     srt_text, thumbnail_a_path, thumbnail_b_path, \
                     scheduled_for, publish_status, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                 ON CONFLICT(episode_id) DO UPDATE SET \
                     title = excluded.title, \
                     description = excluded.description, \
                     tags_json = excluded.tags_json, \
                     chapters_json = excluded.chapters_json, \
                     srt_text = excluded.srt_text, \
                     thumbnail_a_path = excluded.thumbnail_a_path, \
                     thumbnail_b_path = excluded.thumbnail_b_path, \
                     scheduled_for = excluded.scheduled_for, \
                     publish_status = excluded.publish_status, \
                     updated_at = excluded.updated_at",
                params![
                    episode_id,
                    next_title,
                    next_desc,
                    tags_json,
                    chapters_json,
                    next_srt,
                    next_thumb_a,
                    next_thumb_b,
                    next_sched,
                    next_status,
                    now,
                ],
            )?;
            fetch_package_conn(conn, episode_id)?
                .ok_or_else(|| DbError::NotFound(format!("episode_package {episode_id}")))
        })
    }

    pub fn get_episode_package(&self, episode_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| fetch_package_conn(conn, episode_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_publication(
        &self,
        episode_id: &str,
        platform: &str,
        platform_video_id: &str,
        url: &str,
        status: &str,
        publish_at: Option<&str>,
        studio_url: &str,
        metadata: Option<&Value>,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let mut pub_payload = match metadata.and_then(Value::as_object) {
            Some(m) => m.clone(),
            None => Map::new(),
        };
        let effective_studio_url = if !studio_url.is_empty() {
            studio_url.to_string()
        } else if !platform_video_id.is_empty() {
            format!("https://studio.youtube.com/video/{platform_video_id}/edit")
        } else {
            String::new()
        };
        let eff_platform = if platform.is_empty() {
            "youtube"
        } else {
            platform
        };
        let eff_status = if status.is_empty() {
            "scheduled"
        } else {
            status
        };

        pub_payload.insert("platform".to_string(), json!(eff_platform));
        pub_payload.insert("youtube_video_id".to_string(), json!(platform_video_id));
        pub_payload.insert("watch_url".to_string(), json!(url));
        pub_payload.insert("studio_url".to_string(), json!(effective_studio_url));
        pub_payload.insert("status".to_string(), json!(eff_status));
        pub_payload.insert("publish_at".to_string(), json!(publish_at));
        pub_payload.insert("recorded_at".to_string(), json!(now));
        let pub_json = serde_json::to_string(&Value::Object(pub_payload.clone()))?;

        self.with_conn_mut(|conn| {
            let existing = fetch_package_conn(conn, episode_id)?;
            let next_sched = match publish_at {
                Some(s) => s.to_string(),
                None => existing
                    .as_ref()
                    .and_then(|v| v.get("scheduled_for"))
                    .map(json_value_to_string)
                    .unwrap_or_default(),
            };
            let title = pub_payload
                .get("title")
                .map(json_value_to_string)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    existing
                        .as_ref()
                        .and_then(|v| v.get("title"))
                        .map(json_value_to_string)
                })
                .unwrap_or_default();
            let desc = existing
                .as_ref()
                .and_then(|v| v.get("description"))
                .map(json_value_to_string)
                .unwrap_or_default();
            let tags_json = serde_json::to_string(
                &existing
                    .as_ref()
                    .and_then(|v| v.get("tags").cloned())
                    .unwrap_or_else(|| json!([])),
            )?;
            let chapters_json = serde_json::to_string(
                &existing
                    .as_ref()
                    .and_then(|v| v.get("chapters").cloned())
                    .unwrap_or_else(|| json!([])),
            )?;
            let srt_text = existing
                .as_ref()
                .and_then(|v| v.get("srt_text"))
                .map(json_value_to_string)
                .unwrap_or_default();
            let thumb_a = existing
                .as_ref()
                .and_then(|v| v.get("thumbnail_a_path"))
                .map(json_value_to_string)
                .unwrap_or_default();
            let thumb_b = existing
                .as_ref()
                .and_then(|v| v.get("thumbnail_b_path"))
                .map(json_value_to_string)
                .unwrap_or_default();

            conn.execute(
                "INSERT INTO episode_packages(\
                     episode_id, title, description, tags_json, chapters_json, \
                     srt_text, thumbnail_a_path, thumbnail_b_path, \
                     scheduled_for, publish_status, publication_json, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
                 ON CONFLICT(episode_id) DO UPDATE SET \
                     scheduled_for = excluded.scheduled_for, \
                     publish_status = excluded.publish_status, \
                     publication_json = excluded.publication_json, \
                     updated_at = excluded.updated_at",
                params![
                    episode_id,
                    title,
                    desc,
                    tags_json,
                    chapters_json,
                    srt_text,
                    thumb_a,
                    thumb_b,
                    next_sched,
                    eff_status,
                    pub_json,
                    now,
                ],
            )?;
            fetch_package_conn(conn, episode_id)?
                .ok_or_else(|| DbError::NotFound(format!("episode_package {episode_id}")))
        })
    }

    // ── episode_batches ─────────────────────────────────────────────────────

    pub fn create_episode_batch(
        &self,
        project_id: &str,
        episode_ids: &[String],
        name: &str,
        production_mode: &str,
        series_mode: &str,
    ) -> DbResult<Value> {
        let mode = if series_mode.trim().is_empty() {
            "serialized".to_string()
        } else {
            series_mode.trim().to_lowercase()
        };
        if !SERIES_MODES.contains(&mode.as_str()) {
            return Err(DbError::InvalidInput(format!(
                "Invalid series_mode: '{series_mode}'. Expected one of {SERIES_MODES:?}"
            )));
        }
        let prod_mode = if production_mode.trim().is_empty() {
            "code".to_string()
        } else {
            production_mode.trim().to_lowercase()
        };
        let batch_name = if name.trim().is_empty() {
            format!("Batch ({} episodes)", episode_ids.len())
        } else {
            name.trim().to_string()
        };
        let batch_id = new_uuid();
        let now = utc_now_py_iso();
        let ids_json = serde_json::to_string(episode_ids)?;

        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO episode_batches(\
                     id, project_id, name, production_mode, series_mode, \
                     episode_ids_json, status, created_at, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?8)",
                params![batch_id, project_id, batch_name, prod_mode, mode, ids_json, now, now],
            )?;
            query_row_opt(
                conn,
                "SELECT * FROM episode_batches WHERE id = ?1",
                &[&batch_id],
            )?
            .map(map_batch_row)
            .ok_or_else(|| DbError::NotFound(format!("episode_batch {batch_id}")))
        })
    }

    pub fn get_episode_batch(&self, batch_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM episode_batches WHERE id = ?1",
                &[&batch_id],
            )?
            .map(map_batch_row))
        })
    }

    pub fn update_episode_batch_status(&self, batch_id: &str, status: &str) -> DbResult<()> {
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "UPDATE episode_batches SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![status.trim(), now, batch_id],
            )?;
            Ok(())
        })
    }

    pub fn list_episode_batches(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        let lim = limit.max(1) as i64;
        self.with_conn(|conn| {
            let rows = match project_id.filter(|s| !s.is_empty()) {
                Some(pid) => query_rows(
                    conn,
                    "SELECT * FROM episode_batches WHERE project_id = ?1 \
                     ORDER BY created_at DESC, rowid DESC LIMIT ?2",
                    &[&pid, &lim],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM episode_batches \
                     ORDER BY created_at DESC, rowid DESC LIMIT ?1",
                    &[&lim],
                )?,
            };
            Ok(rows.into_iter().map(map_batch_row).collect())
        })
    }

    // ── acp_sessions & acp_events ───────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn create_acp_session(
        &self,
        project_id: Option<&str>,
        episode_id: Option<&str>,
        role: &str,
        task_id: &str,
        title: &str,
        model: &str,
        approval_policy: &str,
        session_id: Option<&str>,
    ) -> DbResult<Value> {
        let policy = if approval_policy.trim().is_empty() {
            "trusted_studio".to_string()
        } else {
            approval_policy.trim().to_lowercase()
        };
        if !APPROVAL_POLICIES.contains(&policy.as_str()) {
            return Err(DbError::InvalidInput(format!(
                "Invalid approval_policy: '{approval_policy}'. Expected one of {APPROVAL_POLICIES:?}"
            )));
        }
        let sid = match session_id.filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => {
                let hex = Uuid::new_v4().simple().to_string();
                format!("acp_{}", &hex[..12])
            }
        };
        let eff_role = if role.trim().is_empty() {
            "orchestrator".to_string()
        } else {
            role.trim().to_lowercase()
        };
        let eff_title = if title.trim().is_empty() {
            "Orchestrator Session".to_string()
        } else {
            title.trim().to_string()
        };
        let eff_model = model.trim();
        let proj = project_id.filter(|s| !s.is_empty());
        let ep = episode_id.filter(|s| !s.is_empty());
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO acp_sessions(\
                     id, acp_session_id, project_id, episode_id, role, task_id, \
                     title, model, approval_policy, status, created_at, updated_at\
                 ) VALUES (?1, '', ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'starting', ?9, ?10)",
                params![sid, proj, ep, eff_role, task_id, eff_title, eff_model, policy, now, now],
            )?;
            query_row_opt(conn, "SELECT * FROM acp_sessions WHERE id = ?1", &[&sid])?
                .map(Value::Object)
                .ok_or_else(|| DbError::NotFound(format!("acp_session {sid}")))
        })
    }

    pub fn get_acp_session(&self, session_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM acp_sessions WHERE id = ?1",
                &[&session_id],
            )?
            .map(Value::Object))
        })
    }

    pub fn list_acp_sessions(
        &self,
        episode_id: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        let lim = limit.max(1) as i64;
        self.with_conn(|conn| {
            let mut clauses: Vec<String> = Vec::new();
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(eid) = episode_id.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(eid.to_string()));
                clauses.push(format!("episode_id = ?{}", values.len()));
            }
            if let Some(st) = status.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(st.to_string()));
                clauses.push(format!("status = ?{}", values.len()));
            }
            let where_sql = if clauses.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", clauses.join(" AND "))
            };
            values.push(rusqlite::types::Value::Integer(lim));
            let sql = format!(
                "SELECT * FROM acp_sessions{where_sql} ORDER BY updated_at DESC, rowid DESC LIMIT ?{}",
                values.len()
            );
            let mut stmt = conn.prepare(&sql)?;
            let col_names: Vec<String> = stmt.column_names().iter().map(|s| (*s).to_string()).collect();
            let rows = stmt
                .query_map(params_from_iter(values), |row| {
                    let mut map = Map::with_capacity(col_names.len());
                    for (i, name) in col_names.iter().enumerate() {
                        map.insert(name.clone(), sql_ref_to_json(row.get_ref(i)?));
                    }
                    Ok(Value::Object(map))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn update_acp_session(&self, session_id: &str, changes: &Value) -> DbResult<Option<Value>> {
        let Some(obj) = changes.as_object() else {
            return Err(DbError::InvalidInput(
                "acp session changes must be a JSON object".to_string(),
            ));
        };
        let mut set_clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        for key in [
            "acp_session_id",
            "episode_id",
            "project_id",
            "title",
            "model",
            "approval_policy",
            "status",
        ] {
            if let Some(val) = obj.get(key) {
                if !val.is_null() {
                    if key == "approval_policy" {
                        let policy = json_value_to_string(val).trim().to_lowercase();
                        if !APPROVAL_POLICIES.contains(&policy.as_str()) {
                            return Err(DbError::InvalidInput(format!(
                                "Invalid approval_policy: '{policy}'. Expected one of {APPROVAL_POLICIES:?}"
                            )));
                        }
                        set_clauses.push(format!("{key} = ?{}", values.len() + 1));
                        values.push(rusqlite::types::Value::Text(policy));
                    } else {
                        set_clauses.push(format!("{key} = ?{}", values.len() + 1));
                        values.push(json_to_sql_value(val));
                    }
                }
            }
        }
        if set_clauses.is_empty() {
            return self.get_acp_session(session_id);
        }
        let now = utc_now_py_iso();
        set_clauses.push(format!("updated_at = ?{}", values.len() + 1));
        values.push(rusqlite::types::Value::Text(now));
        values.push(rusqlite::types::Value::Text(session_id.to_string()));
        let sql = format!(
            "UPDATE acp_sessions SET {} WHERE id = ?{}",
            set_clauses.join(", "),
            values.len()
        );
        self.with_conn_mut(|conn| {
            conn.execute(&sql, params_from_iter(values))?;
            Ok(query_row_opt(
                conn,
                "SELECT * FROM acp_sessions WHERE id = ?1",
                &[&session_id],
            )?
            .map(Value::Object))
        })
    }

    pub fn append_acp_event(
        &self,
        session_id: &str,
        event_type: &str,
        payload: &Value,
        turn_id: &str,
    ) -> DbResult<Value> {
        let now = utc_now_py_iso();
        let payload_json = serde_json::to_string(payload)?;
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO acp_events(session_id, turn_id, event_type, payload_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![session_id, turn_id, event_type, payload_json, now],
            )?;
            let seq = conn.last_insert_rowid();
            Ok(json!({
                "seq": seq,
                "session_id": session_id,
                "turn_id": turn_id,
                "ts": now,
                "type": event_type,
                "payload": payload,
            }))
        })
    }

    pub fn list_acp_events(
        &self,
        session_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        let after = after_seq.max(0);
        let lim = limit.max(1) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT seq, session_id, turn_id, event_type, payload_json, created_at \
                 FROM acp_events \
                 WHERE session_id = ?1 AND seq > ?2 \
                 ORDER BY seq ASC \
                 LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![session_id, after, lim], |r| {
                    let seq: i64 = r.get(0)?;
                    let sid: String = r.get(1)?;
                    let turn_id: String = r.get(2)?;
                    let event_type: String = r.get(3)?;
                    let payload_json: String = r.get(4)?;
                    let created_at: String = r.get(5)?;
                    Ok(json!({
                        "seq": seq,
                        "session_id": sid,
                        "turn_id": turn_id,
                        "ts": created_at,
                        "type": event_type,
                        "payload": parse_json_or(Some(&payload_json), json!({})),
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }
}

fn fetch_package_conn(conn: &Connection, episode_id: &str) -> DbResult<Option<Value>> {
    let Some(row) = query_row_opt(
        conn,
        "SELECT * FROM episode_packages WHERE episode_id = ?1",
        &[&episode_id],
    )?
    else {
        return Ok(None);
    };
    let get_str = |k: &str| row.get(k).map(json_value_to_string).unwrap_or_default();
    let tags = parse_json_or(Some(&get_str("tags_json")), json!([]));
    let chapters = parse_json_or(Some(&get_str("chapters_json")), json!([]));
    let pub_raw = parse_json_or(Some(&get_str("publication_json")), json!({}));
    let publication = if pub_raw.is_object() {
        pub_raw
    } else {
        json!({})
    };
    Ok(Some(json!({
        "episode_id": get_str("episode_id"),
        "title": get_str("title"),
        "description": get_str("description"),
        "tags": tags,
        "chapters": chapters,
        "srt_text": get_str("srt_text"),
        "thumbnail_a_path": get_str("thumbnail_a_path"),
        "thumbnail_b_path": get_str("thumbnail_b_path"),
        "scheduled_for": get_str("scheduled_for"),
        "publish_status": get_str("publish_status"),
        "publication": publication,
        "updated_at": get_str("updated_at"),
    })))
}

fn pick_non_empty(candidate: &str, existing: Option<&Value>, field: &str) -> String {
    if !candidate.is_empty() {
        return candidate.to_string();
    }
    existing
        .and_then(|v| v.get(field))
        .map(json_value_to_string)
        .unwrap_or_default()
}

fn map_batch_row(row: Map<String, Value>) -> Value {
    let get_str = |k: &str| row.get(k).map(json_value_to_string).unwrap_or_default();
    let episode_ids = parse_json_or(Some(&get_str("episode_ids_json")), json!([]));
    json!({
        "id": get_str("id"),
        "project_id": get_str("project_id"),
        "name": get_str("name"),
        "production_mode": get_str("production_mode"),
        "series_mode": get_str("series_mode"),
        "episode_ids": episode_ids,
        "status": get_str("status"),
        "created_at": get_str("created_at"),
        "updated_at": get_str("updated_at"),
    })
}
