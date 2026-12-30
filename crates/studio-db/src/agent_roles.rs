//! Multi-agent task queue, role enforcement, decisions, QC verdicts, strategy,
//! acting directions, packaging reviews, checkpoints, learnings, and metrics (`app/agent_roles.py`).

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use rusqlite::{params, params_from_iter, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use studio_core::domain::utc_now_py_iso;

use crate::error::{DbError, DbResult};
use crate::repo::{
    json_value_to_string, new_uuid, parse_json_or, query_row_opt, query_rows, row_exists,
    sql_ref_to_json, StudioRepository,
};

/// Canonical eight-role order (single source of truth).
pub const ROLE_ORDER: [&str; 8] = [
    "orchestrator",
    "narrator",
    "director",
    "acting_director",
    "artist",
    "qc",
    "channel_manager",
    "publisher",
];

/// Roles a failed QC verdict may route back to (D-90, D-124).
pub const QC_ROUTE_ROLES: [&str; 4] = ["narrator", "director", "acting_director", "artist"];

const SUBMIT_STATUSES: &[&str] = &["completed", "failed"];
const EVIDENCE_STRENGTHS: &[&str] = &["weak", "medium", "strong"];
const QC_VERDICTS: &[&str] = &["pass", "fail"];
const PACKAGING_VERDICTS: &[&str] = &["approve", "reject"];

/// The eight agent roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Orchestrator,
    Narrator,
    Director,
    ActingDirector,
    Artist,
    Qc,
    ChannelManager,
    Publisher,
}

impl AgentRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::Narrator => "narrator",
            Self::Director => "director",
            Self::ActingDirector => "acting_director",
            Self::Artist => "artist",
            Self::Qc => "qc",
            Self::ChannelManager => "channel_manager",
            Self::Publisher => "publisher",
        }
    }
}

impl fmt::Display for AgentRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentRole {
    type Err = DbError;

    fn from_str(s: &str) -> DbResult<Self> {
        match s {
            "orchestrator" => Ok(Self::Orchestrator),
            "narrator" => Ok(Self::Narrator),
            "director" => Ok(Self::Director),
            "acting_director" => Ok(Self::ActingDirector),
            "artist" => Ok(Self::Artist),
            "qc" => Ok(Self::Qc),
            "channel_manager" => Ok(Self::ChannelManager),
            "publisher" => Ok(Self::Publisher),
            other => Err(DbError::InvalidInput(format!(
                "Unknown role: '{other}'. Valid roles: {}",
                ROLE_ORDER.join(", ")
            ))),
        }
    }
}

/// Validate and return the canonical static role name.
pub fn validate_role(role: &str) -> DbResult<&'static str> {
    Ok(AgentRole::from_str(role)?.as_str())
}

/// Return the canonical role if `actual` is in `allowed`; otherwise `InvalidInput` (unknown role)
/// or `PermissionDenied` (known but disallowed role).
pub fn require_role(actual: &str, allowed: &[&str]) -> DbResult<&'static str> {
    let canonical = validate_role(actual)?;
    if allowed.contains(&canonical) {
        Ok(canonical)
    } else {
        Err(DbError::PermissionDenied(format!(
            "Role '{canonical}' is not allowed to perform this action. Allowed roles: {}",
            allowed.join(", ")
        )))
    }
}

/// Validate an optional role argument; `None` or blank stays allowed for direct HTTP callers.
pub fn check_optional_role(role: Option<&str>, allowed: &[&str]) -> DbResult<Option<&'static str>> {
    let Some(raw) = role else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(require_role(trimmed, allowed)?))
}

/// Next role in `ROLE_ORDER`, or `None` after `publisher`.
pub fn next_role(role: &str) -> DbResult<Option<&'static str>> {
    let canonical = validate_role(role)?;
    let Some(idx) = ROLE_ORDER.iter().position(|r| *r == canonical) else {
        return Ok(None);
    };
    Ok(ROLE_ORDER.get(idx + 1).copied())
}

/// Whether `child_role` may directly follow `parent_role` in the task chain.
pub fn allowed_successor(parent_role: &str, child_role: &str) -> DbResult<bool> {
    let parent = validate_role(parent_role)?;
    let child = validate_role(child_role)?;
    if next_role(parent)? == Some(child) {
        return Ok(true);
    }
    // Failed QC routes back to the owning creative role, never orchestrator (D-90).
    if parent == AgentRole::Qc.as_str() && QC_ROUTE_ROLES.contains(&child) {
        return Ok(true);
    }
    // Channel Manager bounces rejected thumbnails to artist; Publisher hands off
    // to Channel Manager for 12h/24h/48h post-publish checkpoints (D-125).
    if parent == AgentRole::ChannelManager.as_str() && child == AgentRole::Artist.as_str() {
        return Ok(true);
    }
    if parent == AgentRole::Publisher.as_str() && child == AgentRole::ChannelManager.as_str() {
        return Ok(true);
    }
    Ok(false)
}

impl StudioRepository {
    // ── Tasks ───────────────────────────────────────────────────────────────

