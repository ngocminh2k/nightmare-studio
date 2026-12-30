use std::collections::{BTreeSet, HashSet};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder, Rgba, RgbaImage};
use serde_json::{json, Map, Value};
use studio_db::{StudioRepository, ROLE_ORDER};
use studio_mcp::{
    all_tools, build_mcp_router, dispatch_tool, run_stdio_rw, McpContext, MCP_PROTOCOL_VERSION,
    MCP_SESSION_HEADER, TOOL_COUNT,
};
use studio_providers::{ProviderResult, SourceProvider, SourceStory};
use tempfile::TempDir;
use tower::ServiceExt;

struct MockSourceProvider;

impl SourceProvider for MockSourceProvider {
    fn name(&self) -> &str {
        "mock"
    }

    fn discover<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _existing_urls: &'life1 HashSet<String>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = ProviderResult<SourceStory>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            Ok(SourceStory {
                title: "The Basement Whistle".to_string(),
                url: "https://old.reddit.com/r/nosleep/comments/abc123/the_basement_whistle/"
                    .to_string(),
                text:
                    "Every night at three in the morning the basement radiator whispered my name."
                        .repeat(6),
            })
        })
    }
}

fn repo_config_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("config")
}

fn make_ctx(tmp: &TempDir) -> McpContext {
    let db_path = tmp.path().join("data").join("studio.db");
    let repo = StudioRepository::open(&db_path).expect("open temp db");
    let templates_dir = tmp.path().join("templates_mode_b");
    let sfx_dir = tmp.path().join("sfx");
    let music_dir = tmp.path().join("music");
    std::fs::create_dir_all(&templates_dir).expect("templates dir");
    std::fs::create_dir_all(&sfx_dir).expect("sfx dir");
    std::fs::create_dir_all(&music_dir).expect("music dir");

    McpContext::new(repo)
        .with_output_root(tmp.path().join("data").join("outputs"))
        .with_library_root(tmp.path().join("data").join("assets").join("library"))
        .with_templates_dir(templates_dir)
        .with_sfx_dir(sfx_dir)
        .with_music_dir(music_dir)
        .with_evidence_path(tmp.path().join("data").join("youtube_seo_evidence.json"))
        .with_config_dir(repo_config_dir())
        .with_source_provider(Arc::new(MockSourceProvider))
}

fn encode_png(img: &RgbaImage) -> Vec<u8> {
    let mut buf = Vec::new();
    PngEncoder::new(&mut buf)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ColorType::Rgba8.into(),
        )
        .expect("encode png");
    buf
}

fn make_rgb_png_bytes(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    let rgb = image::RgbImage::from_pixel(width, height, image::Rgb(color));
    let mut buf = Vec::new();
    PngEncoder::new(&mut buf)
        .write_image(rgb.as_raw(), width, height, ColorType::Rgb8.into())
        .expect("encode rgb png");
    buf
}

fn make_green_screen_sprite_png(w: u32, h: u32) -> Vec<u8> {
    // Opaque chroma-green background (#00FF00) with a red character square in the center.
    let mut img = RgbaImage::from_pixel(w, h, Rgba([0, 255, 0, 255]));
    for y in (h / 4)..(h * 3 / 4) {
        for x in (w / 4)..(w * 3 / 4) {
            img.put_pixel(x, y, Rgba([180, 40, 40, 255]));
        }
    }
    encode_png(&img)
}

