//! Exact SQLite schema and idempotent legacy migrations matching `data/studio.db`.

use std::collections::HashSet;

use rusqlite::Connection;

use crate::error::DbResult;

/// All 31 application tables in `data/studio.db` (`sqlite_sequence` is managed by SQLite
/// because `acp_events.seq` uses `INTEGER PRIMARY KEY AUTOINCREMENT`).
pub const APP_TABLES: &[&str] = &[
    "projects",
    "episodes",
    "reviews",
    "jobs",
    "job_events",
    "episode_events",
    "assets",
    "providers",
    "starting_frames",
    "scene_specs",
    "rule_findings",
    "control_flags",
    "llm_call_traces",
    "characters",
    "canon_entries",
    "character_digest_entries",
    "agent_tasks",
    "agent_decisions",
    "quality_reports",
    "project_strategy",
    "video_metrics",
    "acting_directions",
    "channel_packaging_reviews",
    "video_checkpoints",
    "channel_learnings",
    "episode_casts",
    "episode_packages",
    "episode_batches",
    "acp_sessions",
    "acp_events",
    "production_schedule_runs",
];

/// All 12 tracked secondary indexes in `data/studio.db`.
pub const APP_INDEXES: &[&str] = &[
    "idx_jobs_queue",
    "idx_rule_findings_episode",
    "idx_scene_specs_episode",
    "idx_llm_call_traces_episode",
    "idx_characters_project",
    "idx_canon_entries_episode",
    "idx_canon_entries_character",
    "idx_digest_entries_character",
    "idx_episode_batches_project",
    "idx_acp_sessions_episode",
    "idx_acp_events_session_seq",
    "idx_production_schedule_runs_cron_unique",
];

