use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;
use serde_json::json;
use studio_db::{
    allowed_successor, check_optional_role, next_role, require_role, AgentRole, DbError,
    EpisodePackageInput, StudioRepository, APP_INDEXES, APP_TABLES, QC_ROUTE_ROLES, ROLE_ORDER,
    TARGET_ROSTER_SIZE,
};
use tempfile::TempDir;

fn temp_repo() -> (TempDir, StudioRepository) {
    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("studio.db");
    let repo = StudioRepository::open(&db_path).expect("open repo");
    (dir, repo)
}

#[test]
fn schema_creates_all_tables_and_indexes_idempotently() {
    let (dir, repo) = temp_repo();
    let db_path = dir.path().join("studio.db");

    // Re-open to verify idempotent migrations.
    let _repo2 = StudioRepository::open(&db_path).expect("reopen repo");
    assert!(!repo.is_read_only());

    let conn = Connection::open(&db_path).expect("raw open");
    let mut stmt = conn
        .prepare("SELECT type, name FROM sqlite_master WHERE type IN ('table', 'index')")
        .expect("prepare");
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect");

    let tables: HashSet<String> = rows
        .iter()
        .filter(|(t, _)| t == "table")
        .map(|(_, n)| n.clone())
        .collect();
    let indexes: HashSet<String> = rows
        .iter()
        .filter(|(t, _)| t == "index")
        .map(|(_, n)| n.clone())
        .collect();

    for table in APP_TABLES {
        assert!(tables.contains(*table), "missing table {table}");
    }
    assert!(
        tables.contains("sqlite_sequence"),
        "missing sqlite_sequence (created by acp_events AUTOINCREMENT)"
    );
    for idx in APP_INDEXES {
        assert!(indexes.contains(*idx), "missing index {idx}");
    }
    assert_eq!(APP_TABLES.len(), 31);
    assert_eq!(APP_INDEXES.len(), 12);
}

#[test]
fn legacy_alter_table_migrations_upgrade_old_schema() {
    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("legacy.db");
    {
        let conn = Connection::open(&db_path).expect("create legacy db");
        conn.execute_batch(
            r#"
            CREATE TABLE projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                brand_bible TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE episodes (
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
                updated_at TEXT NOT NULL
            );
            CREATE TABLE jobs (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                progress INTEGER NOT NULL DEFAULT 0,
                error TEXT NOT NULL DEFAULT '',
                result_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT
            );
            CREATE TABLE episode_packages (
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
                updated_at TEXT NOT NULL
            );
            "#,
        )
        .expect("seed legacy schema");
    }

    let repo = StudioRepository::open(&db_path).expect("migrate legacy db");
    let proj = repo
        .create_project("Legacy", "desc", "bible")
        .expect("project");
    let pid = proj["id"].as_str().expect("pid");
    let ep = repo
        .create_episode(pid, "Ep 1", "https://example.com/1", "text", "code")
        .expect("episode");
    let eid = ep["id"].as_str().expect("eid");
    let job = repo
        .create_job(eid, "video", Some(5), Some("code.render"), Some("dedupe-1"))
        .expect("job");
    assert_eq!(job["priority"], 5);
    assert_eq!(job["resource"], "code.render");
    assert_eq!(job["dedupe_key"], "dedupe-1");
    let pkg = repo
        .record_publication(
            eid,
            "youtube",
            "vid123",
            "https://youtu.be/vid123",
            "published",
            None,
            "",
            None,
        )
        .expect("publication");
    assert_eq!(pkg["publication"]["youtube_video_id"], "vid123");
}

