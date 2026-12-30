//! Character roster, append-only canon journal, and two-tier character digest (`app/character_memory.py`).

use std::collections::HashSet;

use rusqlite::{params, params_from_iter, Connection, TransactionBehavior};
use serde_json::{json, Map, Value};
use studio_core::domain::utc_now_py_iso;

use crate::error::{DbError, DbResult};
use crate::repo::{
    json_value_to_string, new_uuid, parse_json_or, query_row_opt, query_rows, row_exists,
    StudioRepository,
};

/// Design target roster size per project (D-80); reported, not enforced.
pub const TARGET_ROSTER_SIZE: usize = 12;

const DIGEST_STATUSES: &[&str] = &["current", "superseded"];
const DIGEST_FIELDS: &[&str] = &["event", "cause", "outcome", "where"];

impl StudioRepository {
    /// Insert or update a character by `(project_id, name)`, enforcing I-16 single protagonist
    /// and single primary antagonist per project.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_character(
        &self,
        project_id: &str,
        name: &str,
        profile: &str,
        relationships: &Value,
        is_protagonist: bool,
        is_primary_antagonist: bool,
        image_asset_id: Option<&str>,
    ) -> DbResult<Value> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(DbError::InvalidInput(
                "Character name must not be empty".to_string(),
            ));
        }
        let parsed_rels = parse_relationships(relationships)?;
        let rels_json = serde_json::to_string(&parsed_rels)?;
        let clean_profile = profile.trim();
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            if !row_exists(conn, "projects", "id", project_id)? {
                return Err(DbError::NotFound(format!(
                    "Project does not exist: {project_id}"
                )));
            }
            let existing: Option<String> = conn
                .query_row(
                    "SELECT id FROM characters WHERE project_id = ?1 AND name = ?2",
                    params![project_id, clean_name],
                    |r| r.get(0),
                )
                .ok();
            assert_unique_roles(
                conn,
                project_id,
                is_protagonist,
                is_primary_antagonist,
                existing.as_deref(),
            )?;
            let char_id = match existing {
                None => {
                    let id = new_uuid();
                    conn.execute(
                        "INSERT INTO characters(\
                             id, project_id, name, profile, relationships_json, \
                             is_protagonist, is_primary_antagonist, image_asset_id, \
                             created_at, updated_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            id,
                            project_id,
                            clean_name,
                            clean_profile,
                            rels_json,
                            i64::from(is_protagonist),
                            i64::from(is_primary_antagonist),
                            image_asset_id,
                            now,
                            now,
                        ],
                    )?;
                    id
                }
                Some(id) => {
                    conn.execute(
                        "UPDATE characters \
                         SET profile = ?1, relationships_json = ?2, \
                             is_protagonist = ?3, is_primary_antagonist = ?4, \
                             image_asset_id = ?5, updated_at = ?6 \
                         WHERE id = ?7",
                        params![
                            clean_profile,
                            rels_json,
                            i64::from(is_protagonist),
                            i64::from(is_primary_antagonist),
                            image_asset_id,
                            now,
                            id,
                        ],
                    )?;
                    id
                }
            };
            let row = query_row_opt(conn, "SELECT * FROM characters WHERE id = ?1", &[&char_id])?
                .ok_or_else(|| DbError::NotFound(format!("character {char_id}")))?;
            Ok(map_character_row(row))
        })
    }

    /// List characters ordered protagonist-first, optionally filtered to one project.
    pub fn list_characters(&self, project_id: Option<&str>) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = match project_id.filter(|s| !s.is_empty()) {
                Some(pid) => query_rows(
                    conn,
                    "SELECT * FROM characters WHERE project_id = ?1 \
                     ORDER BY is_protagonist DESC, is_primary_antagonist DESC, name",
                    &[&pid],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM characters \
                     ORDER BY is_protagonist DESC, is_primary_antagonist DESC, name",
                    &[],
                )?,
            };
            Ok(rows.into_iter().map(map_character_row).collect())
        })
    }

    pub fn get_character(&self, character_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM characters WHERE id = ?1",
                &[&character_id],
            )?
            .map(map_character_row))
        })
    }

    /// Patch mutable character fields. Unknown keys are ignored; returns `None` if missing.
    pub fn update_character(&self, character_id: &str, changes: &Value) -> DbResult<Option<Value>> {
        let Some(obj) = changes.as_object() else {
            return Err(DbError::InvalidInput(
                "character changes must be a JSON object".to_string(),
            ));
        };
        self.with_conn_mut(|conn| {
            let Some(existing) = query_row_opt(
                conn,
                "SELECT * FROM characters WHERE id = ?1",
                &[&character_id],
            )?
            else {
                return Ok(None);
            };
            let project_id = existing
                .get("project_id")
                .map(json_value_to_string)
                .unwrap_or_default();
            let curr_protag = existing
                .get("is_protagonist")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                != 0;
            let curr_antag = existing
                .get("is_primary_antagonist")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                != 0;

            let mut set_clauses: Vec<String> = Vec::new();
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            let mut next_name: Option<String> = None;
            let mut next_protag = curr_protag;
            let mut next_antag = curr_antag;

            if let Some(val) = obj.get("name") {
                let clean = json_value_to_string(val).trim().to_string();
                if clean.is_empty() {
                    return Err(DbError::InvalidInput(
                        "Character name must not be empty".to_string(),
                    ));
                }
                next_name = Some(clean.clone());
                set_clauses.push(format!("name = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Text(clean));
            }
            if let Some(val) = obj.get("profile") {
                let clean = json_value_to_string(val).trim().to_string();
                set_clauses.push(format!("profile = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Text(clean));
            }
            if let Some(val) = obj.get("relationships_json") {
                let parsed = parse_relationships(val)?;
                let serialized = serde_json::to_string(&parsed)?;
                set_clauses.push(format!("relationships_json = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Text(serialized));
            }
            if let Some(val) = obj.get("image_asset_id") {
                let sql_val = if val.is_null() {
                    rusqlite::types::Value::Null
                } else {
                    rusqlite::types::Value::Text(json_value_to_string(val))
                };
                set_clauses.push(format!("image_asset_id = ?{}", values.len() + 1));
                values.push(sql_val);
            }
            if let Some(val) = obj.get("is_protagonist") {
                next_protag = json_truthy(val);
                set_clauses.push(format!("is_protagonist = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Integer(i64::from(next_protag)));
            }
            if let Some(val) = obj.get("is_primary_antagonist") {
                next_antag = json_truthy(val);
                set_clauses.push(format!("is_primary_antagonist = ?{}", values.len() + 1));
                values.push(rusqlite::types::Value::Integer(i64::from(next_antag)));
            }

            if set_clauses.is_empty() {
                return Ok(Some(map_character_row(existing)));
            }
            if let Some(ref name) = next_name {
                assert_name_available(conn, &project_id, name, Some(character_id))?;
            }
            if obj.contains_key("is_protagonist") || obj.contains_key("is_primary_antagonist") {
                assert_unique_roles(
                    conn,
                    &project_id,
                    next_protag,
                    next_antag,
                    Some(character_id),
                )?;
            }

            let now = utc_now_py_iso();
            set_clauses.push(format!("updated_at = ?{}", values.len() + 1));
            values.push(rusqlite::types::Value::Text(now));
            values.push(rusqlite::types::Value::Text(character_id.to_string()));
            let sql = format!(
                "UPDATE characters SET {} WHERE id = ?{}",
                set_clauses.join(", "),
                values.len()
            );
            conn.execute(&sql, params_from_iter(values))?;
            Ok(query_row_opt(
                conn,
                "SELECT * FROM characters WHERE id = ?1",
                &[&character_id],
            )?
            .map(map_character_row))
        })
    }

    /// Summarize a project roster against the 12-character target (D-80).
    pub fn roster_summary(&self, project_id: &str) -> DbResult<Value> {
        let roster = self.list_characters(Some(project_id))?;
        let protagonists = roster
            .iter()
            .filter(|c| c.get("is_protagonist").and_then(Value::as_i64).unwrap_or(0) != 0)
            .count();
        let antagonists = roster
            .iter()
            .filter(|c| {
                c.get("is_primary_antagonist")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    != 0
            })
            .count();
        let total = roster.len();
        Ok(json!({
            "project_id": project_id,
            "total": total,
            "protagonists": protagonists,
            "antagonists": antagonists,
            "supporting": total.saturating_sub(protagonists + antagonists),
            "target_total": TARGET_ROSTER_SIZE,
            "meets_target": total >= TARGET_ROSTER_SIZE,
        }))
    }

    // ── Canon ───────────────────────────────────────────────────────────────

    /// Append canon entries for an episode. Append-only: existing rows are never updated.
    pub fn save_canon_entries(&self, episode_id: &str, entries: &[Value]) -> DbResult<Vec<Value>> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let project_id: Option<String> = tx
                .query_row(
                    "SELECT project_id FROM episodes WHERE id = ?1",
                    params![episode_id],
                    |r| r.get(0),
                )
                .ok();
            let Some(project_id) = project_id else {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            };

            let mut saved = Vec::with_capacity(entries.len());
            for entry in entries {
                let obj = entry.as_object().ok_or_else(|| {
                    DbError::InvalidInput("Each canon entry must be a JSON object".to_string())
                })?;
                let event = obj
                    .get("event")
                    .map(json_value_to_string)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if event.is_empty() {
                    return Err(DbError::InvalidInput(
                        "Canon entry requires a non-empty event".to_string(),
                    ));
                }
                let char_id = obj
                    .get("character_id")
                    .filter(|v| !v.is_null())
                    .map(json_value_to_string)
                    .filter(|s| !s.is_empty());
                if let Some(ref cid) = char_id {
                    assert_character_in_project(&tx, cid, &project_id)?;
                }
                let raw_kind = obj
                    .get("kind")
                    .map(json_value_to_string)
                    .unwrap_or_default();
                let kind = if raw_kind.trim().is_empty() {
                    "event".to_string()
                } else {
                    raw_kind.trim().to_string()
                };
                let cause = obj
                    .get("cause")
                    .map(json_value_to_string)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let outcome = obj
                    .get("outcome")
                    .map(json_value_to_string)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let where_text = obj
                    .get("where")
                    .map(json_value_to_string)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let scene_numbers = obj
                    .get("scene_numbers")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let scenes_json = serde_json::to_string(&Value::Array(scene_numbers))?;
                let canon_id = new_uuid();
                let now = utc_now_py_iso();
                tx.execute(
                    "INSERT INTO canon_entries(\
                         id, episode_id, project_id, character_id, kind, event, cause, \
                         outcome, where_text, scene_numbers_json, created_at\
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        canon_id,
                        episode_id,
                        project_id,
                        char_id,
                        kind,
                        event,
                        cause,
                        outcome,
                        where_text,
                        scenes_json,
                        now,
                    ],
                )?;
                let row = query_row_opt(
                    &tx,
                    "SELECT * FROM canon_entries WHERE id = ?1",
                    &[&canon_id],
                )?
                .ok_or_else(|| DbError::NotFound(format!("canon_entry {canon_id}")))?;
                saved.push(map_canon_row(row));
            }
            tx.commit()?;
            Ok(saved)
        })
    }

    pub fn get_canon_entry(&self, canon_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM canon_entries WHERE id = ?1",
                &[&canon_id],
            )?
            .map(map_canon_row))
        })
    }

    pub fn list_canon_entries(
        &self,
        episode_id: Option<&str>,
        character_id: Option<&str>,
    ) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let mut clauses: Vec<String> = Vec::new();
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(eid) = episode_id.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(eid.to_string()));
                clauses.push(format!("episode_id = ?{}", values.len()));
            }
            if let Some(cid) = character_id.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(cid.to_string()));
                clauses.push(format!("character_id = ?{}", values.len()));
            }
            let where_sql = if clauses.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", clauses.join(" AND "))
            };
            let sql = format!("SELECT * FROM canon_entries{where_sql} ORDER BY created_at, id");
            let mut stmt = conn.prepare(&sql)?;
            let col_names: Vec<String> = stmt
                .column_names()
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            let rows = stmt
                .query_map(params_from_iter(values), |row| {
                    let mut map = Map::with_capacity(col_names.len());
                    for (i, name) in col_names.iter().enumerate() {
                        map.insert(name.clone(), crate::repo::sql_ref_to_json(row.get_ref(i)?));
                    }
                    Ok(map)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows.into_iter().map(map_canon_row).collect())
        })
    }

    // ── Digest ──────────────────────────────────────────────────────────────

    /// Persist two-tier character digest entries for a published episode (I-14, I-15, I-17, D-85).
    pub fn save_character_digest(
        &self,
        episode_id: &str,
        entries: &[Value],
    ) -> DbResult<Vec<Value>> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let ep_info: Option<(String, String)> = tx
                .query_row(
                    "SELECT project_id, status FROM episodes WHERE id = ?1",
                    params![episode_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            let Some((project_id, ep_status)) = ep_info else {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            };
            if ep_status != "published" {
                return Err(DbError::InvalidTransition(format!(
                    "Character digest can only be written after the episode is published \
                     (episode {episode_id} is '{ep_status}')"
                )));
            }

            let mut saved = Vec::with_capacity(entries.len());
            for entry in entries {
                let obj = entry.as_object().ok_or_else(|| {
                    DbError::InvalidInput("Each digest entry must be a JSON object".to_string())
                })?;
                let mut field_vals = Vec::with_capacity(DIGEST_FIELDS.len());
                for field in DIGEST_FIELDS {
                    let text = obj
                        .get(*field)
                        .map(json_value_to_string)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if text.is_empty() {
                        return Err(DbError::InvalidInput(format!(
                            "Digest entry requires a non-empty '{field}' field (I-17)"
                        )));
                    }
                    field_vals.push(text);
                }
                let event = &field_vals[0];
                let cause = &field_vals[1];
                let outcome = &field_vals[2];
                let where_text = &field_vals[3];

                let character_id = obj
                    .get("character_id")
                    .map(json_value_to_string)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if character_id.is_empty() {
                    return Err(DbError::InvalidInput(
                        "Digest entry requires a character_id".to_string(),
                    ));
                }
                assert_character_in_project(&tx, &character_id, &project_id)?;

                let source_episode_ids: Vec<String> = obj
                    .get("source_episode_ids")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().map(json_value_to_string).collect())
                    .unwrap_or_default();
                let source_scene_numbers = parse_scene_numbers(obj.get("source_scene_numbers"))?;
                if source_scene_numbers.is_empty() {
                    return Err(DbError::InvalidInput(
                        "Digest entry requires non-empty source_scene_numbers to trace back to canon (I-14)"
                            .to_string(),
                    ));
                }
                if source_episode_ids.is_empty() {
                    return Err(DbError::InvalidInput(
                        "Digest entry requires non-empty source_episode_ids to trace back to canon (I-14)"
                            .to_string(),
                    ));
                }
                assert_canon_backed(
                    &tx,
                    &character_id,
                    episode_id,
                    &source_episode_ids,
                    &source_scene_numbers,
                )?;

                let now = utc_now_py_iso();
                let digest_id = new_uuid();
                tx.execute(
                    "UPDATE character_digest_entries \
                     SET status = 'superseded', updated_at = ?1 \
                     WHERE project_id = ?2 AND character_id = ?3 AND status = 'current' AND event = ?4",
                    params![now, project_id, character_id, event],
                )?;
                let src_eps_json = serde_json::to_string(&source_episode_ids)?;
                let src_scenes_json = serde_json::to_string(&source_scene_numbers)?;
                tx.execute(
                    "INSERT INTO character_digest_entries(\
                         id, project_id, character_id, episode_id, event, cause, outcome, \
                         where_text, status, source_episode_ids_json, \
                         source_scene_numbers_json, updated_at, created_at\
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'current', ?9, ?10, ?11, ?12)",
                    params![
                        digest_id,
                        project_id,
                        character_id,
                        episode_id,
                        event,
                        cause,
                        outcome,
                        where_text,
                        src_eps_json,
                        src_scenes_json,
                        now,
                        now,
                    ],
                )?;
                let row = query_row_opt(
                    &tx,
                    "SELECT * FROM character_digest_entries WHERE id = ?1",
                    &[&digest_id],
                )?
                .ok_or_else(|| DbError::NotFound(format!("digest_entry {digest_id}")))?;
                saved.push(map_digest_row(row));
            }
            tx.commit()?;
            Ok(saved)
        })
    }

    pub fn get_digest_entry(&self, digest_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM character_digest_entries WHERE id = ?1",
                &[&digest_id],
            )?
            .map(map_digest_row))
        })
    }

    pub fn get_character_digest(
        &self,
        project_id: &str,
        character_id: Option<&str>,
        status: &str,
    ) -> DbResult<Vec<Value>> {
        let effective_status = if status.is_empty() { "current" } else { status };
        if !DIGEST_STATUSES.contains(&effective_status) {
            return Err(DbError::InvalidInput(format!(
                "Unknown digest status: {effective_status}. Expected one of {DIGEST_STATUSES:?}"
            )));
        }
        self.with_conn(|conn| {
            let rows = match character_id.filter(|s| !s.is_empty()) {
                Some(cid) => query_rows(
                    conn,
                    "SELECT * FROM character_digest_entries \
                     WHERE project_id = ?1 AND status = ?2 AND character_id = ?3 \
                     ORDER BY created_at, id",
                    &[&project_id, &effective_status, &cid],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM character_digest_entries \
                     WHERE project_id = ?1 AND status = ?2 \
                     ORDER BY created_at, id",
                    &[&project_id, &effective_status],
                )?,
            };
            Ok(rows.into_iter().map(map_digest_row).collect())
        })
    }

    pub fn get_digest_entry_history(
        &self,
        character_id: &str,
        episode_id: Option<&str>,
        scene_numbers: Option<&[i64]>,
    ) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = match episode_id.filter(|s| !s.is_empty()) {
                Some(eid) => query_rows(
                    conn,
                    "SELECT * FROM character_digest_entries \
                     WHERE character_id = ?1 AND episode_id = ?2 \
                     ORDER BY created_at, id",
                    &[&character_id, &eid],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM character_digest_entries \
                     WHERE character_id = ?1 \
                     ORDER BY created_at, id",
                    &[&character_id],
                )?,
            };
            let entries: Vec<Value> = rows.into_iter().map(map_digest_row).collect();
            let Some(wanted_slice) = scene_numbers.filter(|s| !s.is_empty()) else {
                return Ok(entries);
            };
            let wanted: HashSet<i64> = wanted_slice.iter().copied().collect();
            Ok(entries
                .into_iter()
                .filter(|entry| {
                    entry
                        .get("source_scene_numbers")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter()
                                .filter_map(Value::as_i64)
                                .any(|n| wanted.contains(&n))
                        })
                })
                .collect())
        })
    }
}