    /// Queue a task for one role, enforcing the role hand-off chain when `parent_task_id` is set.
    #[allow(clippy::too_many_arguments)]
    pub fn create_task(
        &self,
        role: &str,
        kind: &str,
        payload: &Value,
        episode_id: Option<&str>,
        project_id: Option<&str>,
        parent_task_id: Option<&str>,
    ) -> DbResult<Value> {
        let canonical_role = validate_role(role)?;
        let clean_kind = kind.trim();
        if clean_kind.is_empty() {
            return Err(DbError::InvalidInput(
                "Task kind must not be empty".to_string(),
            ));
        }
        if !payload.is_object() {
            return Err(DbError::InvalidInput(
                "Task payload must be a JSON object".to_string(),
            ));
        }
        let payload_json = serde_json::to_string(payload)?;
        let now = utc_now_py_iso();
        let task_id = new_uuid();

        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(pid) = parent_task_id.filter(|s| !s.is_empty()) {
                let parent_role: Option<String> = tx
                    .query_row(
                        "SELECT role FROM agent_tasks WHERE id = ?1",
                        params![pid],
                        |r| r.get(0),
                    )
                    .ok();
                let Some(parent_role) = parent_role else {
                    return Err(DbError::NotFound(format!(
                        "Parent task does not exist: {pid}"
                    )));
                };
                if !allowed_successor(&parent_role, canonical_role)? {
                    return Err(DbError::InvalidTransition(format!(
                        "Role chain violation: a {canonical_role} task cannot directly follow \
                         a {parent_role} task. The chain is {}; a failed QC verdict may route \
                         back to {}.",
                        ROLE_ORDER.join(" -> "),
                        QC_ROUTE_ROLES.join(", ")
                    )));
                }
            }
            tx.execute(
                "INSERT INTO agent_tasks(\
                     id, role, kind, status, payload_json, result_json, episode_id, \
                     project_id, parent_task_id, error, created_at, updated_at\
                 ) VALUES (?1, ?2, ?3, 'pending', ?4, '{}', ?5, ?6, ?7, '', ?8, ?9)",
                params![
                    task_id,
                    canonical_role,
                    clean_kind,
                    payload_json,
                    episode_id,
                    project_id,
                    parent_task_id,
                    now,
                    now,
                ],
            )?;
            let row = query_row_opt(&tx, "SELECT * FROM agent_tasks WHERE id = ?1", &[&task_id])?
                .ok_or_else(|| DbError::NotFound(format!("agent_task {task_id}")))?;
            tx.commit()?;
            Ok(map_task_row(row))
        })
    }

    pub fn get_task(&self, task_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(
                query_row_opt(conn, "SELECT * FROM agent_tasks WHERE id = ?1", &[&task_id])?
                    .map(map_task_row),
            )
        })
    }

    pub fn list_pending_tasks(&self, role: Option<&str>, limit: usize) -> DbResult<Vec<Value>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = limit as i64;
        let canonical = match role.filter(|s| !s.is_empty()) {
            Some(r) => Some(validate_role(r)?),
            None => None,
        };
        self.with_conn(|conn| {
            let rows = match canonical {
                Some(r) => query_rows(
                    conn,
                    "SELECT * FROM agent_tasks WHERE status = 'pending' AND role = ?1 \
                     ORDER BY created_at ASC, rowid ASC LIMIT ?2",
                    &[&r, &lim],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM agent_tasks WHERE status = 'pending' \
                     ORDER BY created_at ASC, rowid ASC LIMIT ?1",
                    &[&lim],
                )?,
            };
            Ok(rows.into_iter().map(map_task_row).collect())
        })
    }

    pub fn list_tasks_for_episode(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM agent_tasks WHERE episode_id = ?1 \
                 ORDER BY created_at ASC, rowid ASC",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(map_task_row).collect())
        })
    }

    pub fn claim_task(&self, task_id: &str, role: &str) -> DbResult<Value> {
        let canonical_role = validate_role(role)?;
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row = query_row_opt(
                &tx,
                "SELECT role, status FROM agent_tasks WHERE id = ?1",
                &[&task_id],
            )?;
            let Some(task) = row else {
                return Err(DbError::NotFound(format!("Task does not exist: {task_id}")));
            };
            let task_role = task
                .get("role")
                .map(json_value_to_string)
                .unwrap_or_default();
            let task_status = task
                .get("status")
                .map(json_value_to_string)
                .unwrap_or_default();
            if task_role != canonical_role {
                return Err(DbError::PermissionDenied(format!(
                    "Task {task_id} belongs to role '{task_role}': tasks are claimed by \
                     their own role, not by '{canonical_role}'"
                )));
            }
            if task_status != "pending" {
                return Err(DbError::Conflict(format!(
                    "Task {task_id} is already {task_status} and cannot be claimed again"
                )));
            }
            tx.execute(
                "UPDATE agent_tasks \
                 SET status = 'claimed', claimed_by = ?1, claimed_at = ?2, updated_at = ?3 \
                 WHERE id = ?4",
                params![canonical_role, now, now, task_id],
            )?;
            let updated =
                query_row_opt(&tx, "SELECT * FROM agent_tasks WHERE id = ?1", &[&task_id])?
                    .ok_or_else(|| DbError::NotFound(format!("agent_task {task_id}")))?;
            tx.commit()?;
            Ok(map_task_row(updated))
        })
    }

    pub fn submit_task(
        &self,
        task_id: &str,
        role: &str,
        result: &Value,
        status: &str,
    ) -> DbResult<Value> {
        let canonical_role = validate_role(role)?;
        let effective_status = if status.is_empty() {
            "completed"
        } else {
            status
        };
        if !SUBMIT_STATUSES.contains(&effective_status) {
            return Err(DbError::InvalidInput(format!(
                "Invalid submission status: '{effective_status}'. Valid values: {}",
                SUBMIT_STATUSES.join(", ")
            )));
        }
        let Some(result_obj) = result.as_object() else {
            return Err(DbError::InvalidInput(
                "Task result must be a JSON object".to_string(),
            ));
        };
        let result_json = serde_json::to_string(result)?;
        let now = utc_now_py_iso();
        let db_status = if effective_status == "failed" {
            "failed"
        } else {
            "submitted"
        };
        let error_text = if effective_status == "failed" {
            result_obj
                .get("error")
                .map(json_value_to_string)
                .unwrap_or_default()
        } else {
            String::new()
        };

        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row = query_row_opt(
                &tx,
                "SELECT status, claimed_by FROM agent_tasks WHERE id = ?1",
                &[&task_id],
            )?;
            let Some(task) = row else {
                return Err(DbError::NotFound(format!("Task does not exist: {task_id}")));
            };
            let task_status = task
                .get("status")
                .map(json_value_to_string)
                .unwrap_or_default();
            let claimed_by = task
                .get("claimed_by")
                .map(json_value_to_string)
                .unwrap_or_default();
            if task_status != "claimed" || claimed_by != canonical_role {
                return Err(DbError::PermissionDenied(format!(
                    "Task {task_id} was not claimed by role '{canonical_role}' \
                     (status='{task_status}', claimed_by='{claimed_by}')"
                )));
            }
            tx.execute(
                "UPDATE agent_tasks \
                 SET status = ?1, result_json = ?2, error = ?3, submitted_at = ?4, updated_at = ?5 \
                 WHERE id = ?6",
                params![db_status, result_json, error_text, now, now, task_id],
            )?;
            let updated =
                query_row_opt(&tx, "SELECT * FROM agent_tasks WHERE id = ?1", &[&task_id])?
                    .ok_or_else(|| DbError::NotFound(format!("agent_task {task_id}")))?;
            tx.commit()?;
            Ok(map_task_row(updated))
        })
    }

    // ── Decisions ───────────────────────────────────────────────────────────

    pub fn log_decision(
        &self,
        decision_type: &str,
        rationale: &str,
        evidence: &Value,
        evidence_strength: &str,
        episode_id: Option<&str>,
        project_id: Option<&str>,
    ) -> DbResult<Value> {
        let clean_type = decision_type.trim();
        if clean_type.is_empty() {
            return Err(DbError::InvalidInput(
                "Decision type must not be empty".to_string(),
            ));
        }
        if !EVIDENCE_STRENGTHS.contains(&evidence_strength) {
            return Err(DbError::InvalidInput(format!(
                "Invalid evidence strength: '{evidence_strength}'. Valid values: {}",
                EVIDENCE_STRENGTHS.join(", ")
            )));
        }
        if !evidence.is_object() {
            return Err(DbError::InvalidInput(
                "Decision evidence must be a JSON object".to_string(),
            ));
        }
        let evidence_json = serde_json::to_string(evidence)?;
        let decision_id = new_uuid();
        let now = utc_now_py_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO agent_decisions(\
                     id, decision_type, rationale, evidence_json, evidence_strength, \
                     episode_id, project_id, created_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    decision_id,
                    clean_type,
                    rationale,
                    evidence_json,
                    evidence_strength,
                    episode_id,
                    project_id,
                    now,
                ],
            )?;
            let row = query_row_opt(
                conn,
                "SELECT * FROM agent_decisions WHERE id = ?1",
                &[&decision_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("agent_decision {decision_id}")))?;
            Ok(map_decision_row(row))
        })
    }

    pub fn list_decisions(
        &self,
        episode_id: Option<&str>,
        project_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let mut clauses: Vec<String> = Vec::new();
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(eid) = episode_id.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(eid.to_string()));
                clauses.push(format!("episode_id = ?{}", values.len()));
            }
            if let Some(pid) = project_id.filter(|s| !s.is_empty()) {
                values.push(rusqlite::types::Value::Text(pid.to_string()));
                clauses.push(format!("project_id = ?{}", values.len()));
            }
            let where_sql = if clauses.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", clauses.join(" AND "))
            };
            values.push(rusqlite::types::Value::Integer(limit as i64));
            let sql = format!(
                "SELECT * FROM agent_decisions{where_sql} \
                 ORDER BY created_at DESC, rowid DESC LIMIT ?{}",
                values.len()
            );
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
                        map.insert(name.clone(), sql_ref_to_json(row.get_ref(i)?));
                    }
                    Ok(map)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows.into_iter().map(map_decision_row).collect())
        })
    }

    // ── QC Verdicts ─────────────────────────────────────────────────────────

    pub fn save_qc_verdict(
        &self,
        episode_id: &str,
        verdict: &Value,
        role: &str,
    ) -> DbResult<Value> {
        let effective_role = if role.is_empty() { "qc" } else { role };
        require_role(effective_role, &[AgentRole::Qc.as_str()])?;
        let Some(obj) = verdict.as_object() else {
            return Err(DbError::InvalidInput(
                "QC verdict must be a JSON object".to_string(),
            ));
        };
        let decision = obj
            .get("verdict")
            .map(json_value_to_string)
            .unwrap_or_default();
        if !QC_VERDICTS.contains(&decision.as_str()) {
            return Err(DbError::InvalidInput(format!(
                "Invalid QC verdict: '{decision}'. Valid values: {}",
                QC_VERDICTS.join(", ")
            )));
        }
        let scores = obj.get("scores").cloned().unwrap_or_else(|| json!({}));
        if !scores.is_object() {
            return Err(DbError::InvalidInput(
                "QC verdict scores must be a JSON object".to_string(),
            ));
        }
        let failing_scenes = obj
            .get("failing_scenes")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let Some(scenes_arr) = failing_scenes.as_array() else {
            return Err(DbError::InvalidInput(
                "QC verdict failing_scenes must be a JSON array".to_string(),
            ));
        };
        for scene in scenes_arr {
            let Some(scene_obj) = scene.as_object() else {
                return Err(DbError::InvalidInput(
                    "Each failing scene must be a JSON object".to_string(),
                ));
            };
            let route_to = scene_obj
                .get("route_to")
                .map(json_value_to_string)
                .unwrap_or_default();
            if !QC_ROUTE_ROLES.contains(&route_to.as_str()) {
                return Err(DbError::InvalidInput(format!(
                    "Invalid route_to: '{route_to}'. A failing scene must route back to one of {} \
                     (never to the orchestrator)",
                    QC_ROUTE_ROLES.join(", ")
                )));
            }
        }
        let evidence = obj.get("evidence").cloned().unwrap_or_else(|| json!([]));
        if !evidence.is_array() {
            return Err(DbError::InvalidInput(
                "QC verdict evidence must be a JSON array".to_string(),
            ));
        }
        let overall = match obj.get("overall") {
            None | Some(Value::Null) => 0.0,
            Some(Value::Number(n)) => n.as_f64().ok_or_else(|| {
                DbError::InvalidInput("QC verdict overall must be a finite number".to_string())
            })?,
            Some(_) => {
                return Err(DbError::InvalidInput(
                    "QC verdict overall must be a number".to_string(),
                ));
            }
        };
        let scores_json = serde_json::to_string(&scores)?;
        let failing_json = serde_json::to_string(&failing_scenes)?;
        let evidence_json = serde_json::to_string(&evidence)?;
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            if !row_exists(conn, "episodes", "id", episode_id)? {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            }
            let existing: Option<String> = conn
                .query_row(
                    "SELECT id FROM quality_reports WHERE episode_id = ?1",
                    params![episode_id],
                    |r| r.get(0),
                )
                .ok();
            let report_id = match existing {
                None => {
                    let id = new_uuid();
                    conn.execute(
                        "INSERT INTO quality_reports(\
                             id, episode_id, overall, verdict, scores_json, \
                             failing_scenes_json, evidence_json, created_at, updated_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            id,
                            episode_id,
                            overall,
                            decision,
                            scores_json,
                            failing_json,
                            evidence_json,
                            now,
                            now,
                        ],
                    )?;
                    id
                }
                Some(id) => {
                    conn.execute(
                        "UPDATE quality_reports \
                         SET overall = ?1, verdict = ?2, scores_json = ?3, \
                             failing_scenes_json = ?4, evidence_json = ?5, updated_at = ?6 \
                         WHERE id = ?7",
                        params![
                            overall,
                            decision,
                            scores_json,
                            failing_json,
                            evidence_json,
                            now,
                            id,
                        ],
                    )?;
                    id
                }
            };
            let row = query_row_opt(
                conn,
                "SELECT * FROM quality_reports WHERE id = ?1",
                &[&report_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("quality_report {report_id}")))?;
            Ok(map_quality_row(row))
        })
    }

    pub fn get_latest_qc_verdict(&self, episode_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM quality_reports WHERE episode_id = ?1 \
                 ORDER BY updated_at DESC, rowid DESC LIMIT 1",
                &[&episode_id],
            )?
            .map(map_quality_row))
        })
    }

    // ── Strategy ────────────────────────────────────────────────────────────

    pub fn get_strategy(&self, project_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM project_strategy WHERE project_id = ?1",
                &[&project_id],
            )?
            .map(map_strategy_row))
        })
    }

    pub fn update_strategy(
        &self,
        project_id: &str,
        strategy: &Value,
        rationale: &str,
        evidence: &Value,
        role: &str,
    ) -> DbResult<Value> {
        let effective_role = if role.is_empty() {
            "orchestrator"
        } else {
            role
        };
        require_role(effective_role, &[AgentRole::Orchestrator.as_str()])?;
        if !strategy.is_object() {
            return Err(DbError::InvalidInput(
                "Strategy must be a JSON object".to_string(),
            ));
        }
        if !evidence.is_object() {
            return Err(DbError::InvalidInput(
                "Strategy evidence must be a JSON object".to_string(),
            ));
        }
        let strategy_json = serde_json::to_string(strategy)?;
        let evidence_json = serde_json::to_string(evidence)?;
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !row_exists(&tx, "projects", "id", project_id)? {
                return Err(DbError::NotFound(format!(
                    "Project does not exist: {project_id}"
                )));
            }
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM project_strategy WHERE project_id = ?1",
                    params![project_id],
                    |r| r.get(0),
                )
                .ok();
            let strategy_id = match existing {
                None => {
                    let id = new_uuid();
                    tx.execute(
                        "INSERT INTO project_strategy(\
                             id, project_id, strategy_json, rationale, evidence_json, \
                             updated_at, created_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            id,
                            project_id,
                            strategy_json,
                            rationale,
                            evidence_json,
                            now,
                            now,
                        ],
                    )?;
                    id
                }
                Some(id) => {
                    tx.execute(
                        "UPDATE project_strategy \
                         SET strategy_json = ?1, rationale = ?2, evidence_json = ?3, updated_at = ?4 \
                         WHERE id = ?5",
                        params![strategy_json, rationale, evidence_json, now, id],
                    )?;
                    id
                }
            };
            tx.execute(
                "INSERT INTO agent_decisions(\
                     id, decision_type, rationale, evidence_json, evidence_strength, \
                     episode_id, project_id, created_at\
                 ) VALUES (?1, 'strategy_update', ?2, ?3, 'medium', NULL, ?4, ?5)",
                params![new_uuid(), rationale, evidence_json, project_id, now],
            )?;
            let row = query_row_opt(
                &tx,
                "SELECT * FROM project_strategy WHERE id = ?1",
                &[&strategy_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("project_strategy {strategy_id}")))?;
            tx.commit()?;
            Ok(map_strategy_row(row))
        })
    }

    // ── Acting Directions ───────────────────────────────────────────────────

    pub fn save_acting_direction(
        &self,
        episode_id: &str,
        summary: &str,
        scenes: &Value,
        role: &str,
    ) -> DbResult<Value> {
        let effective_role = if role.is_empty() {
            AgentRole::ActingDirector.as_str()
        } else {
            role
        };
        require_role(
            effective_role,
            &[
                AgentRole::ActingDirector.as_str(),
                AgentRole::Orchestrator.as_str(),
            ],
        )?;
        let Some(raw_scenes) = scenes.as_array() else {
            return Err(DbError::InvalidInput(
                "Acting direction scenes must be a JSON array".to_string(),
            ));
        };
        if raw_scenes.is_empty() {
            return Err(DbError::InvalidInput(
                "Acting direction plan must contain at least one scene.".to_string(),
            ));
        }
        let mut seen: HashSet<i64> = HashSet::new();
        let mut keyed: Vec<(i64, Value)> = Vec::with_capacity(raw_scenes.len());
        for scene in raw_scenes {
            let Some(obj) = scene.as_object() else {
                return Err(DbError::InvalidInput(
                    "Each acting directive must be a JSON object.".to_string(),
                ));
            };
            let scene_num = obj
                .get("scene_number")
                .and_then(Value::as_i64)
                .filter(|n| *n >= 1)
                .ok_or_else(|| {
                    DbError::InvalidInput(
                        "Invalid scene_number: expected integer >= 1.".to_string(),
                    )
                })?;
            if !seen.insert(scene_num) {
                return Err(DbError::InvalidInput(format!(
                    "Duplicate scene_number {scene_num} in acting direction plan."
                )));
            }
            keyed.push((scene_num, scene.clone()));
        }
        keyed.sort_by_key(|(num, _)| *num);
        let sorted_scenes: Vec<Value> = keyed.into_iter().map(|(_, v)| v).collect();
        let scenes_json = serde_json::to_string(&Value::Array(sorted_scenes))?;
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            if !row_exists(conn, "episodes", "id", episode_id)? {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            }
            let existing: Option<String> = conn
                .query_row(
                    "SELECT id FROM acting_directions WHERE episode_id = ?1",
                    params![episode_id],
                    |r| r.get(0),
                )
                .ok();
            let record_id = match existing {
                None => {
                    let id = new_uuid();
                    conn.execute(
                        "INSERT INTO acting_directions(\
                             id, episode_id, summary, scenes_json, created_at, updated_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![id, episode_id, summary, scenes_json, now, now],
                    )?;
                    id
                }
                Some(id) => {
                    conn.execute(
                        "UPDATE acting_directions \
                         SET summary = ?1, scenes_json = ?2, updated_at = ?3 \
                         WHERE id = ?4",
                        params![summary, scenes_json, now, id],
                    )?;
                    id
                }
            };
            let row = query_row_opt(
                conn,
                "SELECT * FROM acting_directions WHERE id = ?1",
                &[&record_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("acting_direction {record_id}")))?;
            Ok(map_acting_direction_row(row))
        })
    }

    pub fn get_acting_direction(&self, episode_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM acting_directions WHERE episode_id = ?1",
                &[&episode_id],
            )?
            .map(map_acting_direction_row))
        })
    }

    // ── Channel Manager ─────────────────────────────────────────────────────

    /// Persist a pre-evaluated YouTube packaging review (D-125).
    /// Policy evaluation stays outside `studio-db` (loaded from YAML config).
    #[allow(clippy::too_many_arguments)]
    pub fn save_packaging_review(
        &self,
        episode_id: &str,
        package: &Value,
        verdict: &str,
        score: f64,
        violations: &Value,
        warnings: &Value,
        critique_notes: &str,
        role: &str,
    ) -> DbResult<Value> {
        let effective_role = if role.is_empty() {
            AgentRole::ChannelManager.as_str()
        } else {
            role
        };
        require_role(
            effective_role,
            &[
                AgentRole::ChannelManager.as_str(),
                AgentRole::Orchestrator.as_str(),
            ],
        )?;
        if !package.is_object() {
            return Err(DbError::InvalidInput(
                "Packaging review package must be a JSON object".to_string(),
            ));
        }
        if !PACKAGING_VERDICTS.contains(&verdict) {
            return Err(DbError::InvalidInput(format!(
                "Invalid packaging verdict: '{verdict}'. Valid values: {}",
                PACKAGING_VERDICTS.join(", ")
            )));
        }
        if !violations.is_array() || !warnings.is_array() {
            return Err(DbError::InvalidInput(
                "violations and warnings must be JSON arrays".to_string(),
            ));
        }
        let package_json = serde_json::to_string(package)?;
        let violations_json = serde_json::to_string(violations)?;
        let warnings_json = serde_json::to_string(warnings)?;
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            if !row_exists(conn, "episodes", "id", episode_id)? {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            }
            let existing: Option<String> = conn
                .query_row(
                    "SELECT id FROM channel_packaging_reviews WHERE episode_id = ?1",
                    params![episode_id],
                    |r| r.get(0),
                )
                .ok();
            let record_id = match existing {
                None => {
                    let id = new_uuid();
                    conn.execute(
                        "INSERT INTO channel_packaging_reviews(\
                             id, episode_id, verdict, score, package_json, \
                             violations_json, warnings_json, critique_notes, created_at, updated_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            id,
                            episode_id,
                            verdict,
                            score,
                            package_json,
                            violations_json,
                            warnings_json,
                            critique_notes,
                            now,
                            now,
                        ],
                    )?;
                    id
                }
                Some(id) => {
                    conn.execute(
                        "UPDATE channel_packaging_reviews \
                         SET verdict = ?1, score = ?2, package_json = ?3, \
                             violations_json = ?4, warnings_json = ?5, critique_notes = ?6, \
                             updated_at = ?7 \
                         WHERE id = ?8",
                        params![
                            verdict,
                            score,
                            package_json,
                            violations_json,
                            warnings_json,
                            critique_notes,
                            now,
                            id,
                        ],
                    )?;
                    id
                }
            };
            let row = query_row_opt(
                conn,
                "SELECT * FROM channel_packaging_reviews WHERE id = ?1",
                &[&record_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("channel_packaging_review {record_id}")))?;
            Ok(map_packaging_review_row(row))
        })
    }

    pub fn get_packaging_review(&self, episode_id: &str) -> DbResult<Option<Value>> {
        self.with_conn(|conn| {
            Ok(query_row_opt(
                conn,
                "SELECT * FROM channel_packaging_reviews WHERE episode_id = ?1",
                &[&episode_id],
            )?
            .map(map_packaging_review_row))
        })
    }

    /// Store a 12h/24h/48h checkpoint with a pre-computed `diagnosis` object and atomically
    /// append its summary to `channel_learnings` (D-125).
    #[allow(clippy::too_many_arguments)]
    pub fn record_video_checkpoint(
        &self,
        episode_id: &str,
        video_id: &str,
        checkpoint_hours: i64,
        metrics: &Value,
        diagnosis: &Value,
        role: &str,
    ) -> DbResult<Value> {
        let effective_role = if role.is_empty() {
            AgentRole::ChannelManager.as_str()
        } else {
            role
        };
        require_role(
            effective_role,
            &[
                AgentRole::ChannelManager.as_str(),
                AgentRole::Orchestrator.as_str(),
            ],
        )?;
        if !metrics.is_object() {
            return Err(DbError::InvalidInput(
                "Checkpoint metrics must be a JSON object".to_string(),
            ));
        }
        let Some(diag_obj) = diagnosis.as_object() else {
            return Err(DbError::InvalidInput(
                "Checkpoint diagnosis must be a JSON object".to_string(),
            ));
        };
        let health = diag_obj
            .get("health")
            .map(json_value_to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "monitoring".to_string());
        let learning_summary = diag_obj
            .get("learning_summary")
            .map(json_value_to_string)
            .unwrap_or_default();
        let metrics_json = serde_json::to_string(metrics)?;
        let diagnosis_json = serde_json::to_string(diagnosis)?;
        let evidence_json = serde_json::to_string(&json!({
            "video_id": video_id,
            "checkpoint_hours": checkpoint_hours,
            "metrics": metrics,
        }))?;
        let now = utc_now_py_iso();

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
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM video_checkpoints \
                     WHERE episode_id = ?1 AND video_id = ?2 AND checkpoint_hours = ?3",
                    params![episode_id, video_id, checkpoint_hours],
                    |r| r.get(0),
                )
                .ok();
            let record_id = match existing {
                None => {
                    let id = new_uuid();
                    tx.execute(
                        "INSERT INTO video_checkpoints(\
                             id, episode_id, video_id, checkpoint_hours, metrics_json, \
                             diagnosis_json, captured_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            id,
                            episode_id,
                            video_id,
                            checkpoint_hours,
                            metrics_json,
                            diagnosis_json,
                            now,
                        ],
                    )?;
                    id
                }
                Some(id) => {
                    tx.execute(
                        "UPDATE video_checkpoints \
                         SET metrics_json = ?1, diagnosis_json = ?2, captured_at = ?3 \
                         WHERE id = ?4",
                        params![metrics_json, diagnosis_json, now, id],
                    )?;
                    id
                }
            };
            if health != "monitoring" && !learning_summary.trim().is_empty() {
                let existing_learning: Option<String> = tx
                    .query_row(
                        "SELECT id FROM channel_learnings \
                         WHERE episode_id = ?1 AND category = ?2 AND lesson = ?3 LIMIT 1",
                        params![episode_id, health, learning_summary],
                        |r| r.get(0),
                    )
                    .ok();
                if let Some(lid) = existing_learning {
                    tx.execute(
                        "UPDATE channel_learnings \
                         SET evidence_json = ?1, created_at = ?2 WHERE id = ?3",
                        params![evidence_json, now, lid],
                    )?;
                } else {
                    tx.execute(
                        "INSERT INTO channel_learnings(\
                             id, project_id, episode_id, category, lesson, evidence_json, created_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            new_uuid(),
                            project_id,
                            episode_id,
                            health,
                            learning_summary,
                            evidence_json,
                            now,
                        ],
                    )?;
                }
            }
            let row = query_row_opt(
                &tx,
                "SELECT * FROM video_checkpoints WHERE id = ?1",
                &[&record_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("video_checkpoint {record_id}")))?;
            tx.commit()?;
            Ok(map_checkpoint_row(row))
        })
    }

    pub fn purge_monitoring_learnings(&self) -> DbResult<usize> {
        self.with_conn_mut(|conn| {
            let deleted = conn.execute(
                "DELETE FROM channel_learnings \
                 WHERE category = 'monitoring' \
                    OR lesson LIKE '%collected baseline metrics%re-evaluate at next checkpoint%'",
                [],
            )?;
            Ok(deleted)
        })
    }

    pub fn list_video_checkpoints(&self, episode_id: &str) -> DbResult<Vec<Value>> {
        self.with_conn(|conn| {
            let rows = query_rows(
                conn,
                "SELECT * FROM video_checkpoints WHERE episode_id = ?1 \
                 ORDER BY checkpoint_hours ASC",
                &[&episode_id],
            )?;
            Ok(rows.into_iter().map(map_checkpoint_row).collect())
        })
    }

    pub fn add_channel_learning(
        &self,
        project_id: &str,
        category: &str,
        lesson: &str,
        episode_id: Option<&str>,
        evidence: Option<&Value>,
    ) -> DbResult<Value> {
        let clean_lesson = lesson.trim();
        if clean_lesson.is_empty() {
            return Err(DbError::InvalidInput(
                "lesson must not be empty".to_string(),
            ));
        }
        let clean_cat = if category.trim().is_empty() {
            "general"
        } else {
            category.trim()
        };
        let evidence_json = match evidence {
            Some(v) => serde_json::to_string(v)?,
            None => "{}".to_string(),
        };
        let record_id = new_uuid();
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            let resolved_ep_id = match episode_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(eid) => eid.to_string(),
                None => conn
                    .query_row(
                        "SELECT id FROM episodes WHERE project_id = ?1 \
                         ORDER BY updated_at DESC LIMIT 1",
                        params![project_id],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(|_| {
                        DbError::NotFound(format!(
                            "Project {project_id} has no episode to attach channel learning to"
                        ))
                    })?,
            };
            conn.execute(
                "INSERT INTO channel_learnings(\
                     id, project_id, episode_id, category, lesson, evidence_json, created_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record_id,
                    project_id,
                    resolved_ep_id,
                    clean_cat,
                    clean_lesson,
                    evidence_json,
                    now,
                ],
            )?;
            let row = query_row_opt(
                conn,
                "SELECT * FROM channel_learnings WHERE id = ?1",
                &[&record_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("channel_learning {record_id}")))?;
            Ok(map_learning_row(row))
        })
    }

    pub fn list_channel_learnings(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<Value>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = limit as i64;
        self.with_conn(|conn| {
            let rows = match project_id.filter(|s| !s.is_empty()) {
                Some(pid) => query_rows(
                    conn,
                    "SELECT * FROM channel_learnings WHERE project_id = ?1 \
                     ORDER BY created_at DESC, rowid DESC LIMIT ?2",
                    &[&pid, &lim],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM channel_learnings \
                     ORDER BY created_at DESC, rowid DESC LIMIT ?1",
                    &[&lim],
                )?,
            };
            Ok(rows.into_iter().map(map_learning_row).collect())
        })
    }

    // ── Metrics ─────────────────────────────────────────────────────────────

    pub fn record_video_metric(&self, episode_id: &str, metrics: &Value) -> DbResult<Value> {
        let Some(obj) = metrics.as_object() else {
            return Err(DbError::InvalidInput(
                "Metrics must be a JSON object".to_string(),
            ));
        };
        let platform = obj
            .get("platform")
            .filter(|v| !v.is_null())
            .map(json_value_to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "youtube".to_string());
        let video_id = obj
            .get("video_id")
            .filter(|v| !v.is_null())
            .map(json_value_to_string)
            .unwrap_or_default();
        let metrics_json = serde_json::to_string(metrics)?;
        let metric_id = new_uuid();
        let now = utc_now_py_iso();

        self.with_conn_mut(|conn| {
            if !row_exists(conn, "episodes", "id", episode_id)? {
                return Err(DbError::NotFound(format!(
                    "Episode does not exist: {episode_id}"
                )));
            }
            conn.execute(
                "INSERT INTO video_metrics(\
                     id, episode_id, platform, video_id, metrics_json, captured_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![metric_id, episode_id, platform, video_id, metrics_json, now],
            )?;
            let row = query_row_opt(
                conn,
                "SELECT * FROM video_metrics WHERE id = ?1",
                &[&metric_id],
            )?
            .ok_or_else(|| DbError::NotFound(format!("video_metric {metric_id}")))?;
            Ok(map_metrics_row(row))
        })
    }

    pub fn list_video_metrics(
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
                Some(eid) => query_rows(
                    conn,
                    "SELECT * FROM video_metrics WHERE episode_id = ?1 \
                     ORDER BY captured_at DESC, rowid DESC LIMIT ?2",
                    &[&eid, &lim],
                )?,
                None => query_rows(
                    conn,
                    "SELECT * FROM video_metrics \
                     ORDER BY captured_at DESC, rowid DESC LIMIT ?1",
                    &[&lim],
                )?,
            };
            Ok(rows.into_iter().map(map_metrics_row).collect())
        })
    }
}