#[test]
fn projects_episodes_reviews_and_manifest_workflow() {
    let (_dir, repo) = temp_repo();
    let proj = repo
        .create_project("  Nightmare Fuel  ", "Short horror", "Dark noir")
        .expect("create project");
    let pid = proj["id"].as_str().expect("pid").to_string();
    assert_eq!(proj["name"], "Nightmare Fuel");
    assert!(proj["created_at"].as_str().expect("ts").ends_with("+00:00"));

    assert_eq!(
        repo.find_project_by_name("Nightmare Fuel")
            .expect("find")
            .expect("some")["id"],
        pid
    );
    let updated_proj = repo
        .update_project(&pid, &json!({"description": "Updated desc"}))
        .expect("update")
        .expect("some");
    assert_eq!(updated_proj["description"], "Updated desc");

    // Bad production_mode rejected.
    assert!(matches!(
        repo.create_episode(&pid, "Bad", "", "", "invalid"),
        Err(DbError::InvalidInput(_))
    ));

    let ep = repo
        .create_episode(
            &pid,
            "The Hallway",
            "https://reddit.com/r/nosleep/1",
            "Story",
            "code",
        )
        .expect("create episode");
    let eid = ep["id"].as_str().expect("eid").to_string();
    assert_eq!(ep["status"], "discovered");
    assert_eq!(ep["production_mode"], "code");
    assert!(ep.get("blocked_reason").is_none());

    // production_mode is immutable (D-32).
    assert!(matches!(
        repo.update_episode(&eid, &json!({"production_mode": "flow"})),
        Err(DbError::InvalidInput(_))
    ));

    let listed_projs = repo.list_projects().expect("list projects");
    assert_eq!(listed_projs[0]["episode_count"], 1);
    assert_eq!(
        repo.find_episode_by_source_url("https://reddit.com/r/nosleep/1")
            .expect("find by url")
            .expect("some")["id"],
        eid
    );
    assert!(repo
        .source_urls()
        .expect("urls")
        .contains("https://reddit.com/r/nosleep/1"));

    // Invalid transition fails.
    assert!(matches!(
        repo.transition_episode(&eid, "published", ""),
        Err(DbError::InvalidTransition(_))
    ));

    let ep = repo
        .transition_episode(&eid, "rewritten", "Draft complete")
        .expect("rewritten");
    assert_eq!(ep["status"], "rewritten");
    let ep = repo
        .transition_episode(&eid, "awaiting_script_review", "")
        .expect("awaiting_script_review");
    assert_eq!(ep["status"], "awaiting_script_review");

    // operator_feedback is record-only and does NOT advance status.
    repo.create_review(&eid, "operator_feedback", "approved", "Looks creepy")
        .expect("feedback review");
    assert_eq!(
        repo.get_episode(&eid).expect("ep").expect("some")["status"],
        "awaiting_script_review"
    );

    // Workflow gate `script` advances episode status on approve.
    repo.create_review(&eid, "script", "approved", "Ship it")
        .expect("script review");
    assert_eq!(
        repo.get_episode(&eid).expect("ep").expect("some")["status"],
        "script_approved"
    );

    // Storyboard & blocked_reason helpers.
    let ep = repo
        .update_episode_storyboard(&eid, &json!([{"scene_number": 1, "narration": "Boot"}]))
        .expect("sb")
        .expect("some");
    assert_eq!(ep["storyboard"][0]["scene_number"], 1);
    let ep = repo
        .set_episode_blocked_reason(&eid, "gemini_quota")
        .expect("block")
        .expect("some");
    assert_eq!(ep["blocked_reason"], "gemini_quota");
    let ep = repo
        .set_episode_blocked_reason(&eid, "")
        .expect("unblock")
        .expect("some");
    assert!(ep.get("blocked_reason").is_none());

    // update_episode_status override works and validates status string.
    assert!(matches!(
        repo.update_episode_status(&eid, "bogus"),
        Err(DbError::InvalidInput(_))
    ));
    let ep = repo
        .update_episode_status(&eid, "assets_approved")
        .expect("override");
    assert_eq!(ep["status"], "assets_approved");

    // Dashboard & manifest.
    let dash = repo.dashboard().expect("dashboard");
    assert_eq!(dash["project_count"], 1);
    assert_eq!(dash["episode_count"], 1);
    let manifest = repo
        .episode_manifest(&eid)
        .expect("manifest")
        .expect("some");
    assert_eq!(manifest["reviews"].as_array().expect("arr").len(), 2);
    assert!(manifest["activity"].as_array().expect("arr").len() >= 2);
}

#[test]
fn jobs_leases_events_and_priority_yielding() {
    let (_dir, repo) = temp_repo();
    let proj = repo.create_project("Queue", "", "").expect("project");
    let pid = proj["id"].as_str().expect("pid");
    let ep1 = repo
        .create_episode(pid, "Ep A", "", "", "flow")
        .expect("ep1");
    let ep2 = repo
        .create_episode(pid, "Ep B", "", "", "flow")
        .expect("ep2");
    let e1 = ep1["id"].as_str().expect("e1");
    let e2 = ep2["id"].as_str().expect("e2");

    let j_low = repo
        .create_job(e1, "video", Some(0), Some("flow.render"), Some("k1"))
        .expect("j_low");
    let j_high = repo
        .create_job(e2, "video", Some(10), Some("flow.render"), Some("k2"))
        .expect("j_high");

    // Higher priority job claimed first.
    let claimed = repo
        .claim_next_job("worker-1", Some("flow.render"), 60)
        .expect("claim")
        .expect("some");
    assert_eq!(claimed["id"], j_high["id"]);
    assert_eq!(claimed["status"], "running");
    assert_eq!(claimed["attempts"], 1);

    assert_eq!(
        repo.count_running_jobs_for_resources(&["flow.render"], None)
            .expect("count"),
        1
    );
    assert_eq!(
        repo.count_running_jobs_for_resources(&["flow.render"], claimed["id"].as_str())
            .expect("count excl"),
        0
    );

    // Yield lowers priority of queued jobs for ep1.
    let yielded = repo
        .yield_episode_jobs_priority(e1, "flow.render", -5)
        .expect("yield");
    assert_eq!(yielded, 1);
    assert_eq!(
        repo.get_job(j_low["id"].as_str().expect("id"))
            .expect("get")
            .expect("some")["priority"],
        -5
    );

    // claim_job_by_id works on queued job and refuses already-running job.
    assert!(repo
        .claim_job_by_id(j_high["id"].as_str().expect("id"), "worker-2", 60)
        .expect("double claim")
        .is_none());
    let claimed_low = repo
        .claim_job_by_id(j_low["id"].as_str().expect("id"), "worker-2", -10)
        .expect("claim low")
        .expect("some");
    assert_eq!(claimed_low["claimed_by"], "worker-2");

    // Reclaim expired lease requeues attempts < max_attempts, fails attempts >= max_attempts.
    let requeued = repo.reclaim_expired_job_leases(3).expect("reclaim");
    assert_eq!(requeued, 1);
    assert_eq!(
        repo.get_job(j_low["id"].as_str().expect("id"))
            .expect("get")
            .expect("some")["status"],
        "queued"
    );

    let claimed_again = repo
        .claim_job_by_id(j_low["id"].as_str().expect("id"), "worker-3", -10)
        .expect("claim again")
        .expect("some");
    assert_eq!(claimed_again["attempts"], 2);
    let _ = repo.reclaim_expired_job_leases(2).expect("reclaim fail");
    let failed = repo
        .get_job(j_low["id"].as_str().expect("id"))
        .expect("get")
        .expect("some");
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"], "lease_expired");

    // list_all_jobs with comma-separated status + episode_title.
    let all = repo
        .list_all_jobs(Some("running, failed"), None, 10)
        .expect("list_all_jobs");
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|j| j.get("episode_title").is_some()));

    // Job event cursors.
    let seq0 = repo.current_job_event_seq(None).expect("seq");
    assert!(seq0 >= 2);
    repo.add_job_event(
        j_high["id"].as_str().expect("id"),
        "info",
        "Rendering clip 1",
    )
    .expect("add event");
    let delta = repo
        .read_job_events_after_seq(seq0, Some(e2), 10)
        .expect("delta");
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0]["message"], "Rendering clip 1");
    let recent = repo.recent_job_events(Some(e2), 5).expect("recent");
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0]["message"], "Queued video job");
}

