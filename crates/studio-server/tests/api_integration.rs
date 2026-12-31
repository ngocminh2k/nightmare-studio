//! Comprehensive integration tests for `studio-server` (67 routes, 2 SSE streams, `:3001` web proxy).

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use chrono::TimeZone;
use http_body_util_fallback::collect_body;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use studio_acp::AcpSessionManager;
use studio_db::StudioRepository;
use studio_pipeline::{EpisodeProductionService, JobRunner};
use studio_providers::audio::AudioSettings;
use studio_providers::contracts::{
    ChatMessage, LlmProvider, ProviderResult, SourceProvider, SourceStory,
};
use studio_providers::llm::ProviderSettings;
use studio_providers::media::CanvasCDPSettings;
use studio_server::{build_api_router, build_web_router, sse_frame, AppState, SPA_ROUTES};
use tempfile::TempDir;
use tower::ServiceExt;

/// Minimal body collector using only `axum::body::to_bytes` (zero extra crates needed).
mod http_body_util_fallback {
    use axum::body::{to_bytes, Body};
    pub async fn collect_body(body: Body) -> Vec<u8> {
        to_bytes(body, 16 * 1024 * 1024)
            .await
            .expect("collect response body")
            .to_vec()
    }
}

struct FakeSourceProvider {
    stories: Mutex<Vec<SourceStory>>,
}

impl FakeSourceProvider {
    fn new(stories: Vec<SourceStory>) -> Self {
        Self {
            stories: Mutex::new(stories),
        }
    }
}

#[async_trait]
impl SourceProvider for FakeSourceProvider {
    fn name(&self) -> &str {
        "fake_source"
    }

    async fn discover(&self, existing_urls: &HashSet<String>) -> ProviderResult<SourceStory> {
        let guard = self.stories.lock().unwrap_or_else(|e| e.into_inner());
        for story in guard.iter() {
            if !existing_urls.contains(&story.url) {
                return Ok(story.clone());
            }
        }
        Err(studio_providers::ProviderError::unavailable(
            "fake_source",
            "no undiscovered stories left",
        ))
    }
}

struct FakeLlmProvider;

#[async_trait]
impl LlmProvider for FakeLlmProvider {
    fn name(&self) -> &str {
        "fake_llm"
    }

    async fn generate(&self, messages: &[ChatMessage]) -> ProviderResult<String> {
        let combined = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .to_ascii_lowercase();
        if combined.contains("storyboard") || combined.contains("json") {
            let scenes = json!([
                {
                    "number": 1,
                    "title": "Cold Opening",
                    "narration": "Rain hammered the rusted tin roof of the abandoned fire tower.",
                    "visual_prompt": "Wide shot of isolated fire tower in dark rainstorm, gothic noir",
                    "shot_type": "wide_establishing",
                    "duration_seconds": 6.0
                },
                {
                    "number": 2,
                    "title": "The Knock",
                    "narration": "Three slow knocks echoed up from beneath the locked trapdoor.",
                    "visual_prompt": "Close-up of weathered wooden trapdoor trembling under lantern light",
                    "shot_type": "close_up",
                    "duration_seconds": 5.0
                }
            ]);
            return Ok(scenes.to_string());
        }
        Ok(
            "I kept the radio tuned to dead static while the pines swayed outside the tower. \
             Every hour the floorboards groaned beneath my boots, though I was supposed to be \
             the only watchman assigned to Ridge Nine. By midnight the lanterns flickered out, \
             and something scratched steadily beneath the bolted hatch."
                .to_string(),
        )
    }
}

struct TestHarness {
    _tmp: TempDir,
    state: AppState,
}

fn minimal_png_bytes() -> Vec<u8> {
    // Valid PNG header + IHDR chunk bytes (satisfies magic-byte validation).
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.extend_from_slice(&[0, 0, 0, 13]);
    b.extend_from_slice(b"IHDR");
    b.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
    b.extend_from_slice(&[0x90, 0x77, 0x53, 0xDE]);
    b
}

fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("read_dir src") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy config file");
        }
    }
}

fn make_harness() -> TestHarness {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let data_root = root.join("data");
    let config_dir = root.join("config");
    let music_dir = root.join("assets").join("music");
    let templates_dir = root.join("templates").join("mode_b");
    let static_dir = root.join("app").join("static");
    fs::create_dir_all(data_root.join("outputs")).expect("outputs dir");
    fs::create_dir_all(&music_dir).expect("music dir");
    fs::create_dir_all(&templates_dir).expect("templates dir");
    fs::create_dir_all(&static_dir).expect("static dir");

    // Copy real config/ into isolated TempDir (never mutating repo config/).
    let real_config = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("config");
    copy_dir_recursive(&real_config, &config_dir);

    // Seed minimal static files, template, and BGM track.
    fs::write(
        static_dir.join("index.html"),
        "<html><body>Studio</body></html>",
    )
    .expect("index");
    fs::write(static_dir.join("app.js"), "console.log('ok');").expect("app.js");
    fs::write(static_dir.join("styles.css"), "body{}").expect("styles.css");
    fs::write(
        templates_dir.join("action_door.html"),
        "<div id='scene' data-duration='{{duration}}'><img src='{{assets.door}}'></div>",
    )
    .expect("template");
    fs::write(
        music_dir.join("dark_drone.mp3"),
        b"FAKEAUDIO0123456789ABCDEF",
    )
    .expect("bgm");

    let db_path = data_root.join("studio.db");
    let repo = StudioRepository::open(&db_path).expect("open sqlite");

    let runner = JobRunner::new(repo.clone())
        .with_llm(Arc::new(FakeLlmProvider))
        .with_outputs_root(data_root.join("outputs"))
        .with_config_dir(config_dir.clone())
        .with_templates_dir(templates_dir.clone());
    let production = EpisodeProductionService::new(repo.clone(), runner.clone(), None);
    let source = Arc::new(FakeSourceProvider::new(vec![
        SourceStory {
            title: "The Watchman at Ridge Nine".to_string(),
            url: "https://reddit.com/r/nosleep/comments/ridge9".to_string(),
            text: "Something kept knocking from beneath the lookout floor every hour.".to_string(),
        },
        SourceStory {
            title: "Station Eleven Last Call".to_string(),
            url: "https://reddit.com/r/nosleep/comments/station11".to_string(),
            text: "The last train never stopped at Station Eleven until last Friday.".to_string(),
        },
    ]));
    let acp = AcpSessionManager::new(repo.clone(), &root, "http://127.0.0.1:8200/mcp");

    let mut provider_settings = ProviderSettings::default();
    provider_settings.openai_api_key = "sk-super-secret-openai-value".to_string();
    provider_settings.router_api_key = "rt-super-secret-router-key".to_string();
    provider_settings.youtube_client_id = "yt-client-id-secret".to_string();
    provider_settings.youtube_client_secret = "yt-client-secret-value".to_string();

    let mut media_settings = CanvasCDPSettings::default();
    media_settings.media_mode = "kira_api".to_string();
    media_settings.kira_api_key = "kira-secret-token-xyz".to_string();
    media_settings.google_api_key = "AIza-secret-google-key".to_string();

    let mut audio_settings = AudioSettings::default();
    audio_settings.audio_mode = "voice_studio".to_string();

    let state = AppState::new(
        repo, runner, production, source, acp, root, data_root, config_dir,
    )
    .with_music_dir(music_dir)
    .with_templates_dir(templates_dir)
    .with_static_dir(static_dir)
    .with_provider_settings(provider_settings)
    .with_media_settings(media_settings)
    .with_audio_settings(audio_settings)
    .with_sse_intervals(0.05, 0.25);

    TestHarness { _tmp: tmp, state }
}

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body_bytes = match body {
        Some(val) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            serde_json::to_vec(&val).expect("serialize json")
        }
        None => Vec::new(),
    };
    let req = builder.body(Body::from(body_bytes)).expect("build request");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let raw = collect_body(resp.into_body()).await;
    let json_val: Value = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| json!({ "_raw": String::from_utf8_lossy(&raw).into_owned() }));
    (status, json_val)
}

#[tokio::test]
async fn health_dashboard_providers_and_secret_masking() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());

    let (st, health) = send_json(&app, "GET", "/api/health", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["status"], "ok");
    assert_eq!(health["app"], "Nightmare Studio");

    let (st, dash) = send_json(&app, "GET", "/api/dashboard", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(dash.is_object());

    let (st, providers) = send_json(&app, "GET", "/api/providers", None).await;
    assert_eq!(st, StatusCode::OK);
    let serialized = providers.to_string();
    for secret in [
        "sk-super-secret-openai-value",
        "rt-super-secret-router-key",
        "yt-client-id-secret",
        "yt-client-secret-value",
        "kira-secret-token-xyz",
        "AIza-secret-google-key",
    ] {
        assert!(!serialized.contains(secret), "secret leaked: {secret}");
    }
    assert_eq!(providers["openai"]["configured"], true);
    assert_eq!(providers["llm"]["configured"], true);
    assert_eq!(providers["media"]["configured"], true);

    // Legacy static assets served cleanly.
    let req = Request::builder()
        .uri("/app.js")
        .body(Body::empty())
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/javascript")
    );
}