const CREATE_TABLES_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    brand_bible TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS episodes (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    source_url TEXT NOT NULL DEFAULT '',
    source_text TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    script_draft TEXT NOT NULL DEFAULT '',
    script_final TEXT NOT NULL DEFAULT '',
    storyboard_json TEXT NOT NULL DEFAULT '[]',
    cost_total REAL NOT NULL DEFAULT 0,
    output_path TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    starting_frame_count INTEGER NOT NULL DEFAULT 0,
    production_mode TEXT NOT NULL DEFAULT 'flow',
    blocked_reason TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS reviews (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    gate TEXT NOT NULL,
    decision TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    progress INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT '',
    result_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    claimed_by TEXT,
    lease_until TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    priority INTEGER NOT NULL DEFAULT 0,
    resource TEXT NOT NULL DEFAULT '',
    dedupe_key TEXT
);
CREATE TABLE IF NOT EXISTS job_events (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    level TEXT NOT NULL,
    message TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS episode_events (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    level TEXT NOT NULL,
    message TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS assets (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    scene_number INTEGER,
    label TEXT NOT NULL,
    path TEXT NOT NULL DEFAULT '',
    prompt TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS providers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 0,
    config_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS starting_frames (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    scene_number INTEGER NOT NULL,
    kind TEXT NOT NULL DEFAULT 'starting_frame',
    path TEXT NOT NULL DEFAULT '',
    prompt TEXT NOT NULL DEFAULT '',
    provider TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    regeneration_count INTEGER NOT NULL DEFAULT 0,
    approved_at TEXT,
    approval_notes TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scene_specs (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    scene_number INTEGER NOT NULL,
    spec_json TEXT NOT NULL,
    template TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(episode_id, scene_number)
);
CREATE TABLE IF NOT EXISTS rule_findings (
    id TEXT PRIMARY KEY,
    rule_id TEXT NOT NULL,
    severity TEXT NOT NULL,
    stage TEXT NOT NULL DEFAULT '',
    scope TEXT NOT NULL DEFAULT '',
    episode_id TEXT NOT NULL DEFAULT '',
    job_id TEXT NOT NULL DEFAULT '',
    message TEXT NOT NULL DEFAULT '',
    evidence_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS control_flags (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS llm_call_traces (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL DEFAULT '',
    step TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    modality TEXT NOT NULL,
    request_json TEXT NOT NULL,
    response_json TEXT NOT NULL,
    parsed_json TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    duration_ms INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS characters (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    profile TEXT NOT NULL DEFAULT '',
    relationships_json TEXT NOT NULL DEFAULT '{}',
    is_protagonist INTEGER NOT NULL DEFAULT 0,
    is_primary_antagonist INTEGER NOT NULL DEFAULT 0,
    image_asset_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(project_id, name)
);
CREATE TABLE IF NOT EXISTS canon_entries (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    character_id TEXT REFERENCES characters(id) ON DELETE SET NULL,
    kind TEXT NOT NULL DEFAULT 'event',
    event TEXT NOT NULL,
    cause TEXT NOT NULL DEFAULT '',
    outcome TEXT NOT NULL DEFAULT '',
    where_text TEXT NOT NULL DEFAULT '',
    scene_numbers_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS character_digest_entries (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    character_id TEXT NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    event TEXT NOT NULL,
    cause TEXT NOT NULL,
    outcome TEXT NOT NULL,
    where_text TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'current',
    source_episode_ids_json TEXT NOT NULL DEFAULT '[]',
    source_scene_numbers_json TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_tasks (
    id TEXT PRIMARY KEY,
    role TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    payload_json TEXT NOT NULL DEFAULT '{}',
    result_json TEXT NOT NULL DEFAULT '{}',
    episode_id TEXT REFERENCES episodes(id) ON DELETE CASCADE,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    parent_task_id TEXT REFERENCES agent_tasks(id) ON DELETE SET NULL,
    claimed_by TEXT,
    claimed_at TEXT,
    submitted_at TEXT,
    error TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_decisions (
    id TEXT PRIMARY KEY,
    decision_type TEXT NOT NULL,
    rationale TEXT NOT NULL,
    evidence_json TEXT NOT NULL DEFAULT '{}',
    evidence_strength TEXT NOT NULL DEFAULT 'weak',
    episode_id TEXT REFERENCES episodes(id) ON DELETE CASCADE,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS quality_reports (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    overall REAL NOT NULL,
    verdict TEXT NOT NULL,
    scores_json TEXT NOT NULL DEFAULT '{}',
    failing_scenes_json TEXT NOT NULL DEFAULT '[]',
    evidence_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS project_strategy (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    strategy_json TEXT NOT NULL DEFAULT '{}',
    rationale TEXT NOT NULL DEFAULT '',
    evidence_json TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(project_id)
);
CREATE TABLE IF NOT EXISTS video_metrics (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    platform TEXT NOT NULL DEFAULT 'youtube',
    video_id TEXT NOT NULL DEFAULT '',
    metrics_json TEXT NOT NULL DEFAULT '{}',
    captured_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS acting_directions (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    summary TEXT NOT NULL DEFAULT '',
    scenes_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(episode_id)
);
CREATE TABLE IF NOT EXISTS channel_packaging_reviews (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    verdict TEXT NOT NULL,
    score REAL NOT NULL DEFAULT 0.0,
    package_json TEXT NOT NULL DEFAULT '{}',
    violations_json TEXT NOT NULL DEFAULT '[]',
    warnings_json TEXT NOT NULL DEFAULT '[]',
    critique_notes TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(episode_id)
);
CREATE TABLE IF NOT EXISTS video_checkpoints (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    video_id TEXT NOT NULL DEFAULT '',
    checkpoint_hours INTEGER NOT NULL,
    metrics_json TEXT NOT NULL DEFAULT '{}',
    diagnosis_json TEXT NOT NULL DEFAULT '{}',
    captured_at TEXT NOT NULL,
    UNIQUE(episode_id, video_id, checkpoint_hours)
);
CREATE TABLE IF NOT EXISTS channel_learnings (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    category TEXT NOT NULL DEFAULT 'packaging',
    lesson TEXT NOT NULL,
    evidence_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS episode_casts (
    episode_id TEXT PRIMARY KEY REFERENCES episodes(id) ON DELETE CASCADE,
    cast_json TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS episode_packages (
    episode_id TEXT PRIMARY KEY REFERENCES episodes(id) ON DELETE CASCADE,
    title TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    tags_json TEXT NOT NULL DEFAULT '[]',
    chapters_json TEXT NOT NULL DEFAULT '[]',
    srt_text TEXT NOT NULL DEFAULT '',
    thumbnail_a_path TEXT NOT NULL DEFAULT '',
    thumbnail_b_path TEXT NOT NULL DEFAULT '',
    scheduled_for TEXT NOT NULL DEFAULT '',
    publish_status TEXT NOT NULL DEFAULT 'draft',
    publication_json TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS episode_batches (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name TEXT NOT NULL DEFAULT '',
    production_mode TEXT NOT NULL DEFAULT 'code',
    series_mode TEXT NOT NULL DEFAULT 'serialized',
    episode_ids_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'queued',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS acp_sessions (
    id TEXT PRIMARY KEY,
    acp_session_id TEXT NOT NULL DEFAULT '',
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    episode_id TEXT REFERENCES episodes(id) ON DELETE SET NULL,
    role TEXT NOT NULL DEFAULT 'orchestrator',
    task_id TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    approval_policy TEXT NOT NULL DEFAULT 'trusted_studio',
    status TEXT NOT NULL DEFAULT 'starting',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS acp_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES acp_sessions(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL DEFAULT '',
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS manual_tasks (
    id TEXT PRIMARY KEY,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    scene_number INTEGER NOT NULL,
    shot_id TEXT NOT NULL DEFAULT '',
    fallback_reason TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'needs_manual_media',
    image_prompt_snapshot TEXT NOT NULL DEFAULT '',
    video_prompt_snapshot TEXT NOT NULL DEFAULT '',
    expected_references_json TEXT NOT NULL DEFAULT '[]',
    required_roles_json TEXT NOT NULL DEFAULT '["output_image","output_video"]',
    confirmed_artifacts_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(episode_id, scene_number, shot_id)
);
CREATE TABLE IF NOT EXISTS manual_artifacts (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES manual_tasks(id) ON DELETE CASCADE,
    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    checksum_sha256 TEXT NOT NULL,
    storage_path TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    UNIQUE(task_id, role)
);
CREATE TABLE IF NOT EXISTS production_schedule_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    mode TEXT NOT NULL,
    local_date TEXT NOT NULL,
    trigger TEXT NOT NULL,
    status TEXT NOT NULL,
    gate_code TEXT NOT NULL DEFAULT '',
    gate_detail TEXT NOT NULL DEFAULT '',
    gate_retry_at TEXT,
    episode_id TEXT,
    action TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT '',
    started_at TEXT,
    finished_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

const CREATE_INDEXES_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_jobs_queue ON jobs(status, lease_until, priority);
CREATE INDEX IF NOT EXISTS idx_rule_findings_episode ON rule_findings(episode_id, created_at);
CREATE INDEX IF NOT EXISTS idx_scene_specs_episode ON scene_specs(episode_id, scene_number);
CREATE INDEX IF NOT EXISTS idx_llm_call_traces_episode ON llm_call_traces(episode_id, created_at);
CREATE INDEX IF NOT EXISTS idx_characters_project ON characters(project_id);
CREATE INDEX IF NOT EXISTS idx_canon_entries_episode ON canon_entries(episode_id);
CREATE INDEX IF NOT EXISTS idx_canon_entries_character ON canon_entries(character_id);
CREATE INDEX IF NOT EXISTS idx_digest_entries_character ON character_digest_entries(character_id, status);
CREATE INDEX IF NOT EXISTS idx_episode_batches_project ON episode_batches(project_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_acp_sessions_episode ON acp_sessions(episode_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_acp_events_session_seq ON acp_events(session_id, seq);
CREATE INDEX IF NOT EXISTS idx_manual_tasks_episode ON manual_tasks(episode_id, scene_number);
CREATE INDEX IF NOT EXISTS idx_manual_artifacts_task ON manual_artifacts(task_id, role);
CREATE UNIQUE INDEX IF NOT EXISTS idx_production_schedule_runs_cron_unique
    ON production_schedule_runs(project_id, mode, local_date)
    WHERE trigger = 'cron';
"#;

const EPISODE_EXTRA_COLUMNS: &[(&str, &str)] = &[
    ("starting_frame_count", "INTEGER NOT NULL DEFAULT 0"),
    ("production_mode", "TEXT NOT NULL DEFAULT 'flow'"),
    ("blocked_reason", "TEXT NOT NULL DEFAULT ''"),
];

const JOB_LEASE_COLUMNS: &[(&str, &str)] = &[
    ("claimed_by", "TEXT"),
    ("lease_until", "TEXT"),
    ("attempts", "INTEGER NOT NULL DEFAULT 0"),
    ("priority", "INTEGER NOT NULL DEFAULT 0"),
    ("resource", "TEXT NOT NULL DEFAULT ''"),
    ("dedupe_key", "TEXT"),
];

const EPISODE_PACKAGE_EXTRA_COLUMNS: &[(&str, &str)] =
    &[("publication_json", "TEXT NOT NULL DEFAULT '{}'")];

/// Create all tables, apply idempotent `ALTER TABLE` column migrations for legacy
/// databases, and create all indexes.
pub fn migrate(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(CREATE_TABLES_SQL)?;
    ensure_columns(conn, "episodes", EPISODE_EXTRA_COLUMNS)?;
    ensure_columns(conn, "jobs", JOB_LEASE_COLUMNS)?;
    ensure_columns(conn, "episode_packages", EPISODE_PACKAGE_EXTRA_COLUMNS)?;
    conn.execute_batch(CREATE_INDEXES_SQL)?;
    Ok(())
}

fn ensure_columns(conn: &Connection, table: &str, columns: &[(&str, &str)]) -> DbResult<()> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let existing: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<HashSet<_>, _>>()?;
    for (name, ddl) in columns {
        if !existing.contains(*name) {
            let sql = format!("ALTER TABLE {table} ADD COLUMN {name} {ddl}");
            conn.execute(&sql, [])?;
        }
    }
    Ok(())
}