fn as_map(val: Value) -> Map<String, Value> {
    val.as_object().cloned().expect("expected json object")
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    body: &str,
    session_id: Option<&str>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(sid) = session_id {
        builder = builder.header(MCP_SESSION_HEADER, sid);
    }
    let req = builder
        .body(Body::from(body.to_string()))
        .expect("build req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let sid = resp
        .headers()
        .get(MCP_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    let json_val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("parse json response")
    };
    (status, sid, json_val)
}

fn contains_forbidden_schema_keys(val: &Value) -> bool {
    match val {
        Value::Object(map) => {
            if map.contains_key("$ref") || map.contains_key("$defs") {
                return true;
            }
            map.values().any(contains_forbidden_schema_keys)
        }
        Value::Array(arr) => arr.iter().any(contains_forbidden_schema_keys),
        _ => false,
    }
}

#[test]
fn tool_registry_has_exact_49_unique_tools_without_ref_or_defs() {
    let tools = all_tools();
    assert_eq!(TOOL_COUNT, 49);
    assert_eq!(tools.len(), 49);

    let mut names = BTreeSet::new();
    for tool in &tools {
        assert!(!tool.name.trim().is_empty());
        assert!(!tool.description.trim().is_empty());
        assert!(
            names.insert(tool.name.clone()),
            "duplicate tool name: {}",
            tool.name
        );

        let serialized = serde_json::to_value(tool).expect("serialize descriptor");
        assert!(
            serialized.get("inputSchema").is_some(),
            "missing inputSchema on {}",
            tool.name
        );
        assert!(
            !contains_forbidden_schema_keys(&serialized),
            "tool {} contains forbidden $ref/$defs",
            tool.name
        );
    }
}

#[tokio::test]
async fn http_mcp_jsonrpc_lifecycle_and_legacy_rest() {
    let tmp = TempDir::new().expect("tempdir");
    let ctx = make_ctx(&tmp);
    let app = build_mcp_router(ctx.clone());

    // Legacy GET /
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("manifest");
    assert_eq!(resp.status(), StatusCode::OK);
    let manifest: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.expect("bytes"))
            .expect("json");
    assert_eq!(manifest["tools"].as_array().expect("tools").len(), 49);

    // Legacy GET /tools
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/tools")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("tools");
    assert_eq!(resp.status(), StatusCode::OK);
    let listed: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.expect("bytes"))
            .expect("json");
    assert_eq!(listed["tools"].as_array().expect("tools").len(), 49);

    // Legacy POST /tools/call (find_story via MockSourceProvider)
    let (status, _, body) = post_json(
        &app,
        "/tools/call",
        &json!({"name": "find_story", "arguments": {}}).to_string(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = body["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("The Basement Whistle"));

    // Legacy unknown tool -> HTTP 500 JSON error without stack trace
    let (status, _, err_body) = post_json(
        &app,
        "/tools/call",
        &json!({"name": "no_such_tool", "arguments": {}}).to_string(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(err_body["error"]
        .as_str()
        .expect("err")
        .contains("Unknown tool"));

    // POST /mcp initialize
    let (status, sid_opt, init_resp) = post_json(
        &app,
        "/mcp",
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": MCP_PROTOCOL_VERSION},
        })
        .to_string(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sid = sid_opt.expect("mcp-session-id header");
    assert!(ctx.has_session(&sid));
    assert_eq!(init_resp["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);

    // notifications/initialized -> 202
    let (status, _, _) = post_json(
        &app,
        "/mcp",
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
        Some(&sid),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // ping
    let (status, _, ping_resp) = post_json(
        &app,
        "/mcp",
        &json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}).to_string(),
        Some(&sid),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ping_resp["result"], json!({}));

    // tools/list
    let (status, _, list_resp) = post_json(
        &app,
        "/mcp",
        &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}).to_string(),
        Some(&sid),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        list_resp["result"]["tools"]
            .as_array()
            .expect("tools")
            .len(),
        49
    );

    // tools/call
    let (status, _, call_resp) = post_json(
        &app,
        "/mcp",
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": "list_sfx_catalog", "arguments": {}},
        })
        .to_string(),
        Some(&sid),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(call_resp["result"]["isError"], false);

    // Batch request (notification + ping + unknown method)
    let (status, _, batch_resp) = post_json(
        &app,
        "/mcp",
        &json!([
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 5, "method": "ping"},
            {"jsonrpc": "2.0", "id": 6, "method": "does/not/exist"},
        ])
        .to_string(),
        Some(&sid),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let replies = batch_resp.as_array().expect("batch array");
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["id"], 5);
    assert_eq!(replies[1]["error"]["code"], -32601);

    // Invalid JSON -> 400 -32700
    let (status, _, bad_json) = post_json(&app, "/mcp", "{not json", Some(&sid)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_json["error"]["code"], -32700);

    // DELETE /mcp -> 204 and clears session
    let del_resp = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/mcp")
                .header(MCP_SESSION_HEADER, &sid)
                .body(Body::empty())
                .expect("del req"),
        )
        .await
        .expect("del");
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);
    assert!(!ctx.has_session(&sid));
}