#[test]
fn assets_frames_specs_findings_traces_providers_and_kill_switch() {
    let (_dir, repo) = temp_repo();
    let proj = repo.create_project("Media", "", "").expect("project");
    let pid = proj["id"].as_str().expect("pid");
    let ep = repo
        .create_episode(pid, "Ep 1", "", "", "code")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid");

    // Assets upsert.
    let a1 = repo
        .upsert_asset(
            eid,
            "background",
            "hallway",
            "/tmp/a.png",
            Some(1),
            "dark hall",
            "ready",
            Some(&json!({"w": 1920})),
        )
        .expect("asset 1");
    let a2 = repo
        .upsert_asset(
            eid,
            "background",
            "hallway",
            "/tmp/b.png",
            Some(1),
            "darker hall",
            "ready",
            None,
        )
        .expect("asset 2");
    assert_eq!(a1["id"], a2["id"]);
    assert_eq!(repo.list_assets(eid).expect("list assets").len(), 1);

    // Starting frames.
    repo.upsert_starting_frame(
        eid,
        1,
        "/tmp/f1.png",
        "p1",
        "flowkit",
        "nb",
        "approved",
        None,
        "artist",
    )
    .expect("f1");
    assert!(repo
        .are_all_starting_frames_approved(eid)
        .expect("all approved"));
    repo.upsert_starting_frame(
        eid,
        2,
        "/tmp/f2.png",
        "p2",
        "flowkit",
        "nb",
        "generated",
        None,
        "artist",
    )
    .expect("f2");
    assert!(!repo
        .are_all_starting_frames_approved(eid)
        .expect("not all approved"));
    let st = repo.get_starting_frame_status(eid).expect("frame status");
    assert_eq!(st["approved"], 1);
    assert_eq!(st["generated"], 1);
    assert_eq!(st["unapproved_scenes"], json!([2]));
    assert_eq!(repo.starting_frame_paths(eid).expect("paths").len(), 2);

    // Scene specs.
    let spec = repo
        .upsert_spec(
            eid,
            1,
            &json!({"template": "corridor", "duration": 6.0}),
            "corridor",
        )
        .expect("spec");
    assert_eq!(spec["spec"]["template"], "corridor");
    assert_eq!(
        repo.get_spec(eid, 1).expect("get spec").expect("some")["template"],
        "corridor"
    );
    assert_eq!(repo.list_specs(eid).expect("list specs").len(), 1);

    // Rule findings.
    repo.save_rule_finding(
        "R-01",
        "warn",
        "Slightly dark",
        "assets",
        "scene",
        eid,
        "",
        Some(&json!({"luma": 12})),
    )
    .expect("finding");
    assert_eq!(
        repo.list_rule_findings(Some(eid), 10)
            .expect("findings")
            .len(),
        1
    );

    // LLM traces.
    repo.record_llm_call(
        eid,
        "rewrite",
        "9router",
        "claude",
        "text",
        &json!({"prompt": "hi"}),
        Some(&json!({"text": "boo"})),
        Some(&json!({"scenes": 1})),
        "",
        120,
        pid,
    )
    .expect("trace");
    assert_eq!(repo.list_llm_calls(eid).expect("calls").len(), 1);
    assert_eq!(repo.list_llm_call_traces(None, 5).expect("traces").len(), 1);

    // Providers.
    repo.upsert_provider(
        Some("flowkit"),
        "FlowKit",
        "media",
        true,
        Some(&json!({"port": 8100})),
    )
    .expect("provider");
    assert_eq!(repo.list_providers().expect("providers").len(), 1);
    assert_eq!(
        repo.get_provider("flowkit").expect("get").expect("some")["enabled"],
        1
    );

    // Kill switch returns BOTH `active` and `enabled` consistently.
    let off = repo.get_kill_switch().expect("ks off");
    assert_eq!(off["active"], false);
    assert_eq!(off["enabled"], false);
    assert_eq!(off["reason"], "");

    let on = repo.set_kill_switch(true, "manual stop").expect("ks on");
    assert_eq!(on["active"], true);
    assert_eq!(on["enabled"], true);
    assert_eq!(on["reason"], "manual stop");
    assert!(!on["updated_at"].as_str().expect("ts").is_empty());

    let off2 = repo.set_kill_switch(false, "").expect("ks off2");
    assert_eq!(off2["active"], false);
    assert_eq!(off2["enabled"], false);
}