#[tokio::test]
async fn projects_episodes_crud_transitions_manifest_and_mode_c() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());

    // Create project.
    let (st, proj) = send_json(
        &app,
        "POST",
        "/api/projects",
        Some(json!({ "name": "Victor Kane Night Shift", "description": "Horror anthology" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let project_id = proj["id"].as_str().expect("project id").to_string();

    // Create episode with invalid mode rejected (422).
    let (st, err) = send_json(
        &app,
        "POST",
        "/api/episodes",
        Some(json!({
            "project_id": project_id,
            "title": "Bad Mode",
            "production_mode": "invalid_mode"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err["detail"].as_str().unwrap_or("").contains("gemini"));

    // Create valid episode.
    let (st, ep) = send_json(
        &app,
        "POST",
        "/api/episodes",
        Some(json!({
            "project_id": project_id,
            "title": "Basement Echoes",
            "source_url": "https://reddit.com/r/nosleep/comments/base1",
            "source_text": "Echoes rose from the brick well.",
            "production_mode": "flow"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let ep_id = ep["id"].as_str().expect("ep id").to_string();

    // GET transitions + valid transition + invalid transition (409).
    let (st, tr) = send_json(
        &app,
        "GET",
        &format!("/api/episodes/{ep_id}/transitions"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(tr["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .any(|t| t == "selected"));

    let (st, _) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{ep_id}/transition/published"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, moved) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{ep_id}/transition/selected"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(moved["status"], "selected");

    // Manifest.
    let (st, manifest) = send_json(
        &app,
        "GET",
        &format!("/api/episodes/{ep_id}/manifest"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(manifest["episode"]["id"], ep_id);

    // Mode C 1-click discovery (empty body, no Content-Type!).
    let req = Request::builder()
        .method("POST")
        .uri("/api/episodes/mode-c")
        .body(Body::empty())
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let mc1: Value = serde_json::from_slice(&collect_body(resp.into_body()).await).expect("json");
    assert_eq!(mc1["production_mode"], "gemini");
    assert_eq!(mc1["status"], "selected");
    assert_eq!(
        mc1["source_url"],
        "https://reddit.com/r/nosleep/comments/ridge9"
    );

    // Mode C manual paste + duplicate URL suffix (#mc2).
    let dup_url = "https://example.com/story/manual-one";
    let (st, mc2) = send_json(
        &app,
        "POST",
        "/api/episodes/mode-c",
        Some(json!({
            "project_id": project_id,
            "title": "Manual Story 1",
            "source_url": dup_url,
            "source_text": "First manual horror story.",
            "approve_all": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(mc2["source_url"], dup_url);

    let (st, mc3) = send_json(
        &app,
        "POST",
        "/api/episodes/mode-c",
        Some(json!({
            "project_id": project_id,
            "title": "Manual Story 2",
            "source_url": dup_url,
            "source_text": "Second manual horror story with same URL.",
            "approve_all": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(mc3["source_url"], format!("{dup_url}#mc2"));

    // Auto-produce uses second undiscovered source story + FakeLlmProvider.
    let (st, auto_ep) = send_json(&app, "POST", "/api/episodes/auto-produce", None).await;
    assert_eq!(st, StatusCode::CREATED, "auto-produce failed: {auto_ep}");
    assert_eq!(
        auto_ep["source_url"],
        "https://reddit.com/r/nosleep/comments/station11"
    );
}

#[tokio::test]
async fn reviews_feedback_tasks_and_masked_llm_calls() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());
    let proj = h
        .state
        .repository
        .create_project("Victor Kane", "Main", "Dark lore")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid").to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Trace Ep", "https://example.com/t1", "Text", "gemini")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid").to_string();

    // Record an LLM trace containing sensitive JSON keys and URL credentials.
    let req_val = json!({ "api_key": "SUPERSECRETKEY", "prompt": "hello" });
    let resp_val = json!({ "access_token": "SECRETTOK", "ok": false });
    let parsed_val = json!({ "bearer": "BEARERVAL" });
    h.state
        .repository
        .record_llm_call(
            &eid,
            "script",
            "gemini",
            "gemini-2.5",
            "text",
            &req_val,
            Some(&resp_val),
            Some(&parsed_val),
            "Failed https://user:pass@generativelanguage.googleapis.com/v1?key=AIzaLEAK123&alt=json with Bearer abc.def.ghi",
            120,
            &pid,
        )
        .expect("record trace");

    let (st, calls) = send_json(&app, "GET", &format!("/api/episodes/{eid}/llm-calls"), None).await;
    assert_eq!(st, StatusCode::OK);
    let dumped = calls.to_string();
    for secret in [
        "SUPERSECRETKEY",
        "SECRETTOK",
        "BEARERVAL",
        "AIzaLEAK123",
        "user:pass@",
        "abc.def.ghi",
    ] {
        assert!(
            !dumped.contains(secret),
            "LLM trace leaked secret: {secret} in {dumped}"
        );
    }
    assert!(calls[0]["request_json"]
        .as_str()
        .unwrap_or("")
        .contains("***"));

    // Operator feedback writes review + orchestrator task.
    let (st, fb) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{eid}/review"),
        Some(json!({ "note": "Tighten the opening pause before the reveal." })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(fb["review"]["gate"], "operator_feedback");
    assert_eq!(fb["task"]["role"], "orchestrator");

    let (st, tasks) = send_json(&app, "GET", "/api/agent/tasks", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tasks["pending_total"], 1);
    assert_eq!(tasks["by_role"]["orchestrator"], 1);

    let (st, reviews) = send_json(&app, "GET", &format!("/api/episodes/{eid}/reviews"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reviews.as_array().expect("reviews").len(), 1);
}

#[tokio::test]
async fn view_aggregators_settings_clamp_kill_batches_and_mode_b_overview() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());
    let proj = h
        .state
        .repository
        .create_project("Victor Kane", "Desc", "Initial lore")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid").to_string();
    let ep = h
        .state
        .repository
        .create_episode(
            &pid,
            "Mode B Ep",
            "https://example.com/mb1",
            "Story",
            "code",
        )
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid").to_string();

    // Control.
    let (st, ctrl) = send_json(&app, "GET", "/api/control", None).await;
    assert_eq!(st, StatusCode::OK);
    for key in [
        "episodes",
        "queue",
        "active_jobs",
        "blocked",
        "providers",
        "counts",
        "studio_assets",
        "credit",
        "metrics_30d",
        "schedule",
    ] {
        assert!(ctrl.get(key).is_some(), "missing /api/control key {key}");
    }
    assert_eq!(ctrl["studio_assets"]["templates_total"], 1);
    assert_eq!(ctrl["studio_assets"]["action_templates"], 1);
    assert_eq!(ctrl["studio_assets"]["bgm_tracks"], 1);

    // Bible GET + PATCH.
    let (st, bible) = send_json(&app, "GET", &format!("/api/projects/{pid}/bible"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bible["project"]["brand_bible"], "Initial lore");

    let (st, patched) = send_json(
        &app,
        "PATCH",
        &format!("/api/projects/{pid}/bible"),
        Some(json!({ "brand_bible": "Updated gothic lore" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(patched["project"]["brand_bible"], "Updated gothic lore");

    // Library + Schedule.
    let (st, lib) = send_json(&app, "GET", "/api/library", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lib["templates"].as_array().expect("tpls").len(), 1);
    assert_eq!(lib["music_tracks"].as_array().expect("tracks").len(), 1);

    let (st, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        sched.get("ready").is_some()
            && sched.get("due").is_some()
            && sched.get("published").is_some()
    );

    // Analytics + Learnings.
    let (st, learning) = send_json(
        &app,
        "POST",
        "/api/analytics/learnings",
        Some(json!({ "project_id": pid, "lesson": "Keep opening hook under 8 seconds." })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(
        learning["learning"]["lesson"],
        "Keep opening hook under 8 seconds."
    );

    let (st, anal) = send_json(&app, "GET", "/api/analytics", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(anal["learnings"].as_array().expect("learnings").len(), 1);

    // Settings GET + PATCH enforcing duration <= 10s.
    let (st, settings) = send_json(&app, "GET", "/api/settings", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(settings["editable_config"]["publish_hour_vn"], 17);

    let (st, _) = send_json(
        &app,
        "PATCH",
        "/api/settings/config",
        Some(json!({ "project_id": pid, "mode_a_video_duration": 15 })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, updated_settings) = send_json(
        &app,
        "PATCH",
        "/api/settings/config",
        Some(json!({
            "project_id": pid,
            "default_production_mode": "gemini",
            "mode_a_video_duration": 8,
            "publish_hour_vn": 19,
            "bgm_volume": 0.3
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        updated_settings["editable_config"]["default_production_mode"],
        "gemini"
    );
    assert_eq!(
        updated_settings["editable_config"]["mode_a_video_duration"],
        8
    );
    assert_eq!(updated_settings["editable_config"]["publish_hour_vn"], 19);

    // Kill switch GET + POST.
    let (st, ks) = send_json(&app, "GET", "/api/kill", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ks["active"], false);

    let (st, ks_on) = send_json(
        &app,
        "POST",
        "/api/kill",
        Some(json!({ "active": true, "reason": "maintenance" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ks_on["active"], true);

    // Batches + Mode B Overview.
    let (st, batches) = send_json(&app, "GET", "/api/batches", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(batches["total"], 0);

    let (st, mb) = send_json(
        &app,
        "GET",
        &format!("/api/episodes/{eid}/mode-b-overview"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mb["episode"]["production_mode"], "code");
}

#[tokio::test]
async fn media_path_traversal_rejected_and_range_supported() {
    let h = make_harness();
    let ep_dir = h.state.outputs_root.join("ep-safe");
    fs::create_dir_all(&ep_dir).expect("ep dir");
    fs::write(ep_dir.join("clip.bin"), b"0123456789ABCDEF").expect("clip");
    let app = build_api_router(h.state.clone());

    // Traversal attempts must be rejected (403 or 404).
    for uri in [
        "/api/media/episode/ep-safe/..%2f..%2fsecret.txt",
        "/api/media/episode/..%2fbad/clip.bin",
        "/api/media/music/..%2f..%2fsecret.mp3",
    ] {
        let req = Request::builder()
            .uri(uri)
            .body(Body::empty())
            .expect("req");
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        assert!(
            matches!(resp.status(), StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "expected 403/404 for {uri}, got {}",
            resp.status()
        );
    }

    // Valid HTTP Range request returns 206 Partial Content.
    let req = Request::builder()
        .uri("/api/media/episode/ep-safe/clip.bin")
        .header(header::RANGE, "bytes=0-3")
        .body(Body::empty())
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    let bytes = collect_body(resp.into_body()).await;
    assert_eq!(&bytes, b"0123");

    // Music track Range request works too.
    let req = Request::builder()
        .uri("/api/media/music/dark_drone.mp3")
        .header(header::RANGE, "bytes=0-3")
        .body(Body::empty())
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    let bytes = collect_body(resp.into_body()).await;
    assert_eq!(&bytes, b"FAKE");
}

#[tokio::test]
async fn scene_image_upload_validates_magic_bytes_and_updates_storyboard() {
    let h = make_harness();
    let proj = h
        .state
        .repository
        .create_project("Upload Proj", "", "")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid").to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Upload Ep", "https://example.com/up1", "Text", "flow")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid").to_string();
    h.state
        .repository
        .update_episode_storyboard(
            &eid,
            &json!([{ "number": 1, "narration": "Scene one." }, { "number": 2, "narration": "Scene two." }]),
        )
        .expect("storyboard");
    h.state
        .repository
        .update_episode_status(&eid, "assets_approved")
        .expect("status");

    let app = build_api_router(h.state.clone());
    let boundary = "BOUNDARY123";
    let mut bad_body = Vec::new();
    bad_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"scene-001.png\"\r\nContent-Type: image/png\r\n\r\nnot-a-png\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/episodes/{eid}/scenes/1/image"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(bad_body))
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let mut good_body = Vec::new();
    good_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"scene-001.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    good_body.extend_from_slice(&minimal_png_bytes());
    good_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/episodes/{eid}/scenes/1/image"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(good_body))
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::OK);
    let updated: Value =
        serde_json::from_slice(&collect_body(resp.into_body()).await).expect("json");
    assert_eq!(updated["storyboard"][0]["asset_status"], "uploaded");
}

#[tokio::test]
async fn sse_events_format_and_last_event_id_resume() {
    let frame = sse_frame("log", &json!({ "msg": "hi" }), Some("7"));
    assert!(frame.starts_with("id: 7\nevent: log\ndata: "));
    assert!(frame.ends_with("\n\n"));

    let h = make_harness();
    let proj = h
        .state
        .repository
        .create_project("SSE", "", "")
        .expect("proj");
    let ep = h
        .state
        .repository
        .create_episode(
            proj["id"].as_str().expect("id"),
            "SSE Ep",
            "https://example.com/s1",
            "T",
            "flow",
        )
        .expect("ep");
    let job = h
        .state
        .repository
        .create_job(
            ep["id"].as_str().expect("eid"),
            "rewrite",
            Some(100),
            Some("llm"),
            Some("d1"),
        )
        .expect("job");
    let jid = job["id"].as_str().expect("jid").to_string();
    h.state
        .repository
        .add_job_event(&jid, "info", "event-one")
        .expect("ev1");
    h.state
        .repository
        .add_job_event(&jid, "info", "event-two")
        .expect("ev2");

    let app = build_api_router(h.state.clone());

    // Initial replay emits hello + 3 logs (create_job queued + event-one + event-two) + jobs snapshot.
    let req = Request::builder()
        .uri("/api/events?replay=25&limit=5")
        .body(Body::empty())
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    let body_text = String::from_utf8_lossy(&collect_body(resp.into_body()).await).into_owned();
    assert!(body_text.contains("event: hello"), "got: {body_text}");
    assert!(body_text.contains("event: log"), "got: {body_text}");
    assert!(body_text.contains("event-one"), "got: {body_text}");
    assert!(body_text.contains("event-two"), "got: {body_text}");
    assert!(body_text.contains("event: jobs"), "got: {body_text}");

    // Resume from seq 2 (create_job=1, event-one=2, event-two=3): event-one must NOT replay; event-two MUST appear.
    let req = Request::builder()
        .uri("/api/events?replay=25&limit=3")
        .header("last-event-id", "2")
        .body(Body::empty())
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::OK);
    let resumed_text = String::from_utf8_lossy(&collect_body(resp.into_body()).await).into_owned();
    assert!(
        !resumed_text.contains("event-one"),
        "unexpected replay: {resumed_text}"
    );
    assert!(
        resumed_text.contains("event-two"),
        "missing resumed event: {resumed_text}"
    );
}

#[tokio::test]
async fn acp_health_and_sessions_list() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());

    let (st, health) = send_json(&app, "GET", "/api/acp/health", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(health.get("agy_installed").is_some());
    assert_eq!(health["active_sessions"], 0);

    let (st, list) = send_json(&app, "GET", "/api/acp/sessions", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["total"], 0);

    let (st, missing) = send_json(&app, "GET", "/api/acp/sessions/does-not-exist", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(missing["detail"].as_str().is_some());
}

#[tokio::test]
async fn web_proxy_serves_spa_wasm_proxies_sse_and_returns_503_when_down() {
    let h = make_harness();
    let proj = h
        .state
        .repository
        .create_project("Proxy", "", "")
        .expect("proj");
    let ep = h
        .state
        .repository
        .create_episode(
            proj["id"].as_str().expect("id"),
            "P",
            "https://example.com/p1",
            "T",
            "flow",
        )
        .expect("ep");
    let job = h
        .state
        .repository
        .create_job(
            ep["id"].as_str().expect("eid"),
            "rewrite",
            Some(100),
            Some("llm"),
            Some("dp1"),
        )
        .expect("job");
    let jid = job["id"].as_str().expect("jid").to_string();
    h.state
        .repository
        .add_job_event(&jid, "info", "proxy-ev-1")
        .expect("ev1");
    h.state
        .repository
        .add_job_event(&jid, "info", "proxy-ev-2")
        .expect("ev2");

    // Bind real loopback TCP listener for the API server.
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind api");
    let api_addr = api_listener.local_addr().expect("api addr");
    let api_router = build_api_router(h.state.clone());
    let api_task = tokio::spawn(async move {
        let _ = axum::serve(api_listener, api_router).await;
    });

    // Prepare fake dist directory with index.html and a .wasm asset.
    let dist_dir: PathBuf = h._tmp.path().join("dist");
    fs::create_dir_all(&dist_dir).expect("dist");
    fs::write(
        dist_dir.join("index.html"),
        "<!doctype html><html><body>WASM</body></html>",
    )
    .expect("index");
    fs::write(dist_dir.join("app.wasm"), b"\0asm\x01\0\0\0").expect("wasm");

    let web_app = build_web_router(dist_dir.clone(), format!("http://{api_addr}"));

    // Every one of the 9 SPA routes returns HTTP 200 index.html.
    for route in SPA_ROUTES {
        let req = Request::builder()
            .uri(route)
            .body(Body::empty())
            .expect("req");
        let resp = web_app.clone().oneshot(req).await.expect("oneshot");
        assert_eq!(resp.status(), StatusCode::OK, "SPA route failed: {route}");
        let body = String::from_utf8_lossy(&collect_body(resp.into_body()).await).into_owned();
        assert!(body.contains("WASM"), "expected index.html for {route}");
    }

    // `.wasm` gets exact application/wasm MIME type.
    let req = Request::builder()
        .uri("/app.wasm")
        .body(Body::empty())
        .expect("req");
    let resp = web_app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/wasm")
    );

    // Proxies GET /api/health to live API.
    let (st, health) = send_json(&web_app, "GET", "/api/health", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["status"], "ok");

    // Proxies SSE /api/events and forwards Last-Event-ID! (create_job=1, proxy-ev-1=2, proxy-ev-2=3)
    let req = Request::builder()
        .uri("/api/events?replay=25&limit=3")
        .header("last-event-id", "2")
        .body(Body::empty())
        .expect("req");
    let resp = web_app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-cache, no-transform")
    );
    assert_eq!(
        resp.headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    let sse_text = String::from_utf8_lossy(&collect_body(resp.into_body()).await).into_owned();
    assert!(
        !sse_text.contains("proxy-ev-1"),
        "last-event-id was not forwarded: {sse_text}"
    );
    assert!(
        sse_text.contains("proxy-ev-2"),
        "missing resumed SSE event: {sse_text}"
    );

    api_task.abort();

    // Unreachable upstream returns 503 with `{ "detail": ... }`.
    let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind dead");
    let dead_addr = dead_listener.local_addr().expect("dead addr");
    drop(dead_listener);
    let dead_web = build_web_router(dist_dir, format!("http://{dead_addr}"));
    let (st, err) = send_json(&dead_web, "GET", "/api/health", None).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(err["detail"].as_str().unwrap_or("").contains("unavailable"));
}

#[tokio::test]
async fn batch_scene_upload_and_media_revision_and_helpers() {
    use studio_server::{mask_trace_payload, scrub_secret_text};

    // Unit checks on secret scrubbers.
    let scrubbed = scrub_secret_text("err https://u:p@host/p?api_key=XYZ&ok=1 Bearer tok123");
    assert!(!scrubbed.contains("u:p@"));
    assert!(!scrubbed.contains("XYZ"));
    assert!(!scrubbed.contains("tok123"));
    assert_eq!(mask_trace_payload(Some(&json!("not valid json"))), "");
    assert!(mask_trace_payload(Some(&json!(r#"{"token":"HIDE"}"#))).contains("***"));

    let h = make_harness();
    let proj = h
        .state
        .repository
        .create_project("Batch", "", "")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid").to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Batch Ep", "https://example.com/b1", "Story", "flow")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid").to_string();
    h.state
        .repository
        .update_episode_storyboard(
            &eid,
            &json!([
                { "number": 1, "narration": "First beat." },
                { "number": 2, "narration": "Second beat." }
            ]),
        )
        .expect("sb");
    h.state
        .repository
        .update_episode_status(&eid, "assets_approved")
        .expect("status");

    let app = build_api_router(h.state.clone());
    let boundary = "BATCHBOUND";
    let mut body = Vec::new();
    for (fname, data) in [
        ("shot-01.png", minimal_png_bytes()),
        ("image_02.png", minimal_png_bytes()),
    ] {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"images\"; filename=\"{fname}\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/episodes/{eid}/scene-images"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .expect("req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::OK);
    let updated: Value =
        serde_json::from_slice(&collect_body(resp.into_body()).await).expect("json");
    assert_eq!(updated["storyboard"][0]["asset_status"], "uploaded");
    assert_eq!(updated["storyboard"][1]["asset_status"], "uploaded");

    // Media revision moves awaiting_final_review -> assets_ready and clears video fields.
    h.state
        .repository
        .update_episode_storyboard(
            &eid,
            &json!([
                { "number": 1, "narration": "First beat.", "video_path": "/tmp/a.mp4", "video_status": "uploaded" }
            ]),
        )
        .expect("sb2");
    h.state
        .repository
        .update_episode_status(&eid, "awaiting_final_review")
        .expect("status2");
    let (st, rev) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{eid}/media-revision"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev["status"], "assets_ready");
    assert!(rev["storyboard"][0].get("video_path").is_none());
}

#[tokio::test]
async fn analytics_self_analysis_endpoint_returns_structured_report() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());
    let (st, res) = send_json(&app, "POST", "/api/analytics/analyze", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "res={res}");
    assert_eq!(res["ok"], json!(true));
    assert!(res["analysis"]["cohort_summary"].is_object());
    assert!(res["analysis"]["top_performers"].is_object());
    assert!(res["analysis"]["niche_outliers"].is_object());
    assert!(res["analysis"]["generated_learnings"].is_array());
}

#[tokio::test]
async fn autonomous_batch_worker_advances_queued_batch_status() {
    let h = make_harness();
    let proj = h
        .state
        .repository
        .create_project("AutoBatch", "Horror", "")
        .unwrap();
    let pid = proj["id"].as_str().unwrap().to_string();
    let ep = h
        .state
        .repository
        .create_episode(
            &pid,
            "Terminal Ep",
            "https://example.com/term",
            "Body text",
            "gemini",
        )
        .unwrap();
    let eid = ep["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&eid, "awaiting_final_review")
        .unwrap();
    let batch = h
        .state
        .repository
        .create_episode_batch(&pid, &[eid.clone()], "Test Batch", "gemini", "serialized")
        .unwrap();
    let bid = batch["id"].as_str().unwrap().to_string();
    let mut cooldowns = std::collections::HashMap::new();

    // Respects kill switch (returns false and leaves batch queued).
    h.state.repository.set_kill_switch(true, "pause").unwrap();
    let acted_paused =
        studio_server::server::process_one_queued_batch_step(&h.state, &mut cooldowns).await;
    assert!(!acted_paused);
    assert_eq!(
        h.state.repository.get_episode_batch(&bid).unwrap().unwrap()["status"],
        json!("queued")
    );

    // Clears kill switch -> marks all-terminal batch completed.
    h.state.repository.set_kill_switch(false, "").unwrap();
    let acted =
        studio_server::server::process_one_queued_batch_step(&h.state, &mut cooldowns).await;
    assert!(acted);
    assert_eq!(
        h.state.repository.get_episode_batch(&bid).unwrap().unwrap()["status"],
        json!("completed")
    );
}

#[tokio::test]
async fn youtube_oauth_start_callback_upserts_env_and_verifies() {
    use axum::routing::{get, post};
    use axum::{Json, Router};

    // Mock Google OAuth token + YouTube channels server.
    let mock_google = Router::new()
        .route(
            "/token",
            post(|body: String| async move {
                if body.contains("grant_type=authorization_code") && body.contains("code=valid-code")
                {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "access_token": "mock-access-token",
                            "refresh_token": "mock-refresh-token-SECRET",
                            "scope": "https://www.googleapis.com/auth/youtube.upload"
                        })),
                    )
                } else if body.contains("grant_type=authorization_code") && body.contains("code=no-refresh-code")
                {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "access_token": "mock-access-token-no-refresh",
                            "scope": "https://www.googleapis.com/auth/youtube.upload"
                        })),
                    )
                } else if body.contains("grant_type=refresh_token")
                    && body.contains("refresh_token=mock-refresh-token-SECRET")
                {
                    (
                        StatusCode::OK,
                        Json(json!({ "access_token": "mock-access-verified" })),
                    )
                } else {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "invalid_grant", "error_description": "expired" })),
                    )
                }
            }),
        )
        .route(
            "/youtube/v3/channels",
            get(|headers: axum::http::HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer mock-access-token" || auth == "Bearer mock-access-verified" {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "items": [{
                                "id": "UC_TEST_KANE",
                                "snippet": { "title": "Mr. Kane <Horror> & Tales" }
                            }]
                        })),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock google");
    let mock_addr = listener.local_addr().expect("mock addr");
    let mock_base = format!("http://{mock_addr}");
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_google).await;
    });

    let mut h = make_harness();
    fs::write(
        &h.state.env_path,
        "# Keep comment\nKEEP_VAR=stay\nNIGHTMARE_YOUTUBE_CLIENT_ID=test-cid\nNIGHTMARE_YOUTUBE_CLIENT_SECRET=test-csec-SECRET\nNIGHTMARE_YOUTUBE_REFRESH_TOKEN=old-expired-SECRET\n",
    )
    .expect("write env");
    h.state = h.state.with_youtube_oauth_endpoints(
        0,
        Some(format!("{mock_base}/token")),
        Some(format!("{mock_base}/youtube/v3")),
    );
    let app = build_api_router(h.state.clone());

    // 1. Verify detects expired token cleanly without leaking secrets.
    let (st, ver_bad) = send_json(&app, "POST", "/api/youtube/oauth/verify", None).await;
    assert_eq!(st, StatusCode::OK, "ver_bad={ver_bad}");
    assert_eq!(ver_bad["token_valid"], json!(false));
    assert!(ver_bad["error"].as_str().unwrap_or("").contains("invalid_grant"));
    assert!(!ver_bad.to_string().contains("test-csec-SECRET"));
    assert!(!ver_bad.to_string().contains("old-expired-SECRET"));

    // 2. Start OAuth listener (ephemeral port=0) -> returns auth_url and pending status.
    let (st, started) = send_json(&app, "POST", "/api/youtube/oauth/start", None).await;
    assert_eq!(st, StatusCode::OK, "started={started}");
    assert_eq!(started["session_status"], json!("pending"));
    let auth_url = started["auth_url"].as_str().expect("auth_url").to_string();
    let redirect_uri = started["redirect_uri"]
        .as_str()
        .expect("redirect_uri")
        .to_string();
    let parsed_auth = reqwest::Url::parse(&auth_url).expect("parse auth_url");
    let _csrf_state = parsed_auth
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .expect("state param");
    let client = reqwest::Client::new();
    let callback_port = reqwest::Url::parse(&redirect_uri)
        .expect("parse redirect")
        .port()
        .expect("callback port");
    assert!(!started.to_string().contains("test-csec-SECRET"));

    // Missing code is rejected without changing the existing token.
    let missing_code_cb = client
        .get(format!("http://127.0.0.1:{callback_port}/?state={_csrf_state}"))
        .send()
        .await
        .expect("missing code callback");
    assert_eq!(missing_code_cb.status(), StatusCode::BAD_REQUEST);
    let env_after_missing_code = fs::read_to_string(&h.state.env_path).expect("read env");
    assert!(env_after_missing_code.contains("old-expired-SECRET"));

    // 3. CSRF mismatch rejected with 400 and does NOT overwrite .env.
    let bad_cb = client
        .get(format!(
            "http://127.0.0.1:{callback_port}/?code=valid-code&state=wrong-state"
        ))
        .send()
        .await
        .expect("bad callback");
    assert_eq!(bad_cb.status(), StatusCode::BAD_REQUEST);
    let env_after_bad = fs::read_to_string(&h.state.env_path).expect("read env");
    assert!(env_after_bad.contains("old-expired-SECRET"));

    // 4. Start again and hit callback with valid code + matching state.
    let (st2, started2) = send_json(&app, "POST", "/api/youtube/oauth/start", None).await;
    assert_eq!(st2, StatusCode::OK, "started2={started2}");
    let auth_url2 = started2["auth_url"].as_str().expect("auth_url2");
    let redirect_uri2 = started2["redirect_uri"].as_str().expect("redirect_uri2");
    assert_eq!(started2["session_status"], json!("pending"));
    assert_ne!(auth_url, auth_url2, "a new start must replace the prior pending session");
    assert_ne!(redirect_uri, redirect_uri2, "a new start must own a fresh loopback listener");
    let state2 = reqwest::Url::parse(auth_url2)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    let port2 = reqwest::Url::parse(redirect_uri2).unwrap().port().unwrap();

    let ok_cb = client
        .get(format!(
            "http://127.0.0.1:{port2}/?code=valid-code&state={state2}"
        ))
        .send()
        .await
        .expect("ok callback");
    assert_eq!(ok_cb.status(), StatusCode::OK);
    let html = ok_cb.text().await.expect("html");
    assert!(html.contains("Mr. Kane &lt;Horror&gt; &amp; Tales"));
    assert!(!html.contains("mock-refresh-token-SECRET"));

    // 5. .env updated atomically preserving comments & unrelated vars.
    let env_after = fs::read_to_string(&h.state.env_path).expect("read updated env");
    assert!(env_after.contains("# Keep comment"));
    assert!(env_after.contains("KEEP_VAR=stay"));
    assert!(env_after.contains("NIGHTMARE_YOUTUBE_REFRESH_TOKEN=mock-refresh-token-SECRET"));
    assert!(env_after.contains("NIGHTMARE_YOUTUBE_CHANNEL_ID=UC_TEST_KANE"));
    assert!(!env_after.contains("old-expired-SECRET"));

    // 6. Status endpoint shows completed & zero secrets after the successful callback.
    let (st3, status) = send_json(&app, "GET", "/api/youtube/oauth/status", None).await;
    assert_eq!(st3, StatusCode::OK);
    assert_eq!(status["session_status"], json!("completed"));
    assert_eq!(status["token_valid"], json!(true));
    assert_eq!(status["channel_id"], json!("UC_TEST_KANE"));
    assert!(!status.to_string().contains("mock-refresh-token-SECRET"));
    assert!(!status.to_string().contains("test-csec-SECRET"));

    // 7. A successful exchange without refresh_token must not overwrite the token.
    let (st3b, started3b) = send_json(&app, "POST", "/api/youtube/oauth/start", None).await;
    assert_eq!(st3b, StatusCode::OK);
    let auth_url3b = started3b["auth_url"].as_str().expect("auth_url3b");
    let redirect_uri3b = started3b["redirect_uri"].as_str().expect("redirect_uri3b");
    let state3b = reqwest::Url::parse(auth_url3b)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    let port3b = reqwest::Url::parse(redirect_uri3b).unwrap().port().unwrap();
    let no_refresh_cb = client
        .get(format!("http://127.0.0.1:{port3b}/?code=no-refresh-code&state={state3b}"))
        .send()
        .await
        .expect("no refresh callback");
    assert_eq!(no_refresh_cb.status(), StatusCode::BAD_REQUEST);
    let env_after_no_refresh = fs::read_to_string(&h.state.env_path).expect("read env");
    assert!(env_after_no_refresh.contains("NIGHTMARE_YOUTUBE_REFRESH_TOKEN=mock-refresh-token-SECRET"));

    // 8. Verify endpoint confirms the original token remains valid.
    let (st4, ver_ok) = send_json(&app, "POST", "/api/youtube/oauth/verify", None).await;
    assert_eq!(st4, StatusCode::OK);
    assert_eq!(ver_ok["token_valid"], json!(true));

    // Verify /api/providers reflects live .env readiness too.
    let (st5, provs) = send_json(&app, "GET", "/api/providers", None).await;
    assert_eq!(st5, StatusCode::OK);
    assert_eq!(provs["youtube"]["configured"], json!(true));

    mock_task.abort();
}

#[tokio::test]
async fn youtube_oauth_rejects_occupied_port_and_expires_pending_status() {
    let mut h = make_harness();
    fs::write(
        &h.state.env_path,
        "NIGHTMARE_YOUTUBE_CLIENT_ID=test-cid\nNIGHTMARE_YOUTUBE_CLIENT_SECRET=test-csec\n",
    )
    .expect("write oauth env");

    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind occupied port");
    let port = occupied.local_addr().expect("occupied addr").port();
    h.state = h.state.with_youtube_oauth_endpoints(port, None, None);
    let app = build_api_router(h.state.clone());
    let (status, body) = send_json(&app, "POST", "/api/youtube/oauth/start", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let port_error = body["detail"].as_str().unwrap_or("");
    assert!(!port_error.is_empty());
    assert!(port_error.to_ascii_lowercase().contains("cổng") || port_error.to_ascii_lowercase().contains("port"));
    drop(occupied);

    {
        let mut session = h.state.youtube_oauth.write().await;
        session.session_status = "pending".to_string();
        session.auth_url = Some("https://accounts.google.test/oauth?state=expired".to_string());
        session.expires_at = Some("2000-01-01T00:00:00Z".to_string());
    }
    let (status, body) = send_json(&app, "GET", "/api/youtube/oauth/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session_status"], json!("error"));
    assert!(body["error"].as_str().unwrap_or("").contains("hết hạn"));
    assert!(body["auth_url"].is_null());
}

#[tokio::test]
async fn batch_worker_promotes_discovered_episode_to_selected() {
    let h = make_harness();
    let proj = h
        .state
        .repository
        .create_project("AutoPromote", "Horror", "")
        .unwrap();
    let pid = proj["id"].as_str().unwrap().to_string();
    let ep = h
        .state
        .repository
        .create_episode(
            &pid,
            "Discovered Ep",
            "https://example.com/disc",
            "A creepy story in the basement.",
            "gemini",
        )
        .unwrap();
    let eid = ep["id"].as_str().unwrap().to_string();
    assert_eq!(ep["status"], json!("discovered"));
    let batch = h
        .state
        .repository
        .create_episode_batch(&pid, &[eid.clone()], "Promote Batch", "gemini", "serialized")
        .unwrap();
    let bid = batch["id"].as_str().unwrap().to_string();
    let mut cooldowns = std::collections::HashMap::new();

    let acted =
        studio_server::server::process_one_queued_batch_step(&h.state, &mut cooldowns).await;
    assert!(acted);
    let after = h.state.repository.get_episode(&eid).unwrap().unwrap();
    assert_ne!(
        after["status"],
        json!("discovered"),
        "batch worker must promote discovered -> selected before resume"
    );
    assert_eq!(
        h.state.repository.get_episode_batch(&bid).unwrap().unwrap()["status"],
        json!("running")
    );
}

#[tokio::test]
async fn mode_a_manual_flow_is_isolated_and_requires_explicit_confirmation() {
    let h = make_harness();
    let project = h.state.repository.create_project("Mode A", "", "").unwrap();
    let pid = project["id"].as_str().unwrap();
    let app = build_api_router(h.state.clone());

    let (status, episode) = send_json(
        &app,
        "POST",
        "/api/episodes/mode-a",
        Some(json!({
            "project_id": pid,
            "title": "Manual fallback episode",
            "source_url": "https://example.com/manual-mode-a",
            "source_text": "A story that needs a human-rendered scene.",
            "production_mode": "flow"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(episode["production_mode"], "flow");
    let eid = episode["id"].as_str().unwrap();

    let task = h
        .state
        .repository
        .create_manual_task(
            eid,
            1,
            "main",
            "Mode A provider unavailable after 3 attempts",
            "A dark hallway, image prompt snapshot",
            "Slow forward camera movement, video prompt snapshot",
            &json!([{"role":"reference", "filename":"hallway.png"}]),
        )
        .unwrap();
    let tid = task["id"].as_str().unwrap();

    let (status, workspace) = send_json(
        &app,
        "GET",
        &format!("/api/episodes/{eid}/mode-a-manual"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(workspace["mode"], "A");
    assert_eq!(workspace["tasks"][0]["image_prompt_snapshot"], "A dark hallway, image prompt snapshot");
    assert_eq!(workspace["tasks"][0]["video_prompt_snapshot"], "Slow forward camera movement, video prompt snapshot");

    let boundary = "MODEA_BOUNDARY";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"role\"\r\n\r\noutput_image\r\n").as_bytes());
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"scene.png\"\r\nContent-Type: image/png\r\n\r\n").as_bytes());
    body.extend_from_slice(&minimal_png_bytes());
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/episodes/{eid}/mode-a-manual/{tid}/upload"))
                .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let (status, before_confirm) = send_json(
        &app,
        "GET",
        &format!("/api/episodes/{eid}/mode-a-manual"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before_confirm["tasks"][0]["status"], "needs_manual_media");

    let (status, _) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{eid}/mode-a-manual/{tid}/confirm"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "video is still required");

    let other = h
        .state
        .repository
        .create_episode(pid, "Mode C", "https://example.com/mode-c", "text", "gemini")
        .unwrap();
    let other_id = other["id"].as_str().unwrap();
    let response = app
        .oneshot(Request::builder().uri(format!("/api/episodes/{other_id}/mode-a-manual")).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

// STORYBOARD_VIEW_SPEC: per-scene media status contract — missing image/video
// flags, media URLs only when files exist, manual_task mapping, counts.
#[tokio::test]
async fn storyboard_view_reports_missing_media_and_manual_tasks() {
    let h = make_harness();
    let proj = h
        .state
        .repository
        .create_project("Sb Proj", "", "")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid").to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Sb Ep", "https://example.com/sb1", "Text", "flow")
        .expect("ep");
    let eid = ep["id"].as_str().expect("eid").to_string();

    // Scene 1: image + video files on disk (real files, not just paths).
    // Scene 2: nothing on disk → both missing.
    let out_dir = h.state.outputs_root.join(&eid);
    let frames = out_dir.join("starting_frames");
    let clips = out_dir.join("clips");
    fs::create_dir_all(&frames).expect("frames");
    fs::create_dir_all(&clips).expect("clips");
    let img = frames.join("scene-001.png");
    fs::write(&img, b"PNG").expect("img");
    let vid = clips.join("scene-001.mp4");
    fs::write(&vid, b"MP4").expect("vid");

    h.state
        .repository
        .update_episode_storyboard(
            &eid,
            &json!([
                { "number": 1, "narration": "Has media.",
                  "starting_frame_path": img.to_string_lossy(),
                  "video_path": vid.to_string_lossy(),
                  "prompt": "dark corridor image prompt",
                  "motion_prompt": "slow push in video prompt" },
                { "number": 2, "narration": "Missing both." }
            ]),
        )
        .expect("storyboard");
    // Open manual task for scene 2 so it maps into manual_task.
    h.state
        .repository
        .create_manual_task(&eid, 2, "main", "test fallback", "img prompt", "video prompt", &json!([]))
        .expect("manual task");

    let app = build_api_router(h.state.clone());
    let (status, body) = send_json(&app, "GET", &format!("/api/episodes/{eid}/storyboard-view"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_scenes"], json!(2));
    assert_eq!(body["missing_image_count"], json!(1));
    assert_eq!(body["missing_video_count"], json!(1));
    assert_eq!(body["complete_scenes"], json!(1));

    let scenes = body["scenes"].as_array().expect("scenes array");
    let s1 = scenes.iter().find(|s| s["scene_number"] == json!(1)).expect("s1");
    assert_eq!(s1["image_missing"], json!(false));
    assert_eq!(s1["video_missing"], json!(false));
    // Media URL must be relative to the episode output dir (no duplicated episode id),
    // matching `GET /api/media/episode/{id}/{rel}`.
    assert_eq!(
        s1["image_url"],
        json!(format!("/api/media/episode/{eid}/starting_frames/scene-001.png"))
    );
    assert_eq!(
        s1["video_url"],
        json!(format!("/api/media/episode/{eid}/clips/scene-001.mp4"))
    );
    assert_eq!(s1["image_prompt"], json!("dark corridor image prompt"));
    assert_eq!(s1["video_prompt"], json!("slow push in video prompt"));
    assert_eq!(s1["needs_manual"], json!(false));

    let s2 = scenes.iter().find(|s| s["scene_number"] == json!(2)).expect("s2");
    assert_eq!(s2["image_missing"], json!(true));
    assert_eq!(s2["video_missing"], json!(true));
    assert!(s2["image_url"].is_null());
    assert!(s2["video_url"].is_null());
    assert_eq!(s2["needs_manual"], json!(true));
    assert_eq!(s2["manual_task"]["status"], json!("needs_manual_media"));

    // 404 for unknown episode.
    let (status, _) = send_json(&app, "GET", "/api/episodes/nonexistent/storyboard-view", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn storyboard_view_resolves_mode_c_specs_assets_clips_and_audio() {
    let h = make_harness();
    let proj = h.state.repository.create_project("Mode C SB", "", "").unwrap();
    let pid = proj["id"].as_str().unwrap().to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Subway Rule", "https://example.com/mc-sb", "Text", "gemini")
        .unwrap();
    let eid = ep["id"].as_str().unwrap().to_string();

    let out_dir = h.state.outputs_root.join(&eid);
    let assets_dir = out_dir.join("assets");
    let audio_story_dir = out_dir.join("audio_story");
    let clips_dir = out_dir.join("clips");
    fs::create_dir_all(&assets_dir).unwrap();
    fs::create_dir_all(&audio_story_dir).unwrap();
    fs::create_dir_all(&clips_dir).unwrap();
    let bg = assets_dir.join("background_bg_01_subway_tunnel.png");
    let ch = assets_dir.join("character_jackson.png");
    let clip = clips_dir.join("scene-001.mp4");
    let aud = audio_story_dir.join("scene-001.mp3");
    let master_aud = out_dir.join("master_story_voiceover.wav");
    let master_vid = out_dir.join("final_master_with_voiceover.mp4");
    fs::write(&bg, minimal_png_bytes()).unwrap();
    fs::write(&ch, minimal_png_bytes()).unwrap();
    fs::write(&clip, b"MP4").unwrap();
    fs::write(&aud, b"ID3AUDIO").unwrap();
    fs::write(&master_aud, b"RIFFWAVE").unwrap();
    fs::write(&master_vid, b"MASTERMP4").unwrap();

    h.state
        .repository
        .update_episode_storyboard(
            &eid,
            &json!([{
                "number": 1,
                "narration": "Jackson's mouth was open wide.",
                "shot_type": "Medium shot",
                "environment": "Subway tunnel",
                "subject": "Jackson",
                "visual_description": "Dark subway tunnel with amber emergency lights",
                "audio_duration_seconds": 6.92,
                "video_path": clip.to_string_lossy()
            }]),
        )
        .unwrap();
    h.state
        .repository
        .upsert_spec(
            &eid,
            1,
            &json!({
                "scene_number": 1,
                "template": "comic_scene_v2.html",
                "duration_seconds": 6.92,
                "assets": {
                    "background": "background_bg_01_subway_tunnel",
                    "character": "character_jackson"
                }
            }),
            "comic_scene_v2.html",
        )
        .unwrap();

    let app = build_api_router(h.state.clone());
    let (status, body) = send_json(&app, "GET", &format!("/api/episodes/{eid}/storyboard-view"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["production_mode"], json!("gemini"));
    assert_eq!(body["total_scenes"], json!(1));
    assert_eq!(body["missing_image_count"], json!(0));
    assert_eq!(body["missing_video_count"], json!(0));
    assert_eq!(body["missing_audio_count"], json!(0));
    assert_eq!(
        body["master_audio_url"],
        json!(format!("/api/media/episode/{eid}/master_story_voiceover.wav"))
    );
    assert_eq!(
        body["master_video_url"],
        json!(format!("/api/media/episode/{eid}/final_master_with_voiceover.mp4"))
    );
    assert_eq!(body["art_assets"].as_array().unwrap().len(), 2);

    let s1 = &body["scenes"][0];
    assert_eq!(s1["image_missing"], json!(false));
    assert_eq!(s1["video_missing"], json!(false));
    assert_eq!(s1["audio_missing"], json!(false));
    assert_eq!(
        s1["image_url"],
        json!(format!("/api/media/episode/{eid}/assets/background_bg_01_subway_tunnel.png"))
    );
    assert_eq!(
        s1["character_image_url"],
        json!(format!("/api/media/episode/{eid}/assets/character_jackson.png"))
    );
    assert_eq!(
        s1["video_url"],
        json!(format!("/api/media/episode/{eid}/clips/scene-001.mp4"))
    );
    assert_eq!(
        s1["audio_url"],
        json!(format!("/api/media/episode/{eid}/audio_story/scene-001.mp3"))
    );
    assert_eq!(s1["template"], json!("comic_scene_v2.html"));
    assert_eq!(s1["environment"], json!("Subway tunnel"));
    assert_eq!(s1["subject"], json!("Jackson"));
}

#[tokio::test]
async fn storyboard_view_resolves_mode_b_png_specs_clips_voiced_and_audio() {
    let h = make_harness();
    let proj = h.state.repository.create_project("Mode B SB", "", "").unwrap();
    let pid = proj["id"].as_str().unwrap().to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Beacon", "https://example.com/mb-sb", "Text", "code")
        .unwrap();
    let eid = ep["id"].as_str().unwrap().to_string();

    let out_dir = h.state.outputs_root.join(&eid);
    let assets_dir = out_dir.join("assets");
    let audio_dir = out_dir.join("audio");
    let clips_voiced_dir = out_dir.join("clips_voiced");
    fs::create_dir_all(&assets_dir).unwrap();
    fs::create_dir_all(&audio_dir).unwrap();
    fs::create_dir_all(&clips_voiced_dir).unwrap();
    fs::write(assets_dir.join("bg_study.png"), minimal_png_bytes()).unwrap();
    fs::write(assets_dir.join("victor_closed.png"), minimal_png_bytes()).unwrap();
    fs::write(clips_voiced_dir.join("scene-001.mp4"), b"VOICEDMP4").unwrap();
    fs::write(audio_dir.join("scene-001.mp3"), b"ID3AUDIO").unwrap();
    fs::write(out_dir.join("full_voiceover.mp3"), b"FULLAUDIO").unwrap();

    h.state
        .repository
        .update_episode_storyboard(
            &eid,
            &json!([{
                "scene_number": 1,
                "narration": "People imagine lighthouses exist to warn ships.",
                "background": "bg_study.png",
                "target_duration": 7.82
            }]),
        )
        .unwrap();
    h.state
        .repository
        .upsert_spec(
            &eid,
            1,
            &json!({
                "scene_number": 1,
                "template": "talking_character_v1.html",
                "duration_seconds": 7.82,
                "assets": {
                    "background": "bg_study.png",
                    "character": "victor_closed.png"
                }
            }),
            "talking_character_v1.html",
        )
        .unwrap();

    let app = build_api_router(h.state.clone());
    let (status, body) = send_json(&app, "GET", &format!("/api/episodes/{eid}/storyboard-view"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["production_mode"], json!("code"));
    assert_eq!(body["total_scenes"], json!(1));
    assert_eq!(body["missing_image_count"], json!(0));
    assert_eq!(body["missing_video_count"], json!(0));
    assert_eq!(body["missing_audio_count"], json!(0));
    assert_eq!(
        body["master_audio_url"],
        json!(format!("/api/media/episode/{eid}/full_voiceover.mp3"))
    );
    let s1 = &body["scenes"][0];
    assert_eq!(
        s1["image_url"],
        json!(format!("/api/media/episode/{eid}/assets/bg_study.png"))
    );
    assert_eq!(
        s1["character_image_url"],
        json!(format!("/api/media/episode/{eid}/assets/victor_closed.png"))
    );
    assert_eq!(
        s1["video_url"],
        json!(format!("/api/media/episode/{eid}/clips_voiced/scene-001.mp4"))
    );
    assert_eq!(
        s1["audio_url"],
        json!(format!("/api/media/episode/{eid}/audio/scene-001.mp3"))
    );
    assert_eq!(s1["duration_seconds"], json!(7.82));
}

#[tokio::test]
async fn episodes_payloads_always_include_blocked_reason_string() {
    let h = make_harness();
    let proj = h.state.repository.create_project("L5 Proj", "", "").unwrap();
    let pid = proj["id"].as_str().unwrap();
    let ep = h
        .state
        .repository
        .create_episode(pid, "L5 Ep", "https://example.com/l5", "text", "flow")
        .unwrap();
    let eid = ep["id"].as_str().unwrap();
    let app = build_api_router(h.state.clone());

    let (status, list) = send_json(&app, "GET", "/api/episodes", None).await;
    assert_eq!(status, StatusCode::OK);
    let list = list.as_array().expect("list array");
    let listed = list.iter().find(|e| e["id"] == json!(eid)).expect("episode in list");
    assert!(listed["blocked_reason"].is_string(), "list payload: {listed}");

    let (status, detail) = send_json(&app, "GET", &format!("/api/episodes/{eid}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["blocked_reason"], json!(""), "detail payload: {detail}");

    h.state
        .repository
        .set_episode_blocked_reason(eid, "quota_wait:daily")
        .unwrap();
    let (_status, detail) = send_json(&app, "GET", &format!("/api/episodes/{eid}"), None).await;
    assert_eq!(detail["blocked_reason"], json!("quota_wait:daily"));
}

#[tokio::test]
async fn mode_a_upload_wires_media_and_confirm_resumes_pipeline() {
    let h = make_harness();
    let proj = h.state.repository.create_project("L2 Proj", "", "").unwrap();
    let pid = proj["id"].as_str().unwrap();
    let ep = h
        .state
        .repository
        .create_episode(pid, "L2 Ep", "https://example.com/l2", "text", "flow")
        .unwrap();
    let eid = ep["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&eid, "audio_ready")
        .unwrap();

    let out_dir = h.state.outputs_root.join(&eid);
    let frames = out_dir.join("starting_frames");
    fs::create_dir_all(&frames).unwrap();
    let img = frames.join("scene-001.png");
    fs::write(&img, minimal_png_bytes()).unwrap();
    h.state
        .repository
        .update_episode_storyboard(
            &eid,
            &json!([{
                "number": 1,
                "narration": "Scene one.",
                "starting_frame_path": img.to_string_lossy(),
                "asset_path": img.to_string_lossy(),
            }]),
        )
        .unwrap();
    let task = h
        .state
        .repository
        .create_manual_task(&eid, 1, "main", "fallback", "img prompt", "video prompt", &json!([]))
        .unwrap();
    let tid = task["id"].as_str().unwrap().to_string();
    let app = build_api_router(h.state.clone());

    let boundary = "L2_BOUNDARY";
    let video_bytes = b"\x00\x00\x00\x18ftypmp42FAKEVIDEO".to_vec();
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"role\"\r\n\r\noutput_video\r\n").as_bytes());
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"scene.mp4\"\r\nContent-Type: video/mp4\r\n\r\n").as_bytes());
    body.extend_from_slice(&video_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/episodes/{eid}/mode-a-manual/{tid}/upload"))
                .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let clip = out_dir.join("clips").join("scene-001.mp4");
    assert_eq!(fs::read(&clip).unwrap(), video_bytes);

    let (status, view) = send_json(&app, "GET", &format!("/api/episodes/{eid}/storyboard-view"), None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let scene = &view["scenes"][0];
    assert_eq!(scene["video_missing"], json!(false), "{view}");
    assert_eq!(scene["manual_task"]["missing"], json!([]), "{view}");

    let mut img_body = Vec::new();
    img_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"role\"\r\n\r\noutput_image\r\n").as_bytes());
    img_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"scene.png\"\r\nContent-Type: image/png\r\n\r\n").as_bytes());
    img_body.extend_from_slice(&minimal_png_bytes());
    img_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/episodes/{eid}/mode-a-manual/{tid}/upload"))
                .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
                .body(Body::from(img_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let (status, confirmed) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{eid}/mode-a-manual/{tid}/confirm"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{confirmed}");
    assert_eq!(confirmed["status"], json!("accepted"));

    let mut jobs = Vec::new();
    for _ in 0..200 {
        jobs = h.state.repository.list_jobs(&eid).unwrap();
        if jobs.iter().any(|j| j["kind"] == json!("video")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        jobs.iter().any(|j| j["kind"] == json!("video")),
        "confirm should resume pipeline and enqueue a video job: {jobs:?}"
    );
}

#[tokio::test]
async fn resume_endpoint_starts_pipeline_for_audio_ready_episode() {
    let h = make_harness();
    let proj = h.state.repository.create_project("L3 Proj", "", "").unwrap();
    let pid = proj["id"].as_str().unwrap();
    let ep = h
        .state
        .repository
        .create_episode(pid, "L3 Ep", "https://example.com/l3", "text", "flow")
        .unwrap();
    let eid = ep["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&eid, "audio_ready")
        .unwrap();
    h.state
        .repository
        .update_episode_storyboard(&eid, &json!([]))
        .unwrap();
    let app = build_api_router(h.state.clone());

    let (status, body) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{eid}/resume"),
        Some(json!({ "approve_all": true })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], json!("started"));
    assert_eq!(body["approve_all"], json!(true));

    let mut jobs = Vec::new();
    for _ in 0..200 {
        jobs = h.state.repository.list_jobs(&eid).unwrap();
        if jobs.iter().any(|j| j["kind"] == json!("video")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        jobs.iter().any(|j| j["kind"] == json!("video")),
        "resume should enqueue a video job: {jobs:?}"
    );

    let (status, _) = send_json(
        &app,
        "POST",
        "/api/episodes/nope/resume",
        Some(json!({ "approve_all": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn providers_models_dead_gateway_and_settings_model_roundtrip() {
    let h = make_harness();
    let mut state = h.state.clone();
    state.media_settings.muse2api_url = "http://127.0.0.1:18610".to_string();
    state.media_settings.muse2api_api_key = String::new();
    state.provider_settings.router_base_url = "http://127.0.0.1:9/v1".to_string();
    state.provider_settings.router_api_key = "rt-secret-never-leak".to_string();
    let app = build_api_router(state.clone());
    let proj = state
        .repository
        .create_project("Models Proj", "", "")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid").to_string();

    // Missing gateway key -> HTTP 200, every model dead with a clear reason, no secrets.
    let (st, models) = send_json(&app, "GET", "/api/providers/models", None).await;
    assert_eq!(st, StatusCode::OK);
    for key in ["llm", "image", "video", "flow_profiles", "checked_at"] {
        assert!(models.get(key).is_some(), "missing {key}: {models}");
    }
    for list in ["llm", "image", "video"] {
        let arr = models[list].as_array().expect(list);
        assert!(!arr.is_empty(), "{list} must include catalog");
        for m in arr {
            assert_eq!(m["alive"], json!(false), "{m}");
            assert!(m["reason"].as_str().is_some_and(|r| !r.is_empty()), "{m}");
        }
    }
    let raw = models.to_string();
    assert!(!raw.contains("rt-secret-never-leak"));
    assert!(!raw.contains("sk-super-secret"));

    // refresh-credits stays 200 when gateway is dead.
    let (st, refreshed) = send_json(
        &app,
        "POST",
        "/api/providers/models/refresh-credits",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(refreshed.get("refresh_error").is_some());
    assert!(!refreshed.to_string().contains("rt-secret-never-leak"));

    // PATCH /api/settings normalizes fallback lists and persists resolution/LLM model.
    let (st, updated) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({
            "project_id": pid,
            "mode_a_llm_model": "muse-spark",
            "mode_a_image_model": "flow-image",
            "mode_a_video_model": "flow-video",
            "mode_a_llm_fallback_models": [" minh ", "", "muse-spark", "minh", "gpt-4o-mini"],
            "mode_a_image_fallback_models": ["muse-image-2.0", "flow-image", "muse-image-2.0"],
            "mode_a_video_fallback_models": null,
            "mode_a_video_resolution": "360p"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{updated}");
    let cfg = &updated["editable_config"];
    assert_eq!(cfg["mode_a_llm_model"], json!("muse-spark"));
    assert_eq!(cfg["mode_a_llm_fallback_models"], json!(["minh", "gpt-4o-mini"]));
    assert_eq!(cfg["mode_a_image_fallback_models"], json!(["muse-image-2.0"]));
    assert_eq!(cfg["mode_a_video_model"], json!("flow-video"));
    assert_eq!(cfg["mode_a_video_fallback_models"], json!([]));
    assert_eq!(cfg["mode_a_video_resolution"], json!("360p"));

    let (st, fetched) = send_json(&app, "GET", &format!("/api/settings?project_id={pid}"), None).await;
    assert_eq!(st, StatusCode::OK);
    let cfg = &fetched["editable_config"];
    assert_eq!(cfg["mode_a_llm_model"], json!("muse-spark"));
    assert_eq!(cfg["mode_a_llm_fallback_models"], json!(["minh", "gpt-4o-mini"]));
    assert_eq!(cfg["mode_a_image_fallback_models"], json!(["muse-image-2.0"]));
    assert_eq!(cfg["mode_a_video_fallback_models"], json!([]));
    assert_eq!(cfg["mode_a_video_resolution"], json!("360p"));

    // Validation: main LLM required; resolution limited to 360p/720p.
    let (st, _) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({ "project_id": pid, "mode_a_llm_model": "  " })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let (st, _) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({ "project_id": pid, "mode_a_video_resolution": "1080p" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn providers_models_mocked_gateway_reports_alive_and_refreshes_credits() {
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let credits_calls = Arc::new(AtomicUsize::new(0));
    let cc = credits_calls.clone();
    let mock = Router::new()
        .route(
            "/v1/models",
            axum::routing::get(|| async {
                Json(json!({
                    "data": [
                        {"id": "flow-image", "profiles": ["Ava"]},
                        {"id": "flow-video", "profiles": ["Ava"]},
                        {"id": "muse-image-2.0"},
                        {"id": "muse-spark", "roles": ["chat"]}
                    ]
                }))
            }),
        )
        .route(
            "/admin/flow/profiles",
            axum::routing::get(|| async {
                Json(json!({
                    "profiles": [{
                        "name": "Ava",
                        "selected": true,
                        "isDefault": false,
                        "missing": false,
                        "credits": 100,
                        "credits_limit": 100,
                        "credits_reset_at": 1893456000
                    }]
                }))
            }),
        )
        .route(
            "/admin/flow/credits",
            post(move || {
                let cc = cc.clone();
                async move {
                    cc.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let h = make_harness();
    let mut state = h.state.clone();
    state.media_settings.muse2api_url = format!("http://{addr}");
    state.media_settings.muse2api_api_key = "gw-test-key".to_string();
    state.media_settings.muse2api_image_model = "flow-image".to_string();
    state.media_settings.muse2api_video_model = "flow-video".to_string();
    state.media_settings.muse2api_video_duration = 6;
    state.media_settings.muse2api_video_resolution = "720p".to_string();
    state.provider_settings.router_base_url = "http://127.0.0.1:9/v1".to_string();
    state.provider_settings.llm_model = "muse-spark".to_string();
    state.provider_settings.llm_fallback_models = Vec::new();
    state.provider_settings.llm_fallback_model = String::new();
    let app = build_api_router(state);

    let (st, models) = send_json(&app, "GET", "/api/providers/models", None).await;
    assert_eq!(st, StatusCode::OK, "{models}");
    assert_eq!(models["flow_profiles"][0]["name"], json!("Ava"));
    assert_eq!(models["flow_profiles"][0]["credits"], json!(100));
    assert_eq!(models["flow_profiles"][0]["credits_limit"], json!(100));
    assert_eq!(models["flow_profiles"][0]["credits_reset_at"], json!(1893456000));
    assert!(!models.to_string().contains("gw-test-key"));
    let image_flow = models["image"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == json!("flow-image"))
        .unwrap();
    assert_eq!(image_flow["alive"], json!(true), "{image_flow}");
    let video_flow = models["video"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == json!("flow-video"))
        .unwrap();
    assert_eq!(video_flow["alive"], json!(true), "{video_flow}");
    let llm_spark = models["llm"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == json!("muse-spark"))
        .unwrap();
    assert_eq!(llm_spark["alive"], json!(true));
    assert!(llm_spark["roles"].as_array().unwrap().iter().any(|r| r == "chat"));

    let (st, refreshed) = send_json(
        &app,
        "POST",
        "/api/providers/models/refresh-credits",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{refreshed}");
    assert!(refreshed.get("refresh_error").is_none(), "{refreshed}");
    assert_eq!(refreshed["flow_profiles"][0]["credits"], json!(100));
    assert_eq!(credits_calls.load(Ordering::SeqCst), 1);
}

// ── Auto production scheduler (openspec auto-production-scheduler) ──────────

fn scheduler_policy_path(h: &TestHarness) -> PathBuf {
    h.state.config_dir.join("prompt").join("channel_manager.yaml")
}

fn update_scheduler_policy<F: FnOnce(&mut Value)>(h: &TestHarness, f: F) {
    let path = scheduler_policy_path(h);
    let raw = fs::read_to_string(&path).unwrap_or_default();
    let mut value: Value = serde_yaml::from_str(&raw).unwrap_or_else(|_| json!({}));
    if !value.is_object() {
        value = json!({});
    }
    f(&mut value);
    fs::write(&path, serde_yaml::to_string(&value).expect("serialize policy")).expect("write policy");
}

fn set_schedule(h: &TestHarness, flow: (bool, &str), code: (bool, &str), gemini: (bool, &str)) {
    update_scheduler_policy(h, |p| {
        p["production_schedules"] = json!({
            "flow": {"enabled": flow.0, "cron_local": flow.1},
            "code": {"enabled": code.0, "cron_local": code.1},
            "gemini": {"enabled": gemini.0, "cron_local": gemini.1},
        });
        if p.get("daily_publish_schedule").map(Value::is_object) != Some(true) {
            p["daily_publish_schedule"] = json!({"enabled": false, "timezone": "Asia/Ho_Chi_Minh"});
        } else {
            p["daily_publish_schedule"]["timezone"] = json!("Asia/Ho_Chi_Minh");
        }
    });
}

fn scheduler_cfg() -> studio_server::server::SchedulerConfig {
    studio_server::server::SchedulerConfig {
        max_attempts_per_day: 3,
        discover_backoff_seconds: 600,
    }
}

async fn wait_pipeline_idle(state: &AppState) {
    for _ in 0..400 {
        if !state.pipeline_busy() {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("pipeline guard was not released in time");
}

#[tokio::test]
async fn schedule_settings_roundtrip_validation_and_legacy() {
    let h = make_harness();
    h.state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap();
    let app = build_api_router(h.state.clone());

    let (st, body) = send_json(&app, "GET", "/api/settings", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["production_schedules"]["flow"]["enabled"], json!(true));
    assert_eq!(
        body["production_schedules"]["flow"]["cron_local"],
        json!("0 9 * * *")
    );
    assert_eq!(body["production_schedules"]["code"]["enabled"], json!(false));
    assert_eq!(body["production_schedules"]["gemini"]["enabled"], json!(false));
    assert_eq!(body["timezone"], json!("Asia/Ho_Chi_Minh"));
    assert_eq!(
        body["editable_config"]["production_schedules"]["gemini"]["enabled"],
        json!(false)
    );

    let policy_path = scheduler_policy_path(&h);
    let before: Value = serde_yaml::from_str(&fs::read_to_string(&policy_path).unwrap()).unwrap();
    let other_key_before = before["retention_rules"].clone();
    assert!(!other_key_before.is_null());
    assert_eq!(before["production_schedules"]["flow"]["enabled"], json!(true));

    // PUT (UI path) updates gemini only, preserves other policy keys.
    let (st, body) = send_json(
        &app,
        "PUT",
        "/api/settings",
        Some(json!({
            "production_schedules": {
                "flow": {"enabled": true, "cron_local": "0 9 * * *"},
                "code": {"enabled": false, "cron_local": "0 9 * * *"},
                "gemini": {"enabled": true, "cron_local": "30 14 * * *"}
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["production_schedules"]["gemini"]["enabled"], json!(true));
    assert_eq!(
        body["production_schedules"]["gemini"]["cron_local"],
        json!("30 14 * * *")
    );
    let saved: Value = serde_yaml::from_str(&fs::read_to_string(&policy_path).unwrap()).unwrap();
    assert_eq!(saved["production_schedules"]["gemini"]["enabled"], json!(true));
    assert_eq!(
        saved["production_schedules"]["gemini"]["cron_local"],
        json!("30 14 * * *")
    );
    assert_eq!(saved["retention_rules"], other_key_before);

    // Invalid cron rejected with 422 and YAML untouched.
    let before_raw = fs::read_to_string(&policy_path).unwrap();
    let (st, err) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({
            "production_schedules": {"gemini": {"enabled": true, "cron_local": "not a cron"}}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(fs::read_to_string(&policy_path).unwrap(), before_raw);

    // Partial PATCH preserves other modes and existing gemini cron.
    let (st, body) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({
            "production_schedules": {"gemini": {"enabled": false}}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["production_schedules"]["gemini"]["enabled"], json!(false));
    assert_eq!(
        body["production_schedules"]["gemini"]["cron_local"],
        json!("30 14 * * *")
    );
    assert_eq!(body["production_schedules"]["flow"]["enabled"], json!(true));

    // Legacy production_cron_local updates flow schedule and legacy key.
    let (st, body) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({ "production_cron_local": "15 7 * * *" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        body["production_schedules"]["flow"]["cron_local"],
        json!("15 7 * * *")
    );
    let saved: Value = serde_yaml::from_str(&fs::read_to_string(&policy_path).unwrap()).unwrap();
    assert_eq!(
        saved["production_schedules"]["flow"]["cron_local"],
        json!("15 7 * * *")
    );
    assert_eq!(
        saved["daily_publish_schedule"]["production_cron_local"],
        json!("15 7 * * *")
    );

    // Invalid legacy cron also rejected.
    let (st, _) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({ "production_cron_local": "99 99 * * *" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn schedule_automation_reports_db_state_progress_and_survives_restart() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let app = build_api_router(h.state.clone());

    // Enable gemini schedule through API so the test covers settings -> schedule roundtrip.
    let (st, _) = send_json(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({
            "production_schedules": {
                "flow": {"enabled": true, "cron_local": "0 9 * * *"},
                "code": {"enabled": false, "cron_local": "0 9 * * *"},
                "gemini": {"enabled": true, "cron_local": "0 9 * * *"}
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Flow stalled fixture: audio_ready with empty blocked_reason and no job.
    let stuck = h
        .state
        .repository
        .create_episode(&pid, "Stuck Flow", "https://example.com/stuck", "text", "flow")
        .unwrap();
    let stuck_id = stuck["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&stuck_id, "audio_ready")
        .unwrap();
    h.state
        .repository
        .update_episode_storyboard(&stuck_id, &json!([]))
        .unwrap();

    // Active flow episode with rewrite done + storyboard running for timeline/progress.
    let active = h
        .state
        .repository
        .create_episode(&pid, "Running Flow", "https://example.com/active", "text", "flow")
        .unwrap();
    let active_id = active["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&active_id, "audio_ready")
        .unwrap();
    let rewrite_job = h
        .state
        .repository
        .create_job(&active_id, "rewrite", None, None, None)
        .unwrap();
    h.state
        .repository
        .update_job(
            rewrite_job["id"].as_str().unwrap(),
            Some("succeeded"),
            Some(100),
            None,
            None,
        )
        .unwrap();
    let storyboard_job = h
        .state
        .repository
        .create_job(&active_id, "storyboard", None, None, None)
        .unwrap();
    h.state
        .repository
        .update_job(
            storyboard_job["id"].as_str().unwrap(),
            Some("running"),
            Some(10),
            None,
            None,
        )
        .unwrap();

    // Gemini parked episode for last_run title.
    let gem_ep = h
        .state
        .repository
        .create_episode(&pid, "Awaiting Gemini", "https://example.com/gem", "text", "gemini")
        .unwrap();
    let gem_id = gem_ep["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&gem_id, "awaiting_final_review")
        .unwrap();

    // Before any run: enabled modes report waiting with null last/active run.
    let (st, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    assert_eq!(st, StatusCode::OK);
    let modes = sched["automation"]["modes"].as_array().unwrap();
    assert_eq!(modes.len(), 3);
    let flow = modes.iter().find(|m| m["mode"] == json!("flow")).unwrap();
    assert_eq!(flow["enabled"], json!(true));
    assert_eq!(flow["state"], json!("waiting"));
    assert_eq!(flow["last_run"], Value::Null);
    assert_eq!(flow["active_run"], Value::Null);
    assert!(flow["next_run_at"].is_string());
    assert_eq!(flow["gate"], Value::Null);
    let stalled = flow["stalled_episodes"].as_array().unwrap();
    assert!(stalled.iter().any(|e| e["id"] == json!(stuck_id)), "{stalled:?}");
    assert!(!stalled.iter().any(|e| e["id"] == json!(active_id)));
    assert_eq!(flow["current_episode"]["id"], json!(active_id));
    assert_eq!(flow["current_episode"]["title"], json!("Running Flow"));
    assert_eq!(flow["current_episode"]["status_label"].is_string(), true);
    let timeline = flow["current_episode"]["stage_timeline"].as_array().unwrap();
    let step_state = |step: &str| {
        timeline
            .iter()
            .find(|s| s["step"] == json!(step))
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(step_state("rewrite"), json!("done"));
    assert_eq!(step_state("storyboard"), json!("current"));
    assert_eq!(step_state("audio"), json!("pending"));
    let progress = &flow["current_episode"]["progress"];
    assert_eq!(progress["completed_jobs"], json!(1));
    assert_eq!(progress["total_steps"], json!(7));
    assert_eq!(progress["current_step"], json!("Storyboard"));

    // Code is disabled: disabled state, null next_run_at regardless of stalled episodes.
    let code = modes.iter().find(|m| m["mode"] == json!("code")).unwrap();
    assert_eq!(code["enabled"], json!(false));
    assert_eq!(code["state"], json!("disabled"));
    assert_eq!(code["next_run_at"], Value::Null);

    // Gemini run persisted as succeeded -> last_run shows trigger/status/title.
    let now = studio_core::domain::utc_now_py_iso();
    let gem_run = h
        .state
        .repository
        .ensure_cron_schedule_run(&pid, "gemini", "2026-12-29")
        .unwrap();
    let gem_run_id = gem_run["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_schedule_run(
            &gem_run_id,
            &json!({
                "status": "succeeded",
                "started_at": now,
                "finished_at": now,
                "episode_id": gem_id,
                "action": "create_episode",
                "attempts": 1,
            }),
        )
        .unwrap();
    // Gemini parked awaiting_* episode is not listed as stalled.
    let (_, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    let gem = sched["automation"]["modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == json!("gemini"))
        .unwrap()
        .clone();
    assert_eq!(gem["state"], json!("succeeded"));
    assert_eq!(gem["last_run"]["status"], json!("succeeded"));
    assert_eq!(gem["last_run"]["trigger"], json!("cron"));
    assert_eq!(gem["last_run"]["episode_id"], json!(gem_id));
    assert_eq!(gem["last_run"]["episode_title"], json!("Awaiting Gemini"));
    assert_eq!(gem["gate"], Value::Null);
    assert!(gem["stalled_episodes"].as_array().unwrap().is_empty());

    // Failed run with pipeline_failed gate is surfaced as failed state + error.
    h.state
        .repository
        .update_schedule_run(
            &gem_run_id,
            &json!({
                "status": "failed",
                "gate_code": "pipeline_failed",
                "gate_detail": "scrubbed pipeline error",
                "error": "scrubbed pipeline error",
            }),
        )
        .unwrap();
    let (_, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    let gem = sched["automation"]["modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == json!("gemini"))
        .unwrap()
        .clone();
    assert_eq!(gem["state"], json!("failed"));
    assert_eq!(gem["last_run"]["status"], json!("failed"));
    assert_eq!(gem["last_run"]["error"], json!("scrubbed pipeline error"));
    assert_eq!(gem["gate"]["code"], json!("pipeline_failed"));

    // Flow waiting run with mode_in_flight gate.
    let flow_run = h
        .state
        .repository
        .ensure_cron_schedule_run(&pid, "flow", "2026-12-30")
        .unwrap();
    let flow_run_id = flow_run["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_schedule_run(
            &flow_run_id,
            &json!({
                "status": "waiting",
                "gate_code": "mode_in_flight",
                "gate_detail": format!("Episode {active_id} vẫn đang xử lý (audio_ready)"),
                "attempts": 1,
            }),
        )
        .unwrap();
    let (_, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    let flow = sched["automation"]["modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == json!("flow"))
        .unwrap()
        .clone();
    assert_eq!(flow["state"], json!("waiting"));
    assert_eq!(flow["gate"]["code"], json!("mode_in_flight"));
    assert!(flow["gate"]["detail"].as_str().unwrap().contains(&active_id));
    assert_eq!(flow["last_run"]["status"], json!("waiting"));
    assert_eq!(flow["active_run"], Value::Null);

    // Running flow run -> active_run + current_episode.
    h.state
        .repository
        .update_schedule_run(
            &flow_run_id,
            &json!({
                "status": "running",
                "gate_code": "",
                "gate_detail": "",
                "gate_retry_at": null,
                "episode_id": active_id,
                "action": "resume_episode",
                "started_at": now,
                "finished_at": null,
            }),
        )
        .unwrap();

    // Reopen DB to simulate server restart: rows come from SQLite, not memory.
    let db_path = h.state.repository.database_path().unwrap().to_path_buf();
    let reopened = StudioRepository::open(&db_path).unwrap();
    let persisted = reopened
        .list_schedule_runs(Some(&pid), Some("flow"), 5)
        .unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0]["id"], json!(flow_run_id));
    assert_eq!(persisted[0]["status"], json!("running"));

    let fresh_app = build_api_router(h.state.clone());
    let (_, sched) = send_json(&fresh_app, "GET", "/api/schedule", None).await;
    let flow = sched["automation"]["modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == json!("flow"))
        .unwrap()
        .clone();
    assert_eq!(flow["state"], json!("running"));
    assert_eq!(flow["active_run"]["id"], json!(flow_run_id));
    assert_eq!(flow["active_run"]["episode_id"], json!(active_id));
    assert_eq!(flow["current_episode"]["id"], json!(active_id));
    assert_eq!(flow["last_run"]["status"], json!("running"));
    assert_eq!(flow["gate"], Value::Null);
    // Recovery visibility block always present.
    assert!(sched["automation"]["recovery"].is_object());
    assert!(sched["automation"]["recovery"]["enabled"].is_boolean());
}

#[tokio::test]
async fn scheduler_tick_respects_cron_timezone_persistence_and_mode_independence() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    h.state
        .repository
        .update_strategy(
            &pid,
            &json!({"default_production_mode": "flow"}),
            "test",
            &json!({}),
            "orchestrator",
        )
        .unwrap();
    // Only gemini scheduled; default production mode stays flow.
    set_schedule(&h, (false, "0 9 * * *"), (false, "0 9 * * *"), (true, "0 9 * * *"));
    let cfg = scheduler_cfg();

    // 01:59 UTC = 08:59 Asia/Ho_Chi_Minh -> not due yet.
    let early = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 1, 59, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, early, &cfg).await;
    assert!(out.is_empty(), "{out:?}");
    assert!(h
        .state
        .repository
        .list_schedule_runs(Some(&pid), None, 10)
        .unwrap()
        .is_empty());

    // 02:00 UTC = 09:00 local -> gemini run starts with production_mode gemini.
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, due, &cfg).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["mode"], json!("gemini"));
    assert_eq!(out[0]["started"], json!(true), "{out:?}");
    let run = &out[0]["run"];
    assert_eq!(run["trigger"], json!("cron"));
    assert_eq!(run["status"], json!("running"));
    assert_eq!(run["action"], json!("create_episode"));
    assert_eq!(run["project_id"], json!(pid));
    let run_id = run["id"].as_str().unwrap().to_string();
    let ep_id = run["episode_id"].as_str().unwrap().to_string();
    let ep = h.state.repository.get_episode(&ep_id).unwrap().unwrap();
    assert_eq!(ep["production_mode"], json!("gemini"));

    wait_pipeline_idle(&h.state).await;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // Same day tick again (simulates server restart since no in-memory last_run_day):
    // the cron row is reused, never duplicated.
    let _ = studio_server::server::production_scheduler_tick(&h.state, due, &cfg).await;
    let runs = h
        .state
        .repository
        .list_schedule_runs(Some(&pid), Some("gemini"), 20)
        .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["id"], json!(run_id));
    assert_eq!(runs[0]["trigger"], json!("cron"));
}

#[tokio::test]
async fn scheduler_tick_invalid_cron_creates_gate_run_without_episode() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    set_schedule(&h, (true, "bad cron"), (false, "0 9 * * *"), (false, "0 9 * * *"));
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, due, &scheduler_cfg()).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["started"], json!(false));
    assert_eq!(out[0]["gate"]["code"], json!("invalid_cron"));
    let runs = h
        .state
        .repository
        .list_schedule_runs(Some(&pid), Some("flow"), 5)
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["status"], json!("waiting"));
    assert_eq!(runs[0]["gate_code"], json!("invalid_cron"));
    assert!(h
        .state
        .repository
        .list_episodes(Some(&pid))
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn scheduler_discover_failure_backs_off_and_caps_attempts() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Exhaust both fake stories so discover fails.
    for (i, url) in [
        "https://reddit.com/r/nosleep/comments/ridge9",
        "https://reddit.com/r/nosleep/comments/station11",
    ]
    .iter()
    .enumerate()
    {
        let ep = h
            .state
            .repository
            .create_episode(&pid, &format!("Seen {i}"), url, "text", "flow")
            .unwrap();
        h.state
            .repository
            .update_episode_status(ep["id"].as_str().unwrap(), "published")
            .unwrap();
    }
    set_schedule(&h, (true, "0 9 * * *"), (false, "0 9 * * *"), (false, "0 9 * * *"));
    let cfg = scheduler_cfg();
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let episodes_before = h.state.repository.list_episodes(Some(&pid)).unwrap().len();

    let out = studio_server::server::production_scheduler_tick(&h.state, due, &cfg).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["started"], json!(false));
    assert_eq!(out[0]["gate"]["code"], json!("discover_failed"));
    let run = &out[0]["run"];
    let run_id = run["id"].as_str().unwrap().to_string();
    assert_eq!(run["status"], json!("waiting"));
    assert_eq!(run["attempts"], json!(1));
    assert_eq!(run["gate_code"], json!("discover_failed"));
    assert_eq!(run["gate_retry_at"], json!("2026-12-30T02:10:00Z"));
    assert_eq!(run["episode_id"], Value::Null);
    assert!(run["error"].as_str().unwrap().contains("no undiscovered stories"));
    assert_eq!(
        h.state.repository.list_episodes(Some(&pid)).unwrap().len(),
        episodes_before,
        "discover failure must not create episodes"
    );

    // 02:05 UTC: inside backoff window -> skipped, attempts unchanged.
    let in_backoff = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 5, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, in_backoff, &cfg).await;
    assert!(out.is_empty(), "{out:?}");
    let row = h.state.repository.get_schedule_run(&run_id).unwrap().unwrap();
    assert_eq!(row["attempts"], json!(1));

    // 02:10:01 UTC -> attempt 2, new backoff.
    let after_backoff = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 10, 1).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, after_backoff, &cfg).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["run"]["id"], json!(run_id));
    assert_eq!(out[0]["run"]["attempts"], json!(2));
    assert_eq!(out[0]["run"]["status"], json!("waiting"));
    assert_eq!(out[0]["run"]["gate_retry_at"], json!("2026-12-30T02:20:01Z"));

    // 02:20:02 UTC -> attempt 3 = max_attempts_per_day, exhausted -> failed, no retry_at.
    let third = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 20, 2).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, third, &cfg).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["run"]["id"], json!(run_id));
    assert_eq!(out[0]["run"]["attempts"], json!(3));
    assert_eq!(out[0]["run"]["status"], json!("failed"));
    assert_eq!(out[0]["run"]["gate_code"], json!("discover_failed"));
    assert_eq!(out[0]["run"]["gate_retry_at"], Value::Null);
    assert!(out[0]["run"]["finished_at"].is_string());

    // Later ticks skip the exhausted run; still one row and no new episode.
    let later = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 3, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, later, &cfg).await;
    assert!(out.is_empty(), "{out:?}");
    let runs = h
        .state
        .repository
        .list_schedule_runs(Some(&pid), Some("flow"), 10)
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["attempts"], json!(3));
    assert_eq!(
        h.state.repository.list_episodes(Some(&pid)).unwrap().len(),
        episodes_before
    );
}

#[tokio::test]
async fn scheduler_resumes_oldest_stalled_flow_episode_and_skips_parked() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Parked: awaiting review status.
    let parked = h
        .state
        .repository
        .create_episode(&pid, "Parked", "https://example.com/parked", "text", "flow")
        .unwrap();
    let parked_id = parked["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&parked_id, "awaiting_script_review")
        .unwrap();
    // Parked: manual_hold blocked_reason.
    let hold = h
        .state
        .repository
        .create_episode(&pid, "On Hold", "https://example.com/hold", "text", "flow")
        .unwrap();
    let hold_id = hold["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&hold_id, "audio_ready")
        .unwrap();
    h.state
        .repository
        .update_episode(&hold_id, &json!({"blocked_reason": "manual_hold"}))
        .unwrap();
    // Stalled flow episode (regression fixture 2026-12-30: audio_ready, empty blocked_reason).
    let stuck = h
        .state
        .repository
        .create_episode(&pid, "Stuck Flow", "https://example.com/stuck", "text", "flow")
        .unwrap();
    let stuck_id = stuck["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&stuck_id, "audio_ready")
        .unwrap();
    h.state
        .repository
        .update_episode_storyboard(&stuck_id, &json!([]))
        .unwrap();
    // Gemini stalled episode must not be touched by flow schedule.
    let gem = h
        .state
        .repository
        .create_episode(&pid, "Gemini Stalled", "https://example.com/gem", "text", "gemini")
        .unwrap();
    let gem_id = gem["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&gem_id, "audio_ready")
        .unwrap();

    set_schedule(&h, (true, "0 9 * * *"), (false, "0 9 * * *"), (false, "0 9 * * *"));
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, due, &scheduler_cfg()).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["started"], json!(true), "{out:?}");
    let run = &out[0]["run"];
    assert_eq!(run["action"], json!("resume_episode"));
    assert_eq!(run["episode_id"], json!(stuck_id));
    assert_eq!(run["status"], json!("running"));
    assert_eq!(run["attempts"], json!(1));

    wait_pipeline_idle(&h.state).await;
    // Parked episodes were never resumed (no jobs created), gemini untouched.
    assert!(h.state.repository.list_jobs(&parked_id).unwrap().is_empty());
    assert!(h.state.repository.list_jobs(&hold_id).unwrap().is_empty());
    assert!(h.state.repository.list_jobs(&gem_id).unwrap().is_empty());
    assert_eq!(
        h.state.repository.get_episode(&parked_id).unwrap().unwrap()["status"],
        json!("awaiting_script_review")
    );
    // The stalled flow episode was picked up by the pipeline (jobs or status changed).
    let stuck_after = h.state.repository.get_episode(&stuck_id).unwrap().unwrap();
    let jobs = h.state.repository.list_jobs(&stuck_id).unwrap();
    assert!(
        !jobs.is_empty() || stuck_after["status"] != json!("audio_ready"),
        "resume should hand the stalled episode to the pipeline: {stuck_after} jobs={jobs:?}"
    );
}

#[tokio::test]
async fn manual_run_now_success_repeatable_and_gate_blocked() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let app = build_api_router(h.state.clone());

    // Invalid mode rejected before creating any run.
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({"mode": "nope"})),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Kill switch gate.
    h.state.repository.set_kill_switch(true, "test").unwrap();
    let (st, body) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({"mode": "gemini"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(false));
    assert_eq!(body["started"], json!(false));
    assert_eq!(body["gate"]["code"], json!("kill_switch"));
    assert_eq!(body["gate_code"], json!("kill_switch"));
    assert_eq!(body["run"]["status"], json!("waiting"));
    assert_eq!(body["run"]["trigger"], json!("manual"));
    assert_eq!(body["run"]["gate_code"], json!("kill_switch"));
    assert!(h.state.repository.list_episodes(None).unwrap().is_empty());
    h.state.repository.set_kill_switch(false, "").unwrap();

    // pipeline_busy gate while another pipeline in the SAME mode holds the guard.
    let lease = h.state.try_lock_pipeline_for_mode("gemini", "other").expect("free gemini guard");
    let (st, body) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({"mode": "gemini"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(false));
    assert_eq!(body["gate"]["code"], json!("pipeline_busy"));
    drop(lease);

    // Holding Mode A ("flow") guard must NOT gate Mode C ("gemini") with pipeline_busy.
    let flow_lease = h.state.try_lock_pipeline_for_mode("flow", "other-flow").expect("free flow guard");
    let (st, body) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({"mode": "gemini"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_ne!(body["gate"]["code"], json!("pipeline_busy"), "{body}");
    drop(flow_lease);
    wait_pipeline_idle(&h.state).await;
    if let Some(created_id) = body["run"]["episode_id"].as_str() {
        let _ = h.state.repository.update_episode_status(created_id, "failed");
    }

    // mode_in_flight gate for an active episode of the requested mode.
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Active Gemini", "https://example.com/a", "text", "gemini")
        .unwrap();
    let ep_id = ep["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&ep_id, "audio_ready")
        .unwrap();
    let active_job = h
        .state
        .repository
        .create_job(&ep_id, "video", None, None, None)
        .unwrap();
    let (st, body) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({"mode": "gemini"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(false));
    assert_eq!(body["gate"]["code"], json!("mode_in_flight"));
    assert!(body["gate"]["detail"].as_str().unwrap().contains(&ep_id));
    // Manual runs are repeatable: 3 blocked attempts + 1 succeeded run while Mode A held "flow".
    let runs = h
        .state
        .repository
        .list_schedule_runs(Some(&pid), Some("gemini"), 10)
        .unwrap();
    assert_eq!(runs.len(), 4, "{runs:?}");
    assert!(runs.iter().all(|r| r["trigger"] == json!("manual")));
    // Cleanup active episode/job so the success path is unblocked.
    h.state
        .repository
        .update_job(
            active_job["id"].as_str().unwrap(),
            Some("failed"),
            None,
            Some("test cleanup"),
            None,
        )
        .unwrap();
    h.state
        .repository
        .update_episode_status(&ep_id, "failed")
        .unwrap();

    // Success path: starts pipeline, returns running run with episode_id.
    let (st, body) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({"mode": "gemini"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true), "{body}");
    assert_eq!(body["started"], json!(true));
    assert_eq!(body["gate"], Value::Null);
    assert_eq!(body["gate_code"], json!(""));
    assert_eq!(body["status"], json!("running"));
    assert_eq!(body["run"]["trigger"], json!("manual"));
    assert_eq!(body["run"]["status"], json!("running"));
    assert_eq!(body["run"]["action"], json!("create_episode"));
    let started_ep = body["run"]["episode_id"].as_str().unwrap().to_string();
    let ep_row = h.state.repository.get_episode(&started_ep).unwrap().unwrap();
    assert_eq!(ep_row["production_mode"], json!("gemini"));

    wait_pipeline_idle(&h.state).await;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // Second manual run same day is allowed (manual rows repeatable) and starts again.
    let (st, body) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({"mode": "gemini"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    if body["started"] == json!(true) {
        let runs = h
            .state
            .repository
            .list_schedule_runs(Some(&pid), Some("gemini"), 20)
            .unwrap();
        let manuals = runs.iter().filter(|r| r["trigger"] == json!("manual")).count();
        assert!(manuals >= 5, "two success manual rows should exist: {runs:?}");
        assert_eq!(
            runs.iter().filter(|r| r["trigger"] == json!("cron")).count(),
            0
        );
    }
    wait_pipeline_idle(&h.state).await;
}

#[tokio::test]
async fn recovery_worker_resumes_stalled_episode_and_updates_visibility() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let stuck = h
        .state
        .repository
        .create_episode(&pid, "Stuck Flow", "https://example.com/stuck", "text", "flow")
        .unwrap();
    let stuck_id = stuck["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&stuck_id, "audio_ready")
        .unwrap();
    h.state
        .repository
        .update_episode_storyboard(&stuck_id, &json!([]))
        .unwrap();
    // Parked and quota-wait episodes must never be picked by recovery.
    let parked = h
        .state
        .repository
        .create_episode(&pid, "Parked", "https://example.com/p", "text", "flow")
        .unwrap();
    let parked_id = parked["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&parked_id, "awaiting_final_review")
        .unwrap();
    let quota = h
        .state
        .repository
        .create_episode(&pid, "Quota Wait", "https://example.com/q", "text", "flow")
        .unwrap();
    let quota_id = quota["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&quota_id, "video_ready")
        .unwrap();
    h.state
        .repository
        .update_episode(&quota_id, &json!({"blocked_reason": "flow_quota_wait:100"}))
        .unwrap();

    let mut cooldowns = std::collections::HashMap::new();
    let did = studio_server::server::recovery_worker_tick(
        &h.state,
        &mut cooldowns,
        std::time::Instant::now(),
    )
    .await;
    assert!(did, "recovery should attempt the stalled episode");
    wait_pipeline_idle(&h.state).await;

    assert!(h.state.repository.list_jobs(&parked_id).unwrap().is_empty());
    assert!(h.state.repository.list_jobs(&quota_id).unwrap().is_empty());
    let events = h.state.repository.list_activity(&stuck_id).unwrap();
    assert!(
        events.iter().any(|e| e["level"] == json!("recovery_worker")),
        "recovery activity should be recorded: {events:?}"
    );

    let (st, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    assert_eq!(st, StatusCode::OK);
    let recovery = &sched["automation"]["recovery"];
    assert!(recovery["last_scan_at"].is_string());
    assert_eq!(recovery["last_action"]["ok"], json!(true));
    assert_eq!(recovery["last_action"]["episode_id"], json!(stuck_id));
    assert_eq!(recovery["last_action"]["action"], json!("resume_episode"));
    assert_eq!(recovery["last_error"], Value::Null);

    // Kill switch stops recovery ticks.
    h.state.repository.set_kill_switch(true, "test").unwrap();
    let did = studio_server::server::recovery_worker_tick(
        &h.state,
        &mut cooldowns,
        std::time::Instant::now(),
    )
    .await;
    assert!(!did);
}

#[tokio::test]
async fn regression_stuck_flow_audio_ready_does_not_block_scheduler_and_can_be_recovered() {
    // Reproduces the 2026-12-30 failure: a flow episode stuck at audio_ready with no job
    // (empty blocked_reason) must not block the flow scheduler or other modes.
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let stuck = h
        .state
        .repository
        .create_episode(&pid, "Legacy Stuck", "https://example.com/legacy", "text", "")
        .unwrap();
    let stuck_id = stuck["id"].as_str().unwrap().to_string();
    assert_eq!(stuck["production_mode"], json!("flow"));
    h.state
        .repository
        .update_episode_status(&stuck_id, "audio_ready")
        .unwrap();
    h.state
        .repository
        .update_episode_storyboard(&stuck_id, &json!([]))
        .unwrap();

    set_schedule(&h, (true, "0 9 * * *"), (false, "0 9 * * *"), (true, "0 9 * * *"));
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, due, &scheduler_cfg()).await;
    let flow = out
        .iter()
        .find(|o| o["mode"] == json!("flow"))
        .expect("flow outcome");
    assert_eq!(flow["started"], json!(true), "{out:?}");
    assert_eq!(flow["run"]["action"], json!("resume_episode"));
    assert_eq!(flow["run"]["episode_id"], json!(stuck_id));
    let first_flow_run_id = flow["run"]["id"].clone();
    // No flow episode is active in-flight, so flow must not be blocked by mode_in_flight.
    assert_ne!(
        flow["gate"]["code"],
        json!("mode_in_flight"),
        "stalled episode must not be treated as in-flight: {out:?}"
    );
    wait_pipeline_idle(&h.state).await;

    // A later scheduled day creates a new run once the stalled episode is no longer active.
    let next_day = chrono::Utc.with_ymd_and_hms(2026, 12, 31, 2, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, next_day, &scheduler_cfg()).await;
    let flow = out
        .iter()
        .find(|o| o["mode"] == json!("flow"))
        .expect("next day flow outcome");
    assert_ne!(flow["run"]["id"], first_flow_run_id, "next day must be a new run row");
    assert_ne!(flow["gate"]["code"], json!("mode_in_flight"), "{out:?}");
    assert!(
        flow["started"] == json!(true) || flow["run"]["status"] != json!("waiting"),
        "next day run should start or fail loudly, not stay gated: {out:?}"
    );
}

#[tokio::test]
async fn scheduler_tick_creates_default_project_when_missing() {
    let h = make_harness();
    assert!(h.state.repository.list_projects().unwrap().is_empty());
    set_schedule(&h, (false, "0 9 * * *"), (false, "0 9 * * *"), (true, "0 9 * * *"));
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, due, &scheduler_cfg()).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["started"], json!(true), "{out:?}");
    let projects = h.state.repository.list_projects().unwrap();
    assert_eq!(projects.len(), 1);
    let pid = projects[0]["id"].as_str().unwrap();
    assert_eq!(out[0]["run"]["project_id"], json!(pid));
    let runs = h
        .state
        .repository
        .list_schedule_runs(Some(pid), Some("gemini"), 5)
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["project_id"], json!(pid));
    wait_pipeline_idle(&h.state).await;
}

#[tokio::test]
async fn scheduler_discover_failure_then_success_creates_episode() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut seen_ids = Vec::new();
    for (i, url) in [
        "https://reddit.com/r/nosleep/comments/ridge9",
        "https://reddit.com/r/nosleep/comments/station11",
    ]
    .iter()
    .enumerate()
    {
        let ep = h
            .state
            .repository
            .create_episode(&pid, &format!("Seen {i}"), url, "text", "flow")
            .unwrap();
        let id = ep["id"].as_str().unwrap().to_string();
        h.state
            .repository
            .update_episode_status(&id, "published")
            .unwrap();
        seen_ids.push(id);
    }
    set_schedule(&h, (true, "0 9 * * *"), (false, "0 9 * * *"), (false, "0 9 * * *"));
    let cfg = scheduler_cfg();
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let episodes_before = h.state.repository.list_episodes(Some(&pid)).unwrap().len();
    let out = studio_server::server::production_scheduler_tick(&h.state, due, &cfg).await;
    assert_eq!(out[0]["gate"]["code"], json!("discover_failed"), "{out:?}");
    let failed_run_id = out[0]["run"]["id"].as_str().unwrap().to_string();

    // Free one source URL so the retry after backoff succeeds.
    h.state
        .repository
        .update_episode(&seen_ids[0], &json!({"source_url": ""}))
        .unwrap();

    let retry = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 10, 1).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, retry, &cfg).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["started"], json!(true), "{out:?}");
    let run = &out[0]["run"];
    assert_eq!(run["id"], json!(failed_run_id), "retry updates the same cron row");
    assert_eq!(run["action"], json!("create_episode"));
    assert_eq!(run["attempts"], json!(2));
    assert_eq!(run["status"], json!("running"));
    assert_eq!(run["error"], json!(""));
    assert_eq!(run["gate_retry_at"], Value::Null);
    let ep_id = run["episode_id"].as_str().unwrap().to_string();
    let ep = h.state.repository.get_episode(&ep_id).unwrap().unwrap();
    assert_eq!(ep["source_url"], json!("https://reddit.com/r/nosleep/comments/ridge9"));
    assert_eq!(ep["production_mode"], json!("flow"));
    assert_eq!(
        h.state.repository.list_episodes(Some(&pid)).unwrap().len(),
        episodes_before + 1
    );
    wait_pipeline_idle(&h.state).await;
}

#[tokio::test]
async fn scheduler_mode_a_and_mode_c_same_hour_run_independently_in_parallel() {
    let h = make_harness();
    let _pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    set_schedule(&h, (true, "0 9 * * *"), (false, "0 9 * * *"), (true, "0 9 * * *"));
    let cfg = scheduler_cfg();
    let due = chrono::Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    let out = studio_server::server::production_scheduler_tick(&h.state, due, &cfg).await;
    assert_eq!(out.len(), 2, "{out:?}");
    let flow = out.iter().find(|o| o["mode"] == json!("flow")).unwrap();
    let gem = out.iter().find(|o| o["mode"] == json!("gemini")).unwrap();
    assert_eq!(flow["started"], json!(true), "flow must start: {out:?}");
    assert_eq!(gem["started"], json!(true), "gemini must start independently in the same tick: {out:?}");
    assert_ne!(flow["run"]["id"], gem["run"]["id"]);
    wait_pipeline_idle(&h.state).await;
}

#[tokio::test]
async fn mode_a_resume_succeeds_while_mode_c_holds_pipeline_guard() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());
    let pid = h
        .state
        .repository
        .create_project("Independent Resume Proj", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let flow_ep = h
        .state
        .repository
        .create_episode(&pid, "Flow Ep", "https://example.com/ind-flow", "text", "flow")
        .unwrap();
    let flow_id = flow_ep["id"].as_str().unwrap().to_string();
    h.state.repository.update_episode_status(&flow_id, "audio_ready").unwrap();
    h.state.repository.update_episode_storyboard(&flow_id, &json!([])).unwrap();

    let gem_ep = h
        .state
        .repository
        .create_episode(&pid, "Gem Ep 2", "https://example.com/ind-gem", "text", "gemini")
        .unwrap();
    let gem_id = gem_ep["id"].as_str().unwrap().to_string();
    h.state.repository.update_episode_status(&gem_id, "audio_ready").unwrap();

    let _gem_lease = h.state.try_lock_pipeline_for_mode("gemini", "mc1").expect("gemini lane free");

    // Second Mode C resume must conflict on the gemini lane.
    let (st, body) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{gem_id}/resume"),
        Some(json!({ "approve_all": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");

    // Mode A resume must succeed on the independent flow lane!
    let (st, body) = send_json(
        &app,
        "POST",
        &format!("/api/episodes/{flow_id}/resume"),
        Some(json!({ "approve_all": true })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    drop(_gem_lease);
    wait_pipeline_idle(&h.state).await;
}

#[tokio::test]
async fn quota_worker_resumes_mode_a_while_mode_c_is_running() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Quota Independent Proj", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gem_ep = h
        .state
        .repository
        .create_episode(&pid, "Running Mode C", "https://example.com/q-gem", "text", "gemini")
        .unwrap();
    let gem_id = gem_ep["id"].as_str().unwrap().to_string();
    let gem_job = h.state.repository.create_job(&gem_id, "assets", None, None, None).unwrap();
    h.state
        .repository
        .update_job(gem_job["id"].as_str().unwrap(), Some("running"), None, None, None)
        .unwrap();
    let _gem_lease = h.state.try_lock_pipeline_for_mode("gemini", &gem_id).expect("gemini lane free");

    let flow_ep = h
        .state
        .repository
        .create_episode(&pid, "Due Flow Quota", "https://example.com/q-flow", "text", "flow")
        .unwrap();
    let flow_id = flow_ep["id"].as_str().unwrap().to_string();
    h.state.repository.update_episode_status(&flow_id, "audio_ready").unwrap();
    h.state.repository.update_episode_storyboard(&flow_id, &json!([])).unwrap();
    h.state
        .repository
        .set_episode_blocked_reason(&flow_id, "flow_quota_wait:video:100")
        .unwrap();

    let mut cooldowns = std::collections::HashMap::new();
    let did = studio_server::quota_worker::quota_worker_tick(
        &h.state,
        &mut cooldowns,
        std::time::Duration::from_secs(60),
    )
    .await;
    assert!(did, "quota worker must resume Mode A even while Mode C is running");
    let acts = h.state.repository.list_activity(&flow_id).unwrap();
    assert!(
        acts.iter().any(|e| e["level"] == json!("quota_worker")),
        "expected quota_worker activity for {flow_id}: {acts:?}"
    );
}

#[tokio::test]
async fn recovery_worker_resumes_mode_a_while_mode_c_is_running() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Recovery Independent Proj", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gem_ep = h
        .state
        .repository
        .create_episode(&pid, "Running Mode C", "https://example.com/r-gem", "text", "gemini")
        .unwrap();
    let gem_id = gem_ep["id"].as_str().unwrap().to_string();
    let gem_job = h.state.repository.create_job(&gem_id, "assets", None, None, None).unwrap();
    h.state
        .repository
        .update_job(gem_job["id"].as_str().unwrap(), Some("running"), None, None, None)
        .unwrap();
    let _gem_lease = h.state.try_lock_pipeline_for_mode("gemini", &gem_id).expect("gemini lane free");

    let flow_ep = h
        .state
        .repository
        .create_episode(&pid, "Stalled Flow", "https://example.com/r-flow", "text", "flow")
        .unwrap();
    let flow_id = flow_ep["id"].as_str().unwrap().to_string();
    h.state.repository.update_episode_status(&flow_id, "audio_ready").unwrap();
    h.state.repository.update_episode_storyboard(&flow_id, &json!([])).unwrap();

    let mut cooldowns = std::collections::HashMap::new();
    let did = studio_server::server::recovery_worker_tick(
        &h.state,
        &mut cooldowns,
        std::time::Instant::now(),
    )
    .await;
    assert!(did, "recovery worker must resume Mode A even while Mode C is running");
    let acts = h.state.repository.list_activity(&flow_id).unwrap();
    assert!(
        acts.iter().any(|e| e["level"] == json!("recovery_worker")),
        "expected recovery_worker activity for {flow_id}: {acts:?}"
    );
}

#[tokio::test]
async fn recovery_worker_skips_published_episode_with_stale_status() {
    let h = make_harness();
    let pid = h
        .state
        .repository
        .create_project("Published Guard Proj", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Already Published", "https://example.com/stale-pub", "text", "gemini")
        .unwrap();
    let ep_id = ep["id"].as_str().unwrap().to_string();
    h.state.repository.update_episode_status(&ep_id, "assets_ready").unwrap();
    let out_dir = h.state.outputs_root.join(&ep_id);
    fs::create_dir_all(&out_dir).unwrap();
    fs::write(
        out_dir.join("youtube_publication.json"),
        serde_json::to_string(&json!({ "youtube_video_id": "abc123XYZ" })).unwrap(),
    )
    .unwrap();

    let mut cooldowns = std::collections::HashMap::new();
    let did = studio_server::server::recovery_worker_tick(
        &h.state,
        &mut cooldowns,
        std::time::Instant::now(),
    )
    .await;
    assert!(!did, "recovery worker must skip stale episode already published on YouTube");
    assert!(h.state.repository.list_jobs(&ep_id).unwrap().is_empty());
}

#[tokio::test]
async fn recovery_worker_resume_error_cools_down_exponentially_and_escalates() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Mode B episode stuck at video_ready with one clip file that cannot be probed:
    // resume reaches assemble, run_mode_b_assemble fails with a non-blocked error, and
    // production.resume returns Err (the recovery error branch).
    let broken = h
        .state
        .repository
        .create_episode(&pid, "Broken Assemble", "https://example.com/broken", "text", "code")
        .unwrap();
    let ep_id = broken["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&ep_id, "video_ready")
        .unwrap();
    let clip = h._tmp.path().join("broken-clip.mp4");
    fs::write(&clip, b"this is not a playable mp4").unwrap();
    h.state
        .repository
        .update_episode_storyboard(
            &ep_id,
            &json!([{ "number": 1, "title": "Broken", "video_path": clip.to_string_lossy() }]),
        )
        .unwrap();

    let mut cooldowns = std::collections::HashMap::new();
    let now = std::time::Instant::now();
    let did = studio_server::server::recovery_worker_tick(&h.state, &mut cooldowns, now).await;
    assert!(did, "recovery should attempt the stalled episode");
    let cd = cooldowns.get(&ep_id).expect("cooldown recorded after resume error");
    assert_eq!(cd.failures, 1);
    assert_eq!(
        cd.until,
        now + studio_server::server::RECOVERY_BASE_COOLDOWN,
        "first failure cools down 15 minutes"
    );

    let events = h.state.repository.list_activity(&ep_id).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e["level"] == json!("recovery_worker")
                && e["message"].as_str().unwrap_or("").contains("Lỗi tự phục hồi")),
        "recovery error must be recorded as episode activity: {events:?}"
    );
    let (st, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    assert_eq!(st, StatusCode::OK);
    let recovery = &sched["automation"]["recovery"];
    assert_eq!(recovery["last_action"]["ok"], json!(false));
    assert_eq!(recovery["last_action"]["episode_id"], json!(ep_id));
    assert!(!recovery["last_error"].as_str().unwrap_or("").is_empty());
    assert!(
        recovery["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("assemble job failed"),
        "last_error should carry the pipeline error: {recovery:?}"
    );

    // Same instant (inside cooldown): episode is skipped and failures do not grow.
    let did = studio_server::server::recovery_worker_tick(&h.state, &mut cooldowns, now).await;
    assert!(!did, "cooled-down episode must be skipped");
    assert_eq!(cooldowns.get(&ep_id).unwrap().failures, 1);

    // After the cooldown expires the next failure doubles the cooldown (15m -> 30m).
    let later = now + studio_server::server::RECOVERY_BASE_COOLDOWN;
    let did = studio_server::server::recovery_worker_tick(&h.state, &mut cooldowns, later).await;
    assert!(did, "episode is retried once cooldown expires");
    let cd = cooldowns.get(&ep_id).expect("cooldown still tracked");
    assert_eq!(cd.failures, 2);
    assert_eq!(
        cd.until,
        later + studio_server::server::recovery_cooldown_for_failures(2)
    );
}

#[tokio::test]
async fn scheduled_run_at_final_approved_surfaces_auto_publish_disabled_reason() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());
    let pid = h
        .state
        .repository
        .create_project("Victor Kane Night Shift", "", "")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ep = h
        .state
        .repository
        .create_episode(&pid, "Ready For Final", "https://example.com/final", "text", "flow")
        .unwrap();
    let ep_id = ep["id"].as_str().unwrap().to_string();
    h.state
        .repository
        .update_episode_status(&ep_id, "video_ready")
        .unwrap();
    h.state
        .repository
        .update_episode_storyboard(&ep_id, &json!([]))
        .unwrap();

    // Force auto-publish off regardless of the ambient .env, then restore.
    let previous = std::env::var("NIGHTMARE_YOUTUBE_AUTO_PUBLISH").ok();
    unsafe { std::env::set_var("NIGHTMARE_YOUTUBE_AUTO_PUBLISH", "false") };
    let (st, started) = send_json(
        &app,
        "POST",
        "/api/schedule/run",
        Some(json!({ "mode": "flow" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{started:?}");
    assert_eq!(started["ok"], json!(true), "{started:?}");
    wait_pipeline_idle(&h.state).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // Keep auto-publish off until the run row has been finalized, then restore.
    let runs_ready = h.state.repository.list_schedule_runs(Some(&pid), Some("flow"), 1).unwrap();
    let finalized = !runs_ready.is_empty() && runs_ready[0]["status"] != json!("running");
    unsafe {
        match previous {
            Some(v) => std::env::set_var("NIGHTMARE_YOUTUBE_AUTO_PUBLISH", v),
            None => std::env::remove_var("NIGHTMARE_YOUTUBE_AUTO_PUBLISH"),
        }
    }
    assert!(finalized, "run row should be finalized: {runs_ready:?}");

    let episode = h.state.repository.get_episode(&ep_id).unwrap().unwrap();
    assert_eq!(episode["status"], json!("final_approved"));

    let runs = h
        .state
        .repository
        .list_schedule_runs(Some(&pid), Some("flow"), 10)
        .unwrap();
    assert_eq!(runs[0]["status"], json!("succeeded"), "{runs:?}");
    assert_eq!(runs[0]["error"], json!("auto-publish disabled"), "{runs:?}");

    let (st, sched) = send_json(&app, "GET", "/api/schedule", None).await;
    assert_eq!(st, StatusCode::OK);
    let flow = sched["automation"]["modes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == json!("flow"))
        .unwrap()
        .clone();
    assert_eq!(flow["state"], json!("succeeded"));
    assert_eq!(flow["gate"], Value::Null);
    assert_eq!(flow["last_run"]["error"], json!("auto-publish disabled"));
}

#[tokio::test]
async fn delete_episode_removes_rows_outputs_and_guards_active_jobs() {
    let h = make_harness();
    let app = build_api_router(h.state.clone());

    let (st, proj) = send_json(
        &app,
        "POST",
        "/api/projects",
        Some(json!({ "name": "Delete Project" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let project_id = proj["id"].as_str().unwrap().to_string();

    let (st, ep) = send_json(
        &app,
        "POST",
        "/api/episodes",
        Some(json!({ "project_id": project_id, "title": "To Delete", "production_mode": "gemini" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let ep_id = ep["id"].as_str().unwrap().to_string();

    // Unknown id -> 404.
    let (st, _) = send_json(&app, "DELETE", "/api/episodes/does-not-exist", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Queued job -> 409 and nothing removed.
    let job = h.state.repository.create_job(&ep_id, "video", None, None, None).unwrap();
    let (st, _) = send_json(&app, "DELETE", &format!("/api/episodes/{ep_id}"), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(h.state.repository.get_episode(&ep_id).unwrap().is_some());
    h.state
        .repository
        .update_job(job["id"].as_str().unwrap(), Some("failed"), None, None, None)
        .unwrap();

    // No active jobs -> 200, DB row gone, outputs dir gone.
    let outputs_dir = h.state.outputs_root.join(&ep_id);
    fs::create_dir_all(outputs_dir.join("clips")).unwrap();
    fs::write(outputs_dir.join("clips").join("scene-001.mp4"), b"clip").unwrap();
    let (st, body) = send_json(&app, "DELETE", &format!("/api/episodes/{ep_id}"), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["deleted"], json!(true));
    assert_eq!(body["episode_id"], json!(ep_id));
    assert_eq!(body["outputs_removed"], json!(true));
    assert!(!outputs_dir.exists());
    let (st, _) = send_json(&app, "GET", &format!("/api/episodes/{ep_id}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = send_json(&app, "DELETE", &format!("/api/episodes/{ep_id}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