fn pop_json_field(row: &mut Map<String, Value>, json_col: &str, out_key: &str, fallback: Value) {
    let raw = row
        .remove(json_col)
        .map(|v| json_value_to_string(&v))
        .unwrap_or_default();
    let src = if raw.is_empty() {
        None
    } else {
        Some(raw.as_str())
    };
    row.insert(out_key.to_string(), parse_json_or(src, fallback));
}

fn map_task_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "payload_json", "payload", json!({}));
    pop_json_field(&mut row, "result_json", "result", json!({}));
    Value::Object(row)
}

fn map_decision_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "evidence_json", "evidence", json!({}));
    Value::Object(row)
}

fn map_quality_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "scores_json", "scores", json!({}));
    pop_json_field(&mut row, "failing_scenes_json", "failing_scenes", json!([]));
    pop_json_field(&mut row, "evidence_json", "evidence", json!([]));
    Value::Object(row)
}

fn map_strategy_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "strategy_json", "strategy", json!({}));
    pop_json_field(&mut row, "evidence_json", "evidence", json!({}));
    Value::Object(row)
}

fn map_metrics_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "metrics_json", "metrics", json!({}));
    Value::Object(row)
}

fn map_acting_direction_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "scenes_json", "scenes", json!([]));
    let count = row
        .get("scenes")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    row.insert("scene_count".to_string(), json!(count));
    Value::Object(row)
}

fn map_packaging_review_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "package_json", "package", json!({}));
    pop_json_field(&mut row, "violations_json", "violations", json!([]));
    pop_json_field(&mut row, "warnings_json", "warnings", json!([]));
    Value::Object(row)
}

fn map_checkpoint_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "metrics_json", "metrics", json!({}));
    pop_json_field(&mut row, "diagnosis_json", "diagnosis", json!({}));
    Value::Object(row)
}

fn map_learning_row(mut row: Map<String, Value>) -> Value {
    pop_json_field(&mut row, "evidence_json", "evidence", json!({}));
    Value::Object(row)
}