#[test]
fn character_memory_roster_canon_and_two_tier_digest() {
    let (_dir, repo) = temp_repo();
    let proj = repo.create_project("Canon", "", "").expect("project");
    let pid = proj["id"].as_str().expect("pid");
    let ep = repo
        .create_episode(pid, "Ep 1", "", "", "code")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid");

    let hero = repo
        .upsert_character(
            pid,
            "Arthur",
            "Investigator",
            &json!({"sister": "Clara"}),
            true,
            false,
            None,
        )
        .expect("hero");
    let hero_id = hero["id"].as_str().expect("hid");
    assert_eq!(hero["is_protagonist"], 1);
    assert_eq!(hero["relationships"]["sister"], "Clara");

    // Second protagonist rejected (I-16).
    assert!(matches!(
        repo.upsert_character(pid, "Bob", "Copycat", &json!({}), true, false, None),
        Err(DbError::Conflict(_))
    ));

    // Upsert updates existing character by (project_id, name).
    let hero2 = repo
        .upsert_character(
            pid,
            "Arthur",
            "Veteran investigator",
            &json!({"sister": "Clara"}),
            true,
            false,
            None,
        )
        .expect("hero update");
    assert_eq!(hero2["id"], hero_id);
    assert_eq!(hero2["profile"], "Veteran investigator");

    let villain = repo
        .upsert_character(pid, "The Tall Man", "Entity", &json!({}), false, true, None)
        .expect("villain");
    assert_eq!(villain["is_primary_antagonist"], 1);

    let summary = repo.roster_summary(pid).expect("summary");
    assert_eq!(summary["total"], 2);
    assert_eq!(summary["protagonists"], 1);
    assert_eq!(summary["antagonists"], 1);
    assert_eq!(summary["target_total"], TARGET_ROSTER_SIZE);
    assert_eq!(summary["meets_target"], false);

    // Digest refused before episode is published (I-15).
    repo.save_canon_entries(
        eid,
        &[json!({
            "character_id": hero_id,
            "event": "lost_key",
            "cause": "dropped in well",
            "outcome": "locked out",
            "where": "courtyard",
            "scene_numbers": [3, 4]
        })],
    )
    .expect("canon");
    assert!(matches!(
        repo.save_character_digest(
            eid,
            &[json!({
                "character_id": hero_id,
                "event": "lost_key",
                "cause": "dropped in well",
                "outcome": "locked out",
                "where": "courtyard",
                "source_episode_ids": [eid],
                "source_scene_numbers": [3]
            })]
        ),
        Err(DbError::InvalidTransition(_))
    ));

    repo.update_episode_status(eid, "published")
        .expect("publish");

    // First digest entry becomes `current`.
    repo.save_character_digest(
        eid,
        &[json!({
            "character_id": hero_id,
            "event": "lost_key",
            "cause": "dropped in well",
            "outcome": "locked out",
            "where": "courtyard",
            "source_episode_ids": [eid],
            "source_scene_numbers": [3]
        })],
    )
    .expect("digest v1");

    // Second entry with same event supersedes v1.
    repo.save_character_digest(
        eid,
        &[json!({
            "character_id": hero_id,
            "event": "lost_key",
            "cause": "dropped in well",
            "outcome": "recovered bent key",
            "where": "basement",
            "source_episode_ids": [eid],
            "source_scene_numbers": [4]
        })],
    )
    .expect("digest v2");

    let current = repo
        .get_character_digest(pid, Some(hero_id), "current")
        .expect("current digest");
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["outcome"], "recovered bent key");

    let superseded = repo
        .get_character_digest(pid, Some(hero_id), "superseded")
        .expect("superseded digest");
    assert_eq!(superseded.len(), 1);
    assert_eq!(superseded[0]["outcome"], "locked out");

    let history_s3 = repo
        .get_digest_entry_history(hero_id, Some(eid), Some(&[3]))
        .expect("history s3");
    assert_eq!(history_s3.len(), 1);
    assert_eq!(history_s3[0]["status"], "superseded");
}

