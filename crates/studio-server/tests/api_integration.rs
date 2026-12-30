//! Comprehensive integration tests for `studio-server` (67 routes, 2 SSE streams, `:3001` web proxy).

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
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