fn parse_relationships(raw: &Value) -> DbResult<Map<String, Value>> {
    match raw {
        Value::Object(map) => Ok(map.clone()),
        Value::Null => Ok(Map::new()),
        Value::String(s) => {
            let src = if s.trim().is_empty() {
                "{}"
            } else {
                s.as_str()
            };
            let parsed: Value = serde_json::from_str(src).map_err(|_| {
                DbError::InvalidInput("relationships_json must be a JSON object".to_string())
            })?;
            match parsed {
                Value::Object(map) => Ok(map),
                _ => Err(DbError::InvalidInput(
                    "relationships_json must be a JSON object".to_string(),
                )),
            }
        }
        _ => Err(DbError::InvalidInput(
            "relationships_json must be a JSON object".to_string(),
        )),
    }
}

fn json_truthy(val: &Value) -> bool {
    match val {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        Value::String(s) => !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false"),
        _ => false,
    }
}

fn parse_scene_numbers(val: Option<&Value>) -> DbResult<Vec<i64>> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let num = match item {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
        .ok_or_else(|| {
            DbError::InvalidInput(format!(
                "Invalid scene number in source_scene_numbers: {item}"
            ))
        })?;
        out.push(num);
    }
    Ok(out)
}

fn assert_unique_roles(
    conn: &Connection,
    project_id: &str,
    is_protagonist: bool,
    is_primary_antagonist: bool,
    exclude_character_id: Option<&str>,
) -> DbResult<()> {
    if is_protagonist {
        assert_single_role(
            conn,
            project_id,
            "is_protagonist",
            "protagonist",
            exclude_character_id,
        )?;
    }
    if is_primary_antagonist {
        assert_single_role(
            conn,
            project_id,
            "is_primary_antagonist",
            "primary antagonist",
            exclude_character_id,
        )?;
    }
    Ok(())
}