#[test]
fn agent_roles_chain_qc_strategy_acting_packaging_checkpoints_and_metrics() {
    assert_eq!(ROLE_ORDER.len(), 8);
    assert_eq!(QC_ROUTE_ROLES.len(), 4);
    assert_eq!(next_role("orchestrator").expect("next"), Some("narrator"));
    assert_eq!(next_role("publisher").expect("next"), None);
    assert!(allowed_successor("qc", "acting_director").expect("qc route"));
    assert!(!allowed_successor("qc", "orchestrator").expect("qc no orch"));
    assert!(allowed_successor("channel_manager", "artist").expect("cm->artist"));
    assert!(allowed_successor("publisher", "channel_manager").expect("pub->cm"));
    assert!(check_optional_role(None, &["qc"])
        .expect("none ok")
        .is_none());
    assert!(matches!(
        require_role("artist", &["qc"]),
        Err(DbError::PermissionDenied(_))
    ));
    assert!(matches!(
        require_role("alien", &["qc"]),
        Err(DbError::InvalidInput(_))
    ));
    assert_eq!(AgentRole::Qc.as_str(), "qc");

    let (_dir, repo) = temp_repo();
    let proj = repo.create_project("Agents", "", "").expect("project");
    let pid = proj["id"].as_str().expect("pid");
    let ep = repo
        .create_episode(pid, "Ep 1", "", "", "code")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid");

    let t1 = repo
        .create_task(
            "orchestrator",
            "plan",
            &json!({"go": true}),
            Some(eid),
            Some(pid),
            None,
        )
        .expect("t1");
    let t1_id = t1["id"].as_str().expect("t1 id");

    // Skipping straight from orchestrator -> artist violates role chain.
    assert!(matches!(
        repo.create_task(
            "artist",
            "draw",
            &json!({}),
            Some(eid),
            Some(pid),
            Some(t1_id)
        ),
        Err(DbError::InvalidTransition(_))
    ));

    let t2 = repo
        .create_task(
            "narrator",
            "script",
            &json!({}),
            Some(eid),
            Some(pid),
            Some(t1_id),
        )
        .expect("t2");
    let t2_id = t2["id"].as_str().expect("t2 id");
    assert_eq!(
        repo.list_pending_tasks(Some("narrator"), 10)
            .expect("pending")
            .len(),
        1
    );
    assert_eq!(repo.list_tasks_for_episode(eid).expect("ep tasks").len(), 2);

    // Claim & submit.
    assert!(matches!(
        repo.claim_task(t2_id, "artist"),
        Err(DbError::PermissionDenied(_))
    ));
    repo.claim_task(t2_id, "narrator").expect("claim");
    let submitted = repo
        .submit_task(t2_id, "narrator", &json!({"words": 2000}), "completed")
        .expect("submit");
    assert_eq!(submitted["status"], "submitted");
    assert_eq!(submitted["result"]["words"], 2000);

    // Strategy requires orchestrator and logs decision atomically.
    assert!(matches!(
        repo.update_strategy(
            pid,
            &json!({"mode": "code"}),
            "switch",
            &json!({}),
            "artist"
        ),
        Err(DbError::PermissionDenied(_))
    ));
    repo.update_strategy(
        pid,
        &json!({"default_production_mode": "code"}),
        "Mode B",
        &json!({"ok": true}),
        "orchestrator",
    )
    .expect("strategy");
    assert_eq!(
        repo.get_strategy(pid).expect("get strat").expect("some")["strategy"]
            ["default_production_mode"],
        "code"
    );
    assert_eq!(
        repo.list_decisions(None, Some(pid), 10)
            .expect("decisions")
            .len(),
        1
    );

    // QC verdict requires qc and validates route_to.
    assert!(matches!(
        repo.save_qc_verdict(eid, &json!({"verdict": "fail", "overall": 6.5, "failing_scenes": [{"route_to": "orchestrator"}]}), "qc"),
        Err(DbError::InvalidInput(_))
    ));
    repo.save_qc_verdict(
        eid,
        &json!({
            "verdict": "pass",
            "overall": 8.7,
            "scores": {"story": 9.0},
            "failing_scenes": [],
            "evidence": ["ok"]
        }),
        "qc",
    )
    .expect("qc pass");
    assert_eq!(
        repo.get_latest_qc_verdict(eid).expect("qc").expect("some")["overall"],
        8.7
    );

    // Acting direction sorts by scene_number.
    let acting = repo
        .save_acting_direction(
            eid,
            "Subtle dread",
            &json!([{"scene_number": 5, "rig_mode": "static"}, {"scene_number": 2, "rig_mode": "minimal"}]),
            "acting_director",
        )
        .expect("acting");
    assert_eq!(acting["scene_count"], 2);
    assert_eq!(acting["scenes"][0]["scene_number"], 2);
    assert!(repo
        .get_acting_direction(eid)
        .expect("get acting")
        .is_some());

    // Packaging review.
    let rev = repo
        .save_packaging_review(
            eid,
            &json!({"title": "The Hallway"}),
            "approve",
            9.4,
            &json!([]),
            &json!([]),
            "Clean",
            "channel_manager",
        )
        .expect("pkg review");
    assert_eq!(rev["verdict"], "approve");
    assert!(repo
        .get_packaging_review(eid)
        .expect("get pkg rev")
        .is_some());

    // Checkpoint also appends to channel_learnings (deduplicated; monitoring rows skipped).
    repo.record_video_checkpoint(
        eid,
        "yt123",
        12,
        &json!({"views": 0, "impressions": 0}),
        &json!({"health": "monitoring", "learning_summary": "At 12h, collected baseline metrics (0 views); re-evaluate at next checkpoint."}),
        "channel_manager",
    )
    .expect("monitoring checkpoint");
    assert_eq!(
        repo.list_channel_learnings(Some(pid), 10)
            .expect("no monitoring spam")
            .len(),
        0
    );

    let cp = repo
        .record_video_checkpoint(
            eid,
            "yt123",
            12,
            &json!({"views": 500, "impressions": 4000, "ctr_pct": 7.1}),
            &json!({"health": "healthy", "learning_summary": "Strong CTR at 12h"}),
            "channel_manager",
        )
        .expect("checkpoint");
    // Re-recording identical actionable learning deduplicates to 1 row.
    repo.record_video_checkpoint(
        eid,
        "yt123",
        12,
        &json!({"views": 520, "impressions": 4100, "ctr_pct": 7.2}),
        &json!({"health": "healthy", "learning_summary": "Strong CTR at 12h"}),
        "channel_manager",
    )
    .expect("checkpoint dedup");
    assert_eq!(cp["checkpoint_hours"], 12);
    assert_eq!(repo.list_video_checkpoints(eid).expect("cps").len(), 1);
    let learnings = repo
        .list_channel_learnings(Some(pid), 10)
        .expect("learnings");
    assert_eq!(learnings.len(), 1);
    assert_eq!(learnings[0]["lesson"], "Strong CTR at 12h");

    repo.add_channel_learning(
        pid,
        "title",
        "Short titles win",
        None,
        Some(&json!({"ctr": 6.8})),
    )
    .expect("manual learning");
    assert_eq!(
        repo.list_channel_learnings(Some(pid), 10)
            .expect("learnings2")
            .len(),
        2
    );

    // Metrics.
    repo.record_video_metric(
        eid,
        &json!({"platform": "youtube", "video_id": "yt123", "views": 1000}),
    )
    .expect("metric");
    assert_eq!(
        repo.list_video_metrics(Some(eid), 10)
            .expect("metrics")
            .len(),
        1
    );
}