#[tokio::test]
async fn stdio_ndjson_round_trip() {
    let tmp = TempDir::new().expect("tempdir");
    let ctx = make_ctx(&tmp);

    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"find_story","arguments":{}}}"#,
        r#"{bad ndjson"#,
    ]
    .join("\n")
        + "\n";

    let reader = Cursor::new(input.into_bytes());
    let mut out = Vec::new();
    run_stdio_rw(ctx, reader, &mut out).await.expect("stdio rw");

    let output_str = String::from_utf8(out).expect("utf8");
    let lines: Vec<&str> = output_str.lines().collect();
    assert_eq!(lines.len(), 5, "notification emits no line");

    let r1: Value = serde_json::from_str(lines[0]).expect("init");
    assert_eq!(r1["result"]["protocolVersion"], "2025-03-26");
    let r2: Value = serde_json::from_str(lines[1]).expect("ping");
    assert_eq!(r2["result"], json!({}));
    let r3: Value = serde_json::from_str(lines[2]).expect("list");
    assert_eq!(r3["result"]["tools"].as_array().expect("tools").len(), 49);
    let r4: Value = serde_json::from_str(lines[3]).expect("call");
    assert_eq!(r4["result"]["isError"], false);
    assert!(r4["result"]["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("The Basement Whistle"));
    let r5: Value = serde_json::from_str(lines[4]).expect("parse error");
    assert_eq!(r5["error"]["code"], -32700);
}

#[tokio::test]
async fn end_to_end_mode_b_workflow_and_role_guards() {
    let tmp = TempDir::new().expect("tempdir");
    let ctx = make_ctx(&tmp);

    // Seed project + protagonist character + SFX + BGM files
    let proj = ctx
        .repo
        .create_project("Night Shift", "Horror anthology", "Bleak dread")
        .expect("project");
    let project_id = proj["id"].as_str().expect("project id").to_string();
    let protag = ctx
        .repo
        .upsert_character(
            &project_id,
            "Mr. Kane",
            "Thin tired investigator in a dark trench coat",
            &json!({}),
            true,
            false,
            None,
        )
        .expect("char");
    let protag_id = protag["id"].as_str().expect("char id").to_string();

    std::fs::write(ctx.sfx_dir.join("door_creak.wav"), b"fake-wav").expect("sfx");
    std::fs::write(
        ctx.music_dir.join("00_starter_abyss_drone.mp3"),
        b"fake-mp3",
    )
    .expect("bgm");

    // 1. create_episode (Mode B 'code')
    let ep = dispatch_tool(
        &ctx,
        "create_episode",
        &as_map(json!({
            "project_id": project_id,
            "title": "The Whispering Hall",
            "production_mode": "code",
            "role": "orchestrator",
        })),
    )
    .await
    .expect("create_episode");
    let ep_id = ep["id"].as_str().expect("ep id").to_string();

    // 2. save_beats
    let beats = dispatch_tool(
        &ctx,
        "save_beats",
        &as_map(json!({
            "episode_id": ep_id,
            "beats": [
                {"beat": "The radiator whispers Mr. Kane's name", "tension": 6.5},
                {"beat": "The basement door unlocks itself", "tension": 9.0},
            ],
            "role": "narrator",
        })),
    )
    .await
    .expect("save_beats");
    assert_eq!(beats["beat_count"], 2);

    // 3. save_script
    let script = dispatch_tool(
        &ctx,
        "save_script",
        &as_map(json!({
            "episode_id": ep_id,
            "script_md": "The screaming started before anyone touched the basement door. Mr. Kane froze in the dark hallway.",
            "role": "narrator",
        })),
    )
    .await
    .expect("save_script");
    assert!(script["words"].as_u64().expect("words") > 10);

    // 4. save_storyboard
    let sb = dispatch_tool(
        &ctx,
        "save_storyboard",
        &as_map(json!({
            "episode_id": ep_id,
            "scenes": [
                {
                    "number": 1,
                    "narration": "The screaming started before anyone touched the basement door.",
                    "story_beat": "horror",
                    "visual_description": "16:9 full-bleed single continuous still frame. Subject: slender man, matching reference image identity. Lighting: low-angle lantern casting harsh shadows. STYLE LOCK: 2.5D dark comic-book illustration.",
                    "environment": "Dark basement hallway",
                    "subject": "Mr. Kane",
                    "target_duration_seconds": 4.0,
                },
                {
                    "number": 2,
                    "narration": "He held the flashlight steady as the door opened.",
                    "story_beat": "dread",
                    "visual_description": "16:9 full-bleed frame. Subject: slender man, matching reference image identity. Lighting: narrow practical flashlight beam in darkness. STYLE LOCK: 2.5D dark comic-book illustration.",
                    "environment": "Dark basement hallway",
                    "subject": "Mr. Kane",
                    "target_duration_seconds": 5.0,
                },
            ],
            "role": "director",
        })),
    )
    .await
    .expect("save_storyboard");
    assert_eq!(sb["scene_count"], 2);

    // 5. save_episode_cast (preserves roster profile)
    let cast = dispatch_tool(
        &ctx,
        "save_episode_cast",
        &as_map(json!({
            "episode_id": ep_id,
            "cast": [
                {"name": "Mr. Kane", "profile": "SHOULD BE IGNORED", "aliases": ["Kane"]},
                {"name": "Hallway Shadow", "role": "entity", "profile": "Tall silhouette", "aliases": ["Bong den"]},
            ],
            "role": "director",
        })),
    )
    .await
    .expect("save_episode_cast");
    assert_eq!(cast["count"], 2);
    assert_eq!(cast["cast"][0]["reused_from_roster"], true);
    assert_eq!(
        cast["cast"][0]["profile"],
        "Thin tired investigator in a dark trench coat"
    );
    assert!(ctx
        .output_root
        .join(&ep_id)
        .join("episode_cast.json")
        .is_file());

    // 6. save_acting_direction + get_acting_direction
    dispatch_tool(
        &ctx,
        "save_acting_direction",
        &as_map(json!({
            "episode_id": ep_id,
            "summary": "Tense restraint",
            "scenes": [
                {
                    "scene_number": 1,
                    "subject_type": "human",
                    "rig_mode": "subtle_human",
                    "motivation": "Freezes listening to whispers",
                    "active_joints": ["head", "eyes"],
                }
            ],
            "role": "acting_director",
        })),
    )
    .await
    .expect("save_acting_direction");
    let acting = dispatch_tool(
        &ctx,
        "get_acting_direction",
        &as_map(json!({"episode_id": ep_id})),
    )
    .await
    .expect("get_acting_direction");
    assert_eq!(acting["scene_count"], 1);

    // 7. get_art_set_plan
    let plan = dispatch_tool(
        &ctx,
        "get_art_set_plan",
        &as_map(json!({"episode_id": ep_id, "role": "artist"})),
    )
    .await
    .expect("get_art_set_plan");
    assert!(plan["total_assets"].as_u64().expect("total") >= 2);
    let bg_label = plan["backgrounds"][0]["label"]
        .as_str()
        .expect("bg label")
        .to_string();

    // 8. upsert_project_asset with green-screen PNG auto-cutout
    let green_b64 = BASE64_STANDARD.encode(make_green_screen_sprite_png(32, 32));
    let char_asset = dispatch_tool(
        &ctx,
        "upsert_project_asset",
        &as_map(json!({
            "episode_id": ep_id,
            "kind": "character",
            "label": "Mr. Kane",
            "image_bytes": green_b64,
            "extract_chroma_alpha": true,
            "save_to_library": true,
            "role": "artist",
        })),
    )
    .await
    .expect("upsert_project_asset char");
    assert_eq!(char_asset["chroma_cutout_applied"], true);
    assert_eq!(char_asset["has_alpha"], true);
    let saved_char_path = PathBuf::from(char_asset["path"].as_str().expect("path"));
    let cut_img = image::open(&saved_char_path).expect("open cut").to_rgba8();
    assert_eq!(
        cut_img.get_pixel(0, 0)[3],
        0,
        "green corner must be transparent"
    );

    // Verify primary character image_asset_id linked in roster
    let updated_protag = ctx
        .repo
        .get_character(&protag_id)
        .expect("get")
        .expect("some");
    assert_eq!(updated_protag["image_asset_id"], char_asset["id"]);

    // Upload background PNG
    let bg_b64 = BASE64_STANDARD.encode(make_rgb_png_bytes(64, 36, [20, 22, 30]));
    dispatch_tool(
        &ctx,
        "upsert_project_asset",
        &as_map(json!({
            "episode_id": ep_id,
            "kind": "background",
            "label": bg_label,
            "image_bytes": bg_b64,
            "role": "artist",
        })),
    )
    .await
    .expect("upsert_project_asset bg");

    // 9. upsert_spec (manual override on scene 2) + build_scene_specs_auto
    dispatch_tool(
        &ctx,
        "upsert_spec",
        &as_map(json!({
            "episode_id": ep_id,
            "scene_number": 2,
            "spec_json": {"manual_override": true, "assets": {"background": "custom.png"}},
            "template": "action_door.html",
            "role": "artist",
        })),
    )
    .await
    .expect("upsert_spec");

    let specs_auto = dispatch_tool(
        &ctx,
        "build_scene_specs_auto",
        &as_map(json!({"episode_id": ep_id, "overwrite_manual": false, "role": "artist"})),
    )
    .await
    .expect("build_scene_specs_auto");
    assert_eq!(specs_auto["generated"], 1);
    assert_eq!(specs_auto["preserved_manual"], 1);

    // Overwrite manual = true regenerates both
    let specs_overwrite = dispatch_tool(
        &ctx,
        "build_scene_specs_auto",
        &as_map(json!({"episode_id": ep_id, "overwrite_manual": true})),
    )
    .await
    .expect("build_scene_specs_auto overwrite");
    assert_eq!(specs_overwrite["generated"], 2);

    // 10. trigger_mode_b_pipeline (kill-switch rejection then success)
    ctx.repo
        .set_kill_switch(true, "maintenance")
        .expect("kill switch on");
    let ks_err = dispatch_tool(
        &ctx,
        "trigger_mode_b_pipeline",
        &as_map(json!({"episode_id": ep_id, "stages": ["video", "audio"], "role": "orchestrator"})),
    )
    .await
    .expect_err("kill switch must reject");
    assert!(ks_err.to_string().contains("Kill switch"));

    ctx.repo
        .set_kill_switch(false, "")
        .expect("kill switch off");
    let triggered = dispatch_tool(
        &ctx,
        "trigger_mode_b_pipeline",
        &as_map(json!({"episode_id": ep_id, "stages": ["video", "audio", "assemble"]})),
    )
    .await
    .expect("trigger_mode_b_pipeline");
    assert_eq!(triggered["queued_jobs"].as_array().expect("jobs").len(), 3);

    // Non-code mode rejected
    let flow_ep = dispatch_tool(
        &ctx,
        "create_episode",
        &as_map(json!({"project_id": project_id, "title": "Flow Ep", "production_mode": "flow"})),
    )
    .await
    .expect("flow ep");
    assert!(dispatch_tool(
        &ctx,
        "trigger_mode_b_pipeline",
        &as_map(json!({"episode_id": flow_ep["id"]})),
    )
    .await
    .is_err());

    // 11. Runtime tools: list_sfx_catalog, save_edl (clamp 0.5..=1.7), save_sfx_plan, save_story_tts_markup
    let cat = dispatch_tool(&ctx, "list_sfx_catalog", &Map::new())
        .await
        .expect("sfx cat");
    assert_eq!(cat["sfx_count"], 1);
    assert_eq!(cat["bgm_count"], 1);

    let edl_res = dispatch_tool(
        &ctx,
        "save_edl",
        &as_map(json!({
            "episode_id": ep_id,
            "edl": [
                {"scene_number": 1, "start_seconds": 0.0, "end_seconds": 4.0, "playback_rate": 3.5},
                {"scene_number": 2, "start_seconds": 4.0, "end_seconds": 9.0, "playback_rate": 0.1},
            ],
            "role": "director",
        })),
    )
    .await
    .expect("save_edl");
    let edl_json: Value = serde_json::from_str(
        &std::fs::read_to_string(edl_res["path"].as_str().expect("edl path")).expect("read edl"),
    )
    .expect("parse edl");
    assert_eq!(edl_json["edl"][0]["playback_rate"], 1.7);
    assert_eq!(edl_json["edl"][1]["playback_rate"], 0.5);

    let sfx_res = dispatch_tool(
        &ctx,
        "save_sfx_plan",
        &as_map(json!({
            "episode_id": ep_id,
            "cues": [{"scene_number": 1, "sfx_id": "door_creak", "offset_s": 0.5}],
        })),
    )
    .await
    .expect("save_sfx_plan");
    assert_eq!(sfx_res["cue_count"], 1);

    let markup_res = dispatch_tool(
        &ctx,
        "save_story_tts_markup",
        &as_map(json!({
            "episode_id": ep_id,
            "scenes": [{"scene_number": 1, "markup": "[whisper] The screaming started..."}],
        })),
    )
    .await
    .expect("save_story_tts_markup");
    assert_eq!(markup_res["scene_count"], 1);

    // get_youtube_seo_evidence from alignment + cached evidence file
    let out_dir = ctx.output_root.join(&ep_id);
    std::fs::write(
        out_dir.join("story_alignment.json"),
        serde_json::to_string(&json!([
            {"scene_number": 1, "start_time": 0.0, "end_time": 4.0, "narration": "Opening line"},
            {"scene_number": 2, "start_time": 4.0, "end_time": 9.0, "narration": "Second line"},
        ]))
        .expect("ser"),
    )
    .expect("write align");
    std::fs::write(
        &ctx.evidence_path,
        serde_json::to_string(&json!({"top_tags": ["horror", "nosleep"], "videos_analyzed": 5}))
            .expect("ser"),
    )
    .expect("write evidence");
    let seo = dispatch_tool(
        &ctx,
        "get_youtube_seo_evidence",
        &as_map(json!({"episode_id": ep_id, "refresh_network": false})),
    )
    .await
    .expect("seo");
    assert_eq!(seo["srt_cue_count"], 2);
    assert!(!seo["chapters"].as_array().expect("chapters").is_empty());
    assert_eq!(seo["chapters"][0]["timestamp"], "00:00");

    // compose_thumbnail_ab (1280x720 < 1.95MB JPEG)
    let thumb_b64 = BASE64_STANDARD.encode(make_rgb_png_bytes(640, 360, [30, 35, 50]));
    let thumbs = dispatch_tool(
        &ctx,
        "compose_thumbnail_ab",
        &as_map(json!({
            "episode_id": ep_id,
            "thumb_a_bytes": thumb_b64,
            "thumb_a_hook_lines": ["DO NOT", "OPEN IT"],
            "thumb_b_bytes": thumb_b64,
            "thumb_b_hook_lines": ["AT 3 AM", "IT KNOCKED"],
            "role": "artist",
        })),
    )
    .await
    .expect("compose_thumbnail_ab");
    let thumb_a_path = PathBuf::from(thumbs["thumbnail_a_path"].as_str().expect("thumb a"));
    let meta_a = std::fs::metadata(&thumb_a_path).expect("thumb a meta");
    assert!(meta_a.len() < 1_950_000);
    let dim_a = image::open(&thumb_a_path).expect("open thumb a");
    assert_eq!((dim_a.width(), dim_a.height()), (1280, 720));

    // 12. submit_package_metadata + schedule_publish (blocked before QC pass!)
    dispatch_tool(
        &ctx,
        "submit_package_metadata",
        &as_map(json!({
            "episode_id": ep_id,
            "title": "The Whispering Hall Basement Story",
            "description": "00:00 Intro",
            "tags": ["horror", "nosleep"],
            "role": "publisher",
        })),
    )
    .await
    .expect("submit_package_metadata");
    assert!(dispatch_tool(
        &ctx,
        "schedule_publish",
        &as_map(
            json!({"episode_id": ep_id, "planned_for": "2026-12-30T18:00:00Z", "role": "publisher"})
        ),
    )
    .await
    .is_err());

    // Non-QC role rejected on submit_qc_verdict
    assert!(dispatch_tool(
        &ctx,
        "submit_qc_verdict",
        &as_map(json!({
            "episode_id": ep_id,
            "verdict": {"verdict": "pass", "overall": 9.0, "scores": {}, "failing_scenes": [], "evidence": []},
            "role": "narrator",
        })),
    )
    .await
    .is_err());

    // Bad rubric math rejected via qc_rubric::validate_verdict
    assert!(dispatch_tool(
        &ctx,
        "submit_qc_verdict",
        &as_map(json!({
            "episode_id": ep_id,
            "verdict": {
                "verdict": "pass",
                "overall": 9.5,
                "scores": {"hook": 8.0, "consistency": 8.0, "visual": 8.0, "pacing": 8.0, "retention": 8.0},
                "failing_scenes": [],
                "evidence": ["hook: good", "consistency: good", "visual: good", "pacing: good", "retention: good"],
            },
            "role": "qc",
        })),
    )
    .await
    .is_err());

    // Valid QC pass verdict
    dispatch_tool(
        &ctx,
        "submit_qc_verdict",
        &as_map(json!({
            "episode_id": ep_id,
            "verdict": {
                "verdict": "pass",
                "overall": 8.5,
                "scores": {"hook": 8.5, "consistency": 8.5, "visual": 8.5, "pacing": 8.5, "retention": 8.5},
                "failing_scenes": [],
                "evidence": [
                    "hook: concrete scream opener",
                    "consistency: matches roster",
                    "visual: clean framing",
                    "pacing: brisk cuts",
                    "retention: strong dread",
                ],
            },
            "role": "qc",
        })),
    )
    .await
    .expect("submit_qc_verdict");

    let scheduled = dispatch_tool(
        &ctx,
        "schedule_publish",
        &as_map(json!({
            "episode_id": ep_id,
            "planned_for": "2026-12-30T18:00:00Z",
            "role": "publisher",
        })),
    )
    .await
    .expect("schedule_publish");
    assert_eq!(scheduled["publish_status"], "scheduled");

    // 13. create_episode_batch (1..=50) + get_batch_progress
    assert!(dispatch_tool(
        &ctx,
        "create_episode_batch",
        &as_map(json!({"project_id": project_id, "count": 0})),
    )
    .await
    .is_err());
    assert!(dispatch_tool(
        &ctx,
        "create_episode_batch",
        &as_map(json!({"project_id": project_id, "count": 51})),
    )
    .await
    .is_err());
    let batch_res = dispatch_tool(
        &ctx,
        "create_episode_batch",
        &as_map(json!({
            "project_id": project_id,
            "name": "Season 2",
            "count": 3,
            "production_mode": "code",
            "series_mode": "anthology",
            "role": "orchestrator",
        })),
    )
    .await
    .expect("create_episode_batch");
    assert_eq!(batch_res["count"], 3);
    let batch_id = batch_res["batch"]["id"]
        .as_str()
        .expect("batch id")
        .to_string();
    let progress = dispatch_tool(
        &ctx,
        "get_batch_progress",
        &as_map(json!({"batch_id": batch_id})),
    )
    .await
    .expect("get_batch_progress");
    assert_eq!(progress["summary"]["total"], 3);
    assert_eq!(progress["summary"]["remaining"], 3);
    assert!(progress["next_episode_id"].is_string());

    // 14. Strategy: update restricted to orchestrator, get_strategy readable by ALL 8 roles
    assert!(dispatch_tool(
        &ctx,
        "update_strategy",
        &as_map(json!({"project_id": project_id, "strategy": {"tone": "cold"}, "rationale": "x", "role": "narrator"})),
    )
    .await
    .is_err());
    dispatch_tool(
        &ctx,
        "update_strategy",
        &as_map(json!({"project_id": project_id, "strategy": {"tone": "cold"}, "rationale": "baseline", "role": "orchestrator"})),
    )
    .await
    .expect("update_strategy");
    for role in ROLE_ORDER {
        let st = dispatch_tool(
            &ctx,
            "get_strategy",
            &as_map(json!({"project_id": project_id, "role": role})),
        )
        .await
        .expect("all roles can read strategy");
        assert_eq!(st["strategy"]["strategy"]["tone"], "cold");
    }

    // 15. claim_task / submit_task role guards
    let task = ctx
        .repo
        .create_task(
            "narrator",
            "write_script",
            &json!({"ep": ep_id}),
            Some(&ep_id),
            Some(&project_id),
            None,
        )
        .expect("create_task");
    let task_id = task["id"].as_str().expect("task id").to_string();
    let pending = dispatch_tool(
        &ctx,
        "list_pending_tasks",
        &as_map(json!({"role": "narrator"})),
    )
    .await
    .expect("list_pending_tasks");
    assert_eq!(pending["total"], 1);
    assert!(dispatch_tool(
        &ctx,
        "claim_task",
        &as_map(json!({"task_id": task_id, "role": "artist"})),
    )
    .await
    .is_err());
    let claimed = dispatch_tool(
        &ctx,
        "claim_task",
        &as_map(json!({"task_id": task_id, "role": "narrator"})),
    )
    .await
    .expect("claim_task");
    assert_eq!(claimed["status"], "claimed");
    assert!(dispatch_tool(
        &ctx,
        "submit_task",
        &as_map(json!({"task_id": task_id, "role": "director", "result": {"ok": true}})),
    )
    .await
    .is_err());
    let submitted = dispatch_tool(
        &ctx,
        "submit_task",
        &as_map(json!({"task_id": task_id, "role": "narrator", "result": {"ok": true}, "status": "completed"})),
    )
    .await
    .expect("submit_task");
    assert_eq!(submitted["status"], "submitted");

    // 16. Packaging review, checkpoint, learnings, templates, starting frame, canon, digest, context, metrics, decision, rate, status
    let pkg_rev = dispatch_tool(
        &ctx,
        "save_packaging_review",
        &as_map(json!({
            "episode_id": ep_id,
            "package": {
                "title": "The Night I Found My Father's Hidden Room",
                "description": "00:00 Intro\n03:00 Cellar",
                "tags": ["horror", "nosleep", "scary", "story", "creepy", "mystery", "dark", "thriller"],
                "benchmark_channels_audited": ["@mrnightmare"],
                "backup_thumbnail_path": "backup.jpg",
                "thumbnail": {
                    "layout": "text_left_subject_right",
                    "aesthetic": "photorealistic_dread",
                    "text": "DO NOT LOOK",
                    "width": 1280,
                    "height": 720,
                    "file_size_bytes": 500000,
                },
            },
            "role": "channel_manager",
        })),
    )
    .await
    .expect("save_packaging_review");
    assert_eq!(pkg_rev["verdict"], "approve");

    dispatch_tool(
        &ctx,
        "record_video_checkpoint",
        &as_map(json!({
            "episode_id": ep_id,
            "video_id": "yt_123",
            "checkpoint_hours": 12,
            "metrics": {"views": 200, "impressions": 500, "ctr_pct": 7.0, "avg_view_pct": 48.0},
            "role": "channel_manager",
        })),
    )
    .await
    .expect("record_video_checkpoint");
    let learnings = dispatch_tool(
        &ctx,
        "list_channel_learnings",
        &as_map(json!({"project_id": project_id})),
    )
    .await
    .expect("learnings");
    assert_eq!(learnings["total"], 1);

    let bad_action_html = r#"<!doctype html><html><body><div>no layers</div></body></html>"#;
    assert!(dispatch_tool(
        &ctx,
        "register_action_template",
        &as_map(json!({"slug": "bad_tpl", "html": bad_action_html, "role": "artist"})),
    )
    .await
    .is_err());

    let action_html = r#"<!doctype html><html><head><style>.layer{position:absolute;inset:0;}</style></head><body><div data-composition-id="scene-001" data-width="1920" data-height="1080"><img class="layer" data-layer="background" data-start="0" data-duration="{{duration}}" style="z-index:0;" src="{{assets.background}}" /><img class="layer" data-layer="character" data-start="0" data-duration="{{duration}}" style="z-index:10;" src="{{assets.character}}" /></div></body></html>"#;
    let reg = dispatch_tool(
        &ctx,
        "register_action_template",
        &as_map(json!({"slug": "door_peek", "html": action_html, "role": "artist"})),
    )
    .await
    .expect("register_action_template");
    assert_eq!(reg["template"], "action_door_peek.html");
    assert!(dispatch_tool(
        &ctx,
        "register_action_template",
        &as_map(
            json!({"slug": "door_peek", "html": action_html, "overwrite": false, "role": "artist"})
        ),
    )
    .await
    .is_err());
    dispatch_tool(
        &ctx,
        "register_action_template",
        &as_map(
            json!({"slug": "door_peek", "html": action_html, "overwrite": true, "role": "artist"}),
        ),
    )
    .await
    .expect("register_action_template overwrite");
    let tpls = dispatch_tool(&ctx, "list_mode_b_templates", &Map::new())
        .await
        .expect("list_mode_b_templates");
    assert_eq!(tpls["total"], 1);

    // Invalid PNG rejected on upsert_starting_frame
    assert!(dispatch_tool(
        &ctx,
        "upsert_starting_frame",
        &as_map(json!({
            "episode_id": ep_id,
            "scene_number": 1,
            "image_bytes": BASE64_STANDARD.encode(b"not a png"),
        })),
    )
    .await
    .is_err());

    let frame_res = dispatch_tool(
        &ctx,
        "upsert_starting_frame",
        &as_map(json!({
            "episode_id": ep_id,
            "scene_number": 1,
            "image_bytes": bg_b64,
            "prompt": "frame 1",
            "role": "artist",
        })),
    )
    .await
    .expect("upsert_starting_frame");
    assert_eq!(frame_res["width"], 64);
    assert_eq!(frame_res["height"], 36);

    dispatch_tool(
        &ctx,
        "save_canon_entries",
        &as_map(json!({
            "episode_id": ep_id,
            "entries": [{
                "character_id": protag_id,
                "event": "Heard radiator whisper",
                "cause": "Entered basement",
                "outcome": "Left door locked",
                "where": "Basement hallway",
                "scene_numbers": [1],
            }],
            "role": "narrator",
        })),
    )
    .await
    .expect("save_canon_entries");

    ctx.repo
        .update_episode_status(&ep_id, "published")
        .expect("mark published");
    dispatch_tool(
        &ctx,
        "save_character_digest",
        &as_map(json!({
            "episode_id": ep_id,
            "entries": [{
                "character_id": protag_id,
                "event": "Heard radiator whisper",
                "cause": "Entered basement",
                "outcome": "Left door locked",
                "where": "Basement hallway",
                "source_episode_ids": [ep_id],
                "source_scene_numbers": [1],
            }],
            "role": "narrator",
        })),
    )
    .await
    .expect("save_character_digest");
    let digest = dispatch_tool(
        &ctx,
        "get_character_digest",
        &as_map(json!({"project_id": project_id})),
    )
    .await
    .expect("digest");
    assert_eq!(digest["entries"].as_array().expect("entries").len(), 1);
    let hist = dispatch_tool(
        &ctx,
        "get_digest_entry_history",
        &as_map(json!({"character_id": protag_id, "scene_numbers": [1]})),
    )
    .await
    .expect("hist");
    assert_eq!(hist["entries"].as_array().expect("entries").len(), 1);

    let bible = dispatch_tool(
        &ctx,
        "get_project_bible",
        &as_map(json!({"project_id": project_id})),
    )
    .await
    .expect("bible");
    assert_eq!(bible["roster_summary"]["total"], 1);

    let ep_ctx = dispatch_tool(
        &ctx,
        "get_episode_context",
        &as_map(json!({"episode_id": ep_id})),
    )
    .await
    .expect("context");
    assert_eq!(ep_ctx["episode"]["id"], ep_id);
    assert_eq!(ep_ctx["starting_frames"].as_array().expect("sf").len(), 1);

    let metrics = dispatch_tool(
        &ctx,
        "get_metrics",
        &as_map(json!({"episode_id": ep_id, "role": "channel_manager"})),
    )
    .await
    .expect("metrics");
    assert_eq!(metrics["total"], 0);

    let dec = dispatch_tool(
        &ctx,
        "log_decision",
        &as_map(json!({
            "decision_type": "pacing",
            "rationale": "Keep opening tight",
            "evidence_strength": "strong",
            "episode_id": ep_id,
            "project_id": project_id,
        })),
    )
    .await
    .expect("log_decision");
    assert_eq!(dec["evidence_strength"], "strong");

    let rating = dispatch_tool(&ctx, "rate_episode", &as_map(json!({"episode_id": ep_id})))
        .await
        .expect("rate_episode");
    assert_eq!(rating["scene_count"], 2);
    assert!(rating["scores"]["storytelling"].is_number());

    ctx.repo
        .create_review(
            &ep_id,
            "operator_feedback",
            "approved",
            "Quality score: 8.5/10",
        )
        .expect("review");
    let status = dispatch_tool(&ctx, "episode_status", &as_map(json!({"limit": 10})))
        .await
        .expect("episode_status");
    assert!(status["total"].as_u64().expect("total") >= 2);
    // Unknown role rejected on get_strategy
    assert!(dispatch_tool(
        &ctx,
        "get_strategy",
        &as_map(json!({"project_id": project_id, "role": "nonexistent_role"})),
    )
    .await
    .is_err());

    // upsert_spec accepts JSON string payload as well as object
    let str_spec = dispatch_tool(
        &ctx,
        "upsert_spec",
        &as_map(json!({
            "episode_id": ep_id,
            "scene_number": 3,
            "spec_json": r#"{"manual_override":true,"note":"from string"}"#,
            "template": "comic_scene_v2.html",
        })),
    )
    .await
    .expect("upsert_spec string");
    assert_eq!(str_spec["spec"]["note"], "from string");

    // force=true bypasses missing QC on a fresh episode
    let forced = dispatch_tool(
        &ctx,
        "schedule_publish",
        &as_map(json!({
            "episode_id": flow_ep["id"],
            "planned_for": "2026-12-31T18:00:00Z",
            "force": true,
        })),
    )
    .await
    .expect("schedule_publish force");
    assert_eq!(forced["publish_status"], "scheduled");

    // queue_story short-circuits already-queued source URLs without hitting network
    let existing_url = "https://example.com/r/nosleep/comments/dup/";
    ctx.repo
        .create_episode(&project_id, "Dup", existing_url, "text", "flow")
        .expect("dup ep");
    let dup_res = dispatch_tool(&ctx, "queue_story", &as_map(json!({"url": existing_url})))
        .await
        .expect("queue_story dup");
    assert_eq!(dup_res["status"], "already_queued");

    // rate_episode on missing episode returns error object
    let missing_rate = dispatch_tool(
        &ctx,
        "rate_episode",
        &as_map(json!({"episode_id": "missing-id"})),
    )
    .await
    .expect("missing rate");
    assert_eq!(missing_rate["error"], "Episode not found");

    let found_ep = status["episodes"]
        .as_array()
        .expect("eps")
        .iter()
        .find(|e| e["id"] == ep_id)
        .expect("ep row");
    assert_eq!(found_ep["quality_score"], "Quality score: 8.5/10");
}

#[tokio::test]
async fn produce_episode_and_queue_story_expose_mode_checkpoint_and_model_overrides() {
    let tools = all_tools();
    let produce_desc = tools
        .iter()
        .find(|t| t.name == "produce_episode")
        .expect("produce_episode descriptor");
    let props = produce_desc.input_schema["properties"]
        .as_object()
        .expect("properties");
    for key in [
        "episode_id",
        "approve_all",
        "production_mode",
        "stop_after",
        "image_model",
        "profile",
        "shot_mode",
        "background",
    ] {
        assert!(props.contains_key(key), "missing property '{key}'");
    }

    let queue_desc = tools
        .iter()
        .find(|t| t.name == "queue_story")
        .expect("queue_story descriptor");
    assert!(queue_desc.input_schema["properties"]
        .as_object()
        .expect("queue props")
        .contains_key("production_mode"));

    let tmp = TempDir::new().expect("tempdir");
    let ctx = make_ctx(&tmp);

    // Invalid production_mode and stop_after are rejected cleanly.
    let bad_mode = dispatch_tool(
        &ctx,
        "produce_episode",
        &as_map(json!({"production_mode": "invalid"})),
    )
    .await;
    assert!(bad_mode.is_err());

    let bad_stop = dispatch_tool(
        &ctx,
        "produce_episode",
        &as_map(json!({"stop_after": "unknown_stage"})),
    )
    .await;
    assert!(bad_stop.is_err());

    let bad_queue_mode = dispatch_tool(
        &ctx,
        "queue_story",
        &as_map(json!({
            "url": "https://example.com/r/nosleep/comments/x/",
            "production_mode": "bad"
        })),
    )
    .await;
    assert!(bad_queue_mode.is_err());

    // Valid background produce_episode creates episode with requested production_mode=gemini
    // and returns immediately without blocking on external services.
    let existing_url = "https://example.com/r/nosleep/comments/dup_mode/";
    let proj = ctx
        .repo
        .create_project("Night Shift", "Test", "")
        .expect("proj");
    let pid = proj["id"].as_str().unwrap();
    let ep = ctx
        .repo
        .create_episode(pid, "Mode C Existing", existing_url, "text", "gemini")
        .expect("ep");
    let ep_id = ep["id"].as_str().unwrap();

    let bg = dispatch_tool(
        &ctx,
        "produce_episode",
        &as_map(json!({
            "episode_id": ep_id,
            "production_mode": "gemini",
            "stop_after": "assets",
            "image_model": "flow-image",
            "profile": "auto",
            "background": true,
        })),
    )
    .await
    .expect("produce_episode background");
    assert_eq!(bg["id"], ep_id);
    assert_eq!(bg["status"], "running");
    assert_eq!(bg["background"], true);
    assert_eq!(bg["stop_after"], "assets");
    assert_eq!(bg["image_model"], "flow-image");
    assert_eq!(bg["profile"], "auto");
}