fn assert_single_role(
    conn: &Connection,
    project_id: &str,
    column: &str,
    label: &str,
    exclude_character_id: Option<&str>,
) -> DbResult<()> {
    let sql = format!("SELECT id FROM characters WHERE project_id = ?1 AND {column} = 1");
    let mut stmt = conn.prepare(&sql)?;
    let ids: Vec<String> = stmt
        .query_map(params![project_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if ids
        .iter()
        .any(|id| Some(id.as_str()) != exclude_character_id)
    {
        return Err(DbError::Conflict(format!(
            "This project already has a {label}; a project has at most one {label} (I-16)"
        )));
    }
    Ok(())
}

fn assert_name_available(
    conn: &Connection,
    project_id: &str,
    name: &str,
    exclude_character_id: Option<&str>,
) -> DbResult<()> {
    let mut stmt = conn.prepare("SELECT id FROM characters WHERE project_id = ?1 AND name = ?2")?;
    let ids: Vec<String> = stmt
        .query_map(params![project_id, name], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if ids
        .iter()
        .any(|id| Some(id.as_str()) != exclude_character_id)
    {
        return Err(DbError::Conflict(format!(
            "Character '{name}' already exists in this project"
        )));
    }
    Ok(())
}

fn assert_character_in_project(
    conn: &Connection,
    character_id: &str,
    project_id: &str,
) -> DbResult<()> {
    let found: Option<String> = conn
        .query_row(
            "SELECT project_id FROM characters WHERE id = ?1",
            params![character_id],
            |r| r.get(0),
        )
        .ok();
    match found {
        None => Err(DbError::NotFound(format!(
            "Character {character_id} does not exist"
        ))),
        Some(pid) if pid != project_id => Err(DbError::InvalidInput(format!(
            "Character {character_id} does not belong to project {project_id}"
        ))),
        Some(_) => Ok(()),
    }
}

fn assert_canon_backed(
    conn: &Connection,
    character_id: &str,
    episode_id: &str,
    source_episode_ids: &[String],
    source_scene_numbers: &[i64],
) -> DbResult<()> {
    let known: HashSet<&str> = source_episode_ids.iter().map(String::as_str).collect();
    if !known.contains(episode_id) {
        return Err(DbError::InvalidInput(
            "source_episode_ids must include the episode the digest entry belongs to".to_string(),
        ));
    }
    let wanted_scenes: HashSet<i64> = source_scene_numbers.iter().copied().collect();
    for src_ep_id in &known {
        let mut stmt = conn.prepare(
            "SELECT scene_numbers_json FROM canon_entries \
             WHERE episode_id = ?1 AND character_id = ?2",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![src_ep_id, character_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.is_empty() {
            return Err(DbError::InvalidInput(format!(
                "Digest entry has no canon entry for character {character_id} \
                 in episode {src_ep_id}; write canon first (I-14)"
            )));
        }
        if *src_ep_id == episode_id {
            let mut canon_scenes: HashSet<i64> = HashSet::new();
            for raw in rows {
                if let Value::Array(arr) = parse_json_or(Some(&raw), json!([])) {
                    for n in arr.iter().filter_map(Value::as_i64) {
                        canon_scenes.insert(n);
                    }
                }
            }
            if canon_scenes.is_disjoint(&wanted_scenes) {
                let mut sorted: Vec<i64> = wanted_scenes.iter().copied().collect();
                sorted.sort();
                return Err(DbError::InvalidInput(format!(
                    "Digest entry scene numbers {sorted:?} do not match \
                     any canon entry of character {character_id} in episode {src_ep_id}"
                )));
            }
        }
    }
    Ok(())
}

fn map_character_row(mut row: Map<String, Value>) -> Value {
    let raw_rel = row
        .get("relationships_json")
        .map(json_value_to_string)
        .unwrap_or_default();
    let parsed_rel = parse_json_or(
        Some(if raw_rel.is_empty() { "{}" } else { &raw_rel }),
        json!({}),
    );
    row.insert("relationships".to_string(), parsed_rel);
    let protag = row
        .get("is_protagonist")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let antag = row
        .get("is_primary_antagonist")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    row.insert("is_protagonist".to_string(), json!(protag));
    row.insert("is_primary_antagonist".to_string(), json!(antag));
    Value::Object(row)
}

fn map_canon_row(mut row: Map<String, Value>) -> Value {
    let where_val = row
        .get("where_text")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    row.insert("where".to_string(), where_val);
    let raw_scenes = row
        .remove("scene_numbers_json")
        .map(|v| json_value_to_string(&v))
        .unwrap_or_default();
    row.insert(
        "scene_numbers".to_string(),
        parse_json_or(
            Some(if raw_scenes.is_empty() {
                "[]"
            } else {
                &raw_scenes
            }),
            json!([]),
        ),
    );
    Value::Object(row)
}

fn map_digest_row(mut row: Map<String, Value>) -> Value {
    let where_val = row
        .get("where_text")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    row.insert("where".to_string(), where_val);
    let raw_eps = row
        .remove("source_episode_ids_json")
        .map(|v| json_value_to_string(&v))
        .unwrap_or_default();
    row.insert(
        "source_episode_ids".to_string(),
        parse_json_or(
            Some(if raw_eps.is_empty() { "[]" } else { &raw_eps }),
            json!([]),
        ),
    );
    let raw_scenes = row
        .remove("source_scene_numbers_json")
        .map(|v| json_value_to_string(&v))
        .unwrap_or_default();
    row.insert(
        "source_scene_numbers".to_string(),
        parse_json_or(
            Some(if raw_scenes.is_empty() {
                "[]"
            } else {
                &raw_scenes
            }),
            json!([]),
        ),
    );
    Value::Object(row)
}