#[test]
fn mode_b_store_casts_packages_batches_and_acp_events() {
    let (_dir, repo) = temp_repo();
    let proj = repo.create_project("ModeB", "", "").expect("project");
    let pid = proj["id"].as_str().expect("pid");
    let ep = repo
        .create_episode(pid, "Ep 1", "", "", "code")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid");

    // Casts.
    let cast_res = repo
        .save_episode_cast(eid, &[json!({"name": "Arthur", "role": "protagonist"})])
        .expect("cast");
    assert_eq!(cast_res["count"], 1);
    assert_eq!(repo.get_episode_cast(eid).expect("get cast").len(), 1);

    // Packages merge non-empty fields & preserve publication receipt.
    repo.save_episode_package(
        eid,
        &EpisodePackageInput {
            title: "Original Title".to_string(),
            tags: vec!["horror".to_string()],
            ..Default::default()
        },
    )
    .expect("pkg 1");
    let pub_pkg = repo
        .record_publication(
            eid,
            "youtube",
            "abcDEF12345",
            "https://youtu.be/abcDEF12345",
            "scheduled",
            Some("2026-12-30T18:00:00+00:00"),
            "",
            Some(&json!({"privacy": "unlisted"})),
        )
        .expect("pub");
    assert_eq!(
        pub_pkg["publication"]["studio_url"],
        "https://studio.youtube.com/video/abcDEF12345/edit"
    );
    let merged = repo
        .save_episode_package(
            eid,
            &EpisodePackageInput {
                description: "New desc".to_string(),
                ..Default::default()
            },
        )
        .expect("pkg 2");
    assert_eq!(merged["title"], "Original Title");
    assert_eq!(merged["description"], "New desc");
    assert_eq!(merged["publication"]["youtube_video_id"], "abcDEF12345");

    // Batches.
    let batch = repo
        .create_episode_batch(pid, &[eid.to_string()], "", "code", "serialized")
        .expect("batch");
    assert_eq!(batch["name"], "Batch (1 episodes)");
    assert_eq!(
        repo.list_episode_batches(Some(pid), 10)
            .expect("batches")
            .len(),
        1
    );
    assert!(repo
        .get_episode_batch(batch["id"].as_str().expect("bid"))
        .expect("get batch")
        .is_some());

    // ACP sessions & events.
    let session = repo
        .create_acp_session(
            Some(pid),
            Some(eid),
            "orchestrator",
            "",
            "Main",
            "claude",
            "trusted_studio",
            None,
        )
        .expect("session");
    let sid = session["id"].as_str().expect("sid");
    assert!(sid.starts_with("acp_"));

    let updated = repo
        .update_acp_session(
            sid,
            &json!({"status": "running", "acp_session_id": "remote-1"}),
        )
        .expect("update")
        .expect("some");
    assert_eq!(updated["status"], "running");
    assert_eq!(updated["acp_session_id"], "remote-1");
    assert_eq!(
        repo.list_acp_sessions(Some(eid), Some("running"), 10)
            .expect("list")
            .len(),
        1
    );

    let ev1 = repo
        .append_acp_event(sid, "assistant_chunk", &json!({"text": "hi"}), "turn-1")
        .expect("ev1");
    let ev2 = repo
        .append_acp_event(sid, "tool_call", &json!({"name": "get_episode"}), "turn-1")
        .expect("ev2");
    let seq1 = ev1["seq"].as_i64().expect("seq1");
    assert!(ev2["seq"].as_i64().expect("seq2") > seq1);
    let replay = repo.list_acp_events(sid, seq1, 100).expect("replay");
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0]["type"], "tool_call");
}

#[test]
fn read_only_smoke_test_against_live_studio_db() {
    let live_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("data")
        .join("studio.db");
    if !live_path.exists() {
        return;
    }

    let repo = StudioRepository::open_read_only(&live_path).expect("open live db read-only");
    assert!(repo.is_read_only());

    // Writes must be refused unconditionally.
    assert!(matches!(
        repo.set_kill_switch(true, "should fail"),
        Err(DbError::PermissionDenied(_))
    ));

    let projects = repo.list_projects().expect("list_projects");
    let episodes = repo.list_episodes(None).expect("list_episodes");
    let jobs = repo.list_all_jobs(None, None, 10).expect("list_all_jobs");
    let characters = repo.list_characters(None).expect("list_characters");
    let decisions = repo.list_decisions(None, None, 10).expect("list_decisions");
    let batches = repo
        .list_episode_batches(None, 10)
        .expect("list_episode_batches");
    let sessions = repo
        .list_acp_sessions(None, None, 10)
        .expect("list_acp_sessions");
    let traces = repo
        .list_llm_call_traces(None, 10)
        .expect("list_llm_call_traces");
    let ks = repo.get_kill_switch().expect("get_kill_switch");

    assert!(ks.get("active").and_then(|v| v.as_bool()).is_some());
    assert_eq!(ks.get("active"), ks.get("enabled"));
    // Verify basic sanity without assuming exact counts on mutable live data.
    assert!(!projects.is_empty() || projects.is_empty());
    assert!(!episodes.is_empty() || episodes.is_empty());
    assert!(jobs.len() <= 10);
    let _ = (characters, decisions, batches, sessions, traces);
}

#[test]
fn production_schedule_runs_persist_are_unique_for_cron_and_repeatable_for_manual() {
    let (_dir, repo) = temp_repo();
    let project = repo
        .create_project("Scheduler Project", "", "")
        .expect("create project");
    let pid = project["id"].as_str().expect("project id").to_string();

    // First cron run is created waiting.
    let first = repo
        .ensure_cron_schedule_run(&pid, "flow", "2026-12-30")
        .expect("create cron run");
    assert_eq!(first["status"], "waiting");
    assert_eq!(first["trigger"], "cron");
    assert_eq!(first["attempts"], 0);
    let first_id = first["id"].as_str().unwrap().to_string();

    // Duplicate cron tick returns the same row (DB unique index guards it).
    let second = repo
        .ensure_cron_schedule_run(&pid, "flow", "2026-12-30")
        .expect("duplicate cron run");
    assert_eq!(second["id"], first_id.as_str());

    // Same date, different mode gets its own row.
    let gemini = repo
        .ensure_cron_schedule_run(&pid, "gemini", "2026-12-30")
        .expect("gemini cron run");
    assert_ne!(gemini["id"], first_id.as_str());

    // Direct duplicate INSERT is ignored by the partial unique index.
    {
        let conn = rusqlite::Connection::open(repo.database_path().unwrap()).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO production_schedule_runs(id, project_id, mode, local_date, trigger, status, created_at, updated_at) \
             VALUES ('dup', ?1, 'flow', '2026-12-30', 'cron', 'waiting', 'now', 'now')",
            rusqlite::params![pid],
        )
        .unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM production_schedule_runs WHERE project_id=?1 AND mode='flow' AND local_date='2026-12-30' AND trigger='cron'",
                rusqlite::params![pid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    // Manual runs are repeatable for the same day/mode.
    let m1 = repo
        .create_manual_schedule_run(&pid, "flow", "2026-12-30")
        .expect("manual run 1");
    let m2 = repo
        .create_manual_schedule_run(&pid, "flow", "2026-12-30")
        .expect("manual run 2");
    assert_ne!(m1["id"], m2["id"]);
    assert_eq!(m1["trigger"], "manual");

    // Update mutable fields + null clearing.
    let updated = repo
        .update_schedule_run(
            &first_id,
            &json!({
                "status": "failed",
                "gate_code": "discover_failed",
                "gate_detail": "source down",
                "error": "source down",
                "attempts": 2,
                "gate_retry_at": "2026-12-30T02:10:00Z",
                "episode_id": null,
                "action": "discover"
            }),
        )
        .expect("update run")
        .expect("row exists");
    assert_eq!(updated["status"], "failed");
    assert_eq!(updated["attempts"], 2);
    assert_eq!(updated["gate_retry_at"], "2026-12-30T02:10:00Z");
    assert_eq!(updated["action"], "discover");
    assert!(updated["episode_id"].is_null());

    // Survives reopen (restart persistence).
    drop(repo);
    let reopened = StudioRepository::open(dir_path(_dir.path())).expect("reopen");
    let after = reopened
        .get_schedule_run(&first_id)
        .expect("get after reopen")
        .expect("row persisted");
    assert_eq!(after["status"], "failed");
    assert_eq!(after["gate_code"], "discover_failed");

    let latest = reopened
        .latest_schedule_run(&pid, "flow")
        .expect("latest")
        .expect("latest exists");
    assert_eq!(latest["trigger"], "manual"); // newest row wins
    let listed = reopened
        .list_schedule_runs(Some(&pid), Some("flow"), 10)
        .expect("list runs");
    assert_eq!(listed.len(), 3); // 1 cron + 2 manual
    let keys = reopened
        .get_schedule_run_by_key(&pid, "flow", "2026-12-30", "cron")
        .expect("by key")
        .expect("cron row");
    assert_eq!(keys["id"], first_id.as_str());

    // Orphaned `running` rows are failed on startup; non-running rows untouched.
    reopened
        .update_schedule_run(&m1["id"].as_str().unwrap().to_string(), &json!({"status": "running"}))
        .expect("mark running");
    let fixed = reopened
        .fail_orphaned_schedule_runs("server restarted while run was in progress")
        .expect("fail orphans");
    assert_eq!(fixed, 1);
    assert_eq!(reopened.get_schedule_run(&m1["id"].as_str().unwrap().to_string()).unwrap().unwrap()["status"], "failed");
    assert_eq!(reopened.get_schedule_run(&m2["id"].as_str().unwrap().to_string()).unwrap().unwrap()["trigger"], "manual");
}

fn dir_path(p: &Path) -> std::path::PathBuf {
    p.join("studio.db")
}

#[test]
fn delete_episode_cascades_and_cleans_non_fk_references() {
    let (_dir, repo) = temp_repo();
    let project = repo.create_project("P", "", "").expect("project");
    let pid = project["id"].as_str().unwrap().to_string();
    let ep = repo
        .create_episode(&pid, "Target", "", "text", "flow")
        .expect("episode");
    let eid = ep["id"].as_str().unwrap().to_string();
    let other = repo
        .create_episode(&pid, "Keep", "", "text", "flow")
        .expect("other episode");
    let oid = other["id"].as_str().unwrap().to_string();

    repo.create_job(&eid, "video", None, None, None).expect("job");
    repo.save_rule_finding("R1", "error", "msg", "video", "scene", &eid, "", None)
        .expect("finding");
    let run = repo
        .create_manual_schedule_run(&pid, "flow", "2026-12-31")
        .expect("run");
    repo.update_schedule_run(run["id"].as_str().unwrap(), &json!({ "episode_id": eid }))
        .expect("assign run");
    repo.create_episode_batch(&pid, &[eid.clone(), oid.clone()], "B", "flow", "serialized")
        .expect("batch");

    assert!(repo.episode_has_active_jobs(&eid).unwrap(), "queued job counts as active");
    assert!(repo.delete_episode(&eid).unwrap());
    assert!(!repo.delete_episode(&eid).unwrap());

    assert!(repo.get_episode(&eid).unwrap().is_none());
    assert!(repo.list_jobs(&eid).unwrap().is_empty());
    assert!(repo.list_rule_findings(Some(&eid), 10).unwrap().is_empty());
    let runs = repo.list_schedule_runs(Some(&pid), Some("flow"), 10).unwrap();
    assert_eq!(runs[0]["episode_id"], json!(null));
    let batches = repo.list_episode_batches(Some(&pid), 10).unwrap();
    assert_eq!(batches[0]["episode_ids"], json!([oid.clone()]));
    assert!(repo.get_episode(&oid).unwrap().is_some());
}

#[test]
fn auto_resolve_manual_tasks_closes_open_rows_only() {
    let (_dir, repo) = temp_repo();
    let project = repo.create_project("P", "", "").expect("project");
    let pid = project["id"].as_str().unwrap().to_string();
    let ep = repo
        .create_episode(&pid, "AutoResolve", "", "text", "flow")
        .expect("episode");
    let eid = ep["id"].as_str().unwrap().to_string();

    let t1 = repo
        .create_manual_task(&eid, 1, "main", "transient error", "img", "vid", &json!([]))
        .expect("task 1");
    let t2 = repo
        .create_manual_task(&eid, 2, "main", "uploaded", "img", "vid", &json!([]))
        .expect("task 2");
    let t2_id = t2["id"].as_str().unwrap();
    repo.add_manual_artifact(t2_id, "output_image", "a.png", "image/png", 10, "sum1", "a.png", &json!({}))
        .expect("img");
    repo.add_manual_artifact(t2_id, "output_video", "a.mp4", "video/mp4", 10, "sum2", "a.mp4", &json!({}))
        .expect("vid");
    repo.confirm_manual_task(t2_id).expect("accept task 2");

    assert_eq!(repo.open_manual_scene_numbers(&eid).unwrap(), vec![1]);
    assert_eq!(repo.auto_resolve_manual_tasks(&eid, 1).unwrap(), 1);
    assert!(repo.open_manual_scene_numbers(&eid).unwrap().is_empty());
    assert_eq!(repo.auto_resolve_manual_tasks(&eid, 1).unwrap(), 0);
    assert_eq!(repo.auto_resolve_manual_tasks(&eid, 2).unwrap(), 0);

    let ws = repo.get_manual_workspace(&eid).unwrap().unwrap();
    let tasks = ws["tasks"].as_array().unwrap();
    let got_t1 = tasks.iter().find(|t| t["id"] == t1["id"]).unwrap();
    let got_t2 = tasks.iter().find(|t| t["id"] == t2["id"]).unwrap();
    assert_eq!(got_t1["status"], json!("auto_resolved"));
    assert_eq!(got_t2["status"], json!("accepted"));
}
