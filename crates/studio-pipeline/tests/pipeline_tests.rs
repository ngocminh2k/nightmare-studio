use async_trait::async_trait;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use studio_core::config_loader::{load_config, ResourceSpec, StudioConfig};
use studio_core::domain::EpisodeStatus;
use studio_db::StudioRepository;
use studio_media::mode_b::{ModeBRenderResult, MotionCapabilityReport, SceneSpec};
use studio_pipeline::{
    ascii_slug, asset_filename, build_scene_spec_direct, build_storyboard,
    character_action_variants, cluster_backgrounds, export_episode_package, load_mode_c_prompts,
    pace_scenes, scene_asset_key, segment_script_sentences, write_image_prompt_csv,
    EpisodeProductionService, GeminiBridge, JobRunner, ModeBRenderer, PipelineError,
    PipelineResult, ResourcePool, Scheduler, Worker, ACTING_SCHEMA, ART_SET_SCHEMA, BEATS_SCHEMA,
    DEFAULT_IMAGE_SIZE, DEFAULT_PRIORITY, EDL_SCHEMA, EPISODE_CAST_SCHEMA,
    MODE_B_SPEC_BLOCKED_REASON, MODE_C_QUOTA_BLOCKED_REASON, SCENE_SPEC_SCHEMA, SCRIPT_SCHEMA,
    STARTING_FRAME_BLOCKED_REASON, STORYBOARD_SCHEMA, YIELD_PRIORITY,
};
use studio_providers::contracts::{
    AudioProvider, ChatMessage, LlmProvider, MediaProvider, ProviderError, ProviderResult,
    SourceStory, StructuredLlmBridge,
};
use tempfile::TempDir;

fn repo_config_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config")
}

fn repo_templates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../templates/mode_b")
}

fn open_temp_repo() -> (TempDir, StudioRepository) {
    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("studio.db");
    let repo = StudioRepository::open(&db_path).expect("open temp repo");
    (dir, repo)
}

fn create_project_and_episode(
    repo: &StudioRepository,
    mode: &str,
    status: &str,
) -> (String, String) {
    let proj = repo
        .create_project("Nightmare", "Horror series", "Victor Kane brand bible")
        .expect("create project");
    let pid = proj["id"].as_str().expect("project id").to_string();
    let ep = repo
        .create_episode(
            &pid,
            "The Whispering Cellar",
            &format!("https://reddit.com/r/nosleep/{}", uuid::Uuid::new_v4()),
            "A man heard knocking beneath the cellar stairs at 3 AM.",
            mode,
        )
        .expect("create episode");
    let eid = ep["id"].as_str().expect("episode id").to_string();
    if status != "discovered" {
        repo.update_episode_status(&eid, status)
            .expect("update status");
    }
    (pid, eid)
}

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

struct MockBridge {
    json_fn: Box<dyn Fn(&str, &str) -> ProviderResult<Value> + Send + Sync>,
    text_fn: Box<dyn Fn(&str, &str) -> ProviderResult<String> + Send + Sync>,
    image_fn: Box<dyn Fn(&str, &str, &str, &str, &str) -> ProviderResult<Vec<u8>> + Send + Sync>,
    seen_image_sizes: Arc<Mutex<Vec<String>>>,
}

impl MockBridge {
    fn ok_default() -> Self {
        Self {
            json_fn: Box::new(|step, _| match step {
                "extract_beats" => Ok(json!({
                    "beats": [
                        { "beat": "Knocking starts beneath the cellar.", "tension": 0.6 },
                        { "beat": "The door opens from inside.", "tension": 0.9 }
                    ]
                })),
                "build_storyboard" => Ok(json!({
                    "scenes": [
                        {
                            "number": 1,
                            "visual_description": "Low angle cellar stairs dimly lit by lantern.",
                            "shot_type": "wide_establishing",
                            "subject": "Victor Kane",
                            "environment": "cellar"
                        }
                    ]
                })),
                "direct_acting" => Ok(json!({
                    "summary": "Restrained dread",
                    "scenes": [
                        {
                            "scene_number": 1,
                            "subject_type": "human",
                            "rig_mode": "subtle_human",
                            "camera_motion": "static",
                            "tension_level": "dread"
                        }
                    ]
                })),
                "extract_episode_cast" => Ok(json!({
                    "characters": [
                        {
                            "name": "Victor Kane",
                            "role": "protagonist",
                            "profile": "Gaunt investigator in charcoal fur-collar coat.",
                            "aliases": ["Victor"]
                        },
                        {
                            "name": "Beth Reid",
                            "role": "supporting",
                            "profile": "Pale young woman in winter wool coat.",
                            "aliases": ["Beth"]
                        }
                    ]
                })),
                "make_art_set_background" => Ok(json!({
                    "assets": [
                        {
                            "kind": "background",
                            "label": "bg_01_cellar",
                            "prompt": "16:9 full-bleed dark cellar interior with stone stairs, warm amber lantern lighting, charcoal deep shadow. No person in frame. STYLE LOCK: 2.5D dark comic-book illustration."
                        }
                    ]
                })),
                "make_art_set_character" => Ok(json!({
                    "assets": [
                        {
                            "kind": "character",
                            "label": "Victor Kane",
                            "prompt": "16:9 full-body character portrait of a sharp-featured slender man in a dark wool coat and silver ring, matching reference image character identity, neutral standing pose, chiaroscuro lantern lighting, charcoal and amber palette. STYLE LOCK: 2.5D dark comic-book illustration."
                        }
                    ]
                })),
                "make_edl" => Ok(json!({
                    "edl": [
                        { "scene_number": 1, "start_seconds": 0.0, "end_seconds": 4.0, "playback_rate": 1.0, "transition": "cut" }
                    ]
                })),
                _ => Ok(json!({})),
            }),
            text_fn: Box::new(|_, _| {
                Ok("The screaming started before anyone touched the cellar door. Victor Kane stood still and listened to the brass latch shiver in the damp dark. Was there really someone waiting below?".to_string())
            }),
            image_fn: Box::new(|_, _, _, _, _| {
                Ok(vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 1])
            }),
            seen_image_sizes: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl StructuredLlmBridge for MockBridge {
    async fn generate_json(
        &self,
        step: &str,
        prompt: &str,
        _system_instruction: &str,
        _schema: &Value,
    ) -> ProviderResult<Value> {
        (self.json_fn)(step, prompt)
    }

    async fn generate_text(
        &self,
        step: &str,
        prompt: &str,
        _system_instruction: &str,
    ) -> ProviderResult<String> {
        (self.text_fn)(step, prompt)
    }

    async fn generate_image(
        &self,
        step: &str,
        prompt: &str,
        aspect_ratio: &str,
        image_size: &str,
        background: &str,
    ) -> ProviderResult<Vec<u8>> {
        if let Ok(mut sizes) = self.seen_image_sizes.lock() {
            sizes.push(image_size.to_string());
        }
        (self.image_fn)(step, prompt, aspect_ratio, image_size, background)
    }
}

struct MockLlm {
    response: String,
}

#[async_trait]
impl LlmProvider for MockLlm {
    fn name(&self) -> &str {
        "mock_llm"
    }

    async fn generate(&self, _messages: &[ChatMessage]) -> ProviderResult<String> {
        Ok(self.response.clone())
    }
}

struct MockMedia {
    fail_images: bool,
    durations_seen: Arc<Mutex<Vec<Option<u32>>>>,
}

impl MockMedia {
    fn write_tiny_mp4(output_path: &Path) -> std::io::Result<()> {
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p)?;
        }
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ])
            .arg(output_path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if status.map(|s| s.success()).unwrap_or(false) && output_path.is_file() {
            Ok(())
        } else {
            fs::write(output_path, vec![b'M'; 128])
        }
    }
}

#[async_trait]
impl MediaProvider for MockMedia {
    fn name(&self) -> &str {
        "mock_media"
    }

    async fn generate_image(&self, _prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        if self.fail_images {
            return Err(ProviderError::unavailable("mock_media", "upstream down"));
        }
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(output_path, b"PNG_DATA_OK_NONEMPTY")?;
        Ok(output_path.to_path_buf())
    }

    async fn generate_video(
        &self,
        _image_path: &Path,
        _motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        if let Ok(mut d) = self.durations_seen.lock() {
            d.push(duration_s);
        }
        Self::write_tiny_mp4(output_path)?;
        Ok(output_path.to_path_buf())
    }
}

struct MockAudio;

#[async_trait]
impl AudioProvider for MockAudio {
    fn name(&self) -> &str {
        "mock_audio"
    }

    async fn generate_speech(
        &self,
        _text: &str,
        output_path: &Path,
        _voice: Option<&str>,
        _speed: Option<f64>,
    ) -> ProviderResult<PathBuf> {
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p)?;
        }
        // Real 1s sine WAV so duration probing works (story chunk path probes it).
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100:duration=1",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(output_path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        match status {
            Ok(s) if s.success() => Ok(output_path.to_path_buf()),
            _ => {
                fs::write(output_path, vec![b'A'; 1200])?;
                Ok(output_path.to_path_buf())
            }
        }
    }
}

struct MockRenderer;

impl ModeBRenderer for MockRenderer {
    fn render(
        &self,
        spec: &SceneSpec,
        _template_html: &str,
        output_path: &Path,
        _assets_root: &Path,
    ) -> PipelineResult<ModeBRenderResult> {
        assert!(spec.duration_seconds <= 10.0);
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(output_path, vec![b'V'; 256])?;
        Ok(ModeBRenderResult {
            output_path: output_path.to_path_buf(),
            composition_path: output_path.with_extension("html"),
            duration_seconds: spec.duration_seconds,
            fps: 24,
            warnings: Vec::new(),
            layers: Vec::new(),
            motion: MotionCapabilityReport {
                independent_moving_layers: 2,
                has_camera_move: true,
                meets_minimum: true,
                warnings: Vec::new(),
                moving_layer_names: vec!["bg".into(), "char".into()],
            },
        })
    }
}

// ---------------------------------------------------------------------------
// 1. Mode C GeminiBridge & Schemas
// ---------------------------------------------------------------------------

#[test]
fn schemas_contain_no_ref_or_defs_and_prompts_load() {
    let schemas = [
        &*BEATS_SCHEMA,
        &*SCRIPT_SCHEMA,
        &*STORYBOARD_SCHEMA,
        &*ACTING_SCHEMA,
        &*EPISODE_CAST_SCHEMA,
        &*ART_SET_SCHEMA,
        &*SCENE_SPEC_SCHEMA,
        &*EDL_SCHEMA,
    ];
    for schema in schemas {
        let s = serde_json::to_string(schema).expect("serialize schema");
        assert!(!s.contains("$ref"), "schema must not contain $ref: {s}");
        assert!(!s.contains("$defs"), "schema must not contain $defs: {s}");
    }

    let prompts = load_mode_c_prompts(Some(&repo_config_dir().join("prompt/mode_c.yaml")))
        .expect("load mode_c.yaml");
    let rendered = prompts
        .render(
            "build_storyboard",
            &[("title", "Test"), ("scenes", "1: Hello")],
        )
        .expect("render template");
    assert!(rendered.contains("{\"scenes\":"));
    assert!(!rendered.contains("{{"));
}

#[tokio::test]
async fn gemini_bridge_maps_bad_output_to_contract_and_defaults_1k_and_traces() {
    let (_tmp, repo) = open_temp_repo();
    let (pid, eid) = create_project_and_episode(&repo, "gemini", "selected");

    let mut bad_text = MockBridge::ok_default();
    bad_text.json_fn =
        Box::new(|_, _| Err(ProviderError::bad_output("router_text", "malformed JSON")));
    let sizes = Arc::clone(&bad_text.seen_image_sizes);
    let bridge = GeminiBridge::new(
        Arc::new(bad_text),
        Some(Arc::new(MockBridge {
            json_fn: Box::new(|_, _| {
                Err(ProviderError::bad_output("router_text", "malformed JSON"))
            }),
            text_fn: Box::new(|_, _| {
                Err(ProviderError::quota_exceeded("router_text", "429 limit"))
            }),
            image_fn: Box::new(|_, _, _, _, _| Ok(vec![1, 2, 3])),
            seen_image_sizes: Arc::new(Mutex::new(Vec::new())),
        })),
        Some(repo.clone()),
        &eid,
        &pid,
    );

    // BadOutput -> PipelineError::Contract (NOT Blocked)
    let err = bridge
        .generate_json("extract_beats", "p", "sys", Some(&BEATS_SCHEMA), "")
        .await
        .expect_err("expected Contract error");
    assert!(matches!(err, PipelineError::Contract(_)), "got {err:?}");
    assert_eq!(err.blocked_reason(), None);

    // QuotaExceeded -> PipelineError::Blocked(gemini_quota)
    let err = bridge
        .generate_text("write_script", "p", "sys", "")
        .await
        .expect_err("expected Blocked error");
    assert_eq!(err.blocked_reason(), Some(MODE_C_QUOTA_BLOCKED_REASON));

    // Default image_size is "1K" when caller passes ""
    assert_eq!(DEFAULT_IMAGE_SIZE, "1K");
    let img_bytes = bridge
        .generate_image("make_art_set", "dark hall", "", "16:9", "", "opaque")
        .await
        .expect("image ok");
    assert!(!img_bytes.is_empty());
    assert_eq!(*sizes.lock().expect("sizes lock"), vec!["1K".to_string()]);

    // All 3 calls recorded into llm_call_traces
    let traces = repo.list_llm_calls(&eid).expect("list traces");
    assert_eq!(traces.len(), 3);
    assert!(traces.iter().any(|t| t["modality"] == "image"));
    assert!(traces.iter().any(|t| t["step"] == "extract_beats"));
    assert!(traces.iter().any(|t| t["step"] == "write_script"));

    // Missing text_adapter must fail with Contract (D-149: never falls back to image_adapter)
    let no_text = GeminiBridge::new(
        Arc::new(MockBridge::ok_default()),
        None,
        Some(repo),
        &eid,
        &pid,
    );
    let err = no_text
        .generate_json("extract_beats", "p", "sys", None, "")
        .await
        .expect_err("expected missing text adapter error");
    assert!(matches!(err, PipelineError::Contract(_)));
}

// ---------------------------------------------------------------------------
// 2. Deterministic Mode C helpers
// ---------------------------------------------------------------------------

#[test]
fn deterministic_helpers_slug_segment_pace_cluster_variants_and_spec() {
    // Vietnamese diacritic slug parity
    assert_eq!(ascii_slug("Hầm Đá Cũ"), "ham_da_cu");
    assert_eq!(
        asset_filename("background", "bg_01_hầm"),
        "background_bg_01_ham.png"
    );
    assert_eq!(
        scene_asset_key("background", "bg_01_hầm"),
        "background_bg_01_ham"
    );

    // segment_script_sentences preserves text and splits long sentences
    let long_sentence = (0..35)
        .map(|i| format!("word{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!("{long_sentence}. Short one. Tail.");
    let segs = segment_script_sentences(&script, 16);
    assert!(segs.len() >= 3);
    let joined = segs.join(" ");
    assert!(joined.contains("word0") && joined.contains("word34") && joined.contains("Tail."));

    // pace_scenes clamps strictly to 4.0..=8.0
    let mut scenes = vec![
        json!({ "number": 1, "narration": "Run!" }),
        json!({ "number": 2, "narration": "a ".repeat(40).trim() }),
    ];
    pace_scenes(&mut scenes, "Run! long", 2.5, 4.0, 8.0, 900.0);
    for sc in &scenes {
        let d = sc["target_duration_seconds"].as_f64().expect("dur");
        assert!((4.0..=8.0).contains(&d), "out of range: {d}");
    }
    // Even if caller passes max_seconds = 15.0, hard cap <= 10.0 is enforced.
    pace_scenes(&mut scenes, "test", 2.5, 4.0, 15.0, 900.0);
    for sc in &scenes {
        let d = sc["target_duration_seconds"].as_f64().expect("dur");
        assert!(d <= 10.0, "violated 10s hard cap: {d}");
    }

    // cluster_backgrounds inherits previous cluster when blank & honors max_backgrounds
    let bg_scenes = vec![
        json!({ "number": 1, "environment": "tunnel entrance" }),
        json!({ "number": 2, "environment": "" }),
        json!({ "number": 3, "environment": "inside car" }),
        json!({ "number": 4, "environment": "tunnel exit" }),
    ];
    let clusters = cluster_backgrounds(&bg_scenes, 0);
    assert_eq!(clusters.len(), 3);
    assert_eq!(clusters[0]["scene_numbers"], json!([1, 2]));
    let capped = cluster_backgrounds(&bg_scenes, 2);
    assert_eq!(capped.len(), 2);

    // character_action_variants deduplicates overlapping props
    let characters = vec![
        json!({ "name": "Victor Kane", "role": "protagonist", "profile": "First person narrator" }),
    ];
    let v_scenes = vec![
        json!({ "number": 1, "subject": "narrator" }),
        json!({ "number": 2, "subject": "Victor Kane" }),
        json!({ "number": 3, "subject": "Victor Kane" }),
    ];
    let acting = json!({
        "scenes": [
            { "scene_number": 1, "rig_mode": "purposeful_prop_action", "required_action_asset": "steel flashlight", "motivation": "scanning" },
            { "scene_number": 2, "rig_mode": "purposeful_prop_action", "required_action_asset": "steel flashlight beam", "motivation": "sweeping" },
            { "scene_number": 3, "rig_mode": "subtle_human", "required_action_asset": "" }
        ]
    });
    let variants = character_action_variants(&acting, &v_scenes, &characters);
    let vk = &variants["Victor Kane"];
    assert_eq!(
        vk.len(),
        2,
        "expected neutral + 1 merged flashlight variant: {vk:?}"
    );
    assert_eq!(vk[0]["variant"], "");
    assert_eq!(vk[0]["scenes"], json!([3]));
    assert_eq!(vk[1]["scenes"], json!([1, 2]));

    // build_scene_spec_direct produces 0 ghost asset keys and suppresses repeated slow_push
    let mut asset_paths = BTreeMap::new();
    asset_paths.insert(
        "background_bg_01_tunnel_entrance".into(),
        "/tmp/bg.png".into(),
    );
    asset_paths.insert("character_victor_kane".into(), "/tmp/vk.png".into());
    let spec = build_scene_spec_direct(
        &json!({ "number": 1, "subject": "Victor Kane", "shot_type": "wide", "environment": "tunnel" }),
        &clusters,
        &asset_paths,
        &characters,
        Some(
            &json!({ "camera_motion": "slow_push", "rig_mode": "subtle_human", "tension_level": "calm" }),
        ),
        Some(&variants),
        25.0, // > 10s must be clamped!
        "background_bg_01_tunnel_entrance",
    );
    assert!(spec["duration_seconds"].as_f64().expect("dur") <= 10.0);
    assert_eq!(spec["variables"]["camera_motion"], "static");
    for val in spec["assets"].as_object().expect("assets").values() {
        let key = val.as_str().expect("key str");
        assert!(asset_paths.contains_key(key), "ghost key emitted: {key}");
    }
}

#[tokio::test]
async fn build_storyboard_invokes_on_progress_incrementally() {
    let (_tmp, repo) = open_temp_repo();
    let (pid, eid) = create_project_and_episode(&repo, "gemini", "script_approved");
    let bridge = GeminiBridge::new(
        Arc::new(MockBridge::ok_default()),
        Some(Arc::new(MockBridge::ok_default())),
        Some(repo),
        &eid,
        &pid,
    );
    let prompts =
        load_mode_c_prompts(Some(&repo_config_dir().join("prompt/mode_c.yaml"))).expect("prompts");
    // Generate enough sentences to produce > 20 scenes (2 batches)
    let script = (1..=45)
        .map(|i| {
            format!("Sentence {i} describes the creeping shadows inside the dark cellar tunnel.")
        })
        .collect::<Vec<_>>()
        .join(" ");
    let calls = Arc::new(Mutex::new(0usize));
    let calls_cb = Arc::clone(&calls);
    let on_progress = move |partial: &[Value]| {
        if let Ok(mut c) = calls_cb.lock() {
            *c += 1;
        }
        assert!(!partial.is_empty());
    };
    let scenes = build_storyboard(
        &bridge,
        &prompts,
        "Cellar",
        &script,
        None,
        &[],
        &[],
        Some(&on_progress),
    )
    .await
    .expect("storyboard");
    assert!(scenes.len() > 20);
    assert!(
        *calls.lock().expect("lock") >= 2,
        "expected incremental progress callbacks per batch"
    );
}

// ---------------------------------------------------------------------------
// 3. JobRunner deadlock fix & fail-closed guards
// ---------------------------------------------------------------------------

#[tokio::test]
async fn job_runner_executes_claimed_running_job_when_allow_running_true() {
    let (_tmp, repo) = open_temp_repo();
    let (_pid, eid) = create_project_and_episode(&repo, "flow", "selected");
    let runner = JobRunner::new(repo.clone())
        .with_llm(Arc::new(MockLlm {
            response: "A long cold narrative draft written in Victor Kane's voice.".to_string(),
        }))
        .with_config_dir(repo_config_dir());
    let job = runner.enqueue(&eid, "rewrite").expect("enqueue");
    let job_id = job["id"].as_str().expect("id");

    // Simulate Scheduler claiming the job into 'running' status
    let claimed = repo
        .claim_job_by_id(job_id, "worker-1", 600)
        .expect("claim")
        .expect("claimed");
    assert_eq!(claimed["status"], "running");

    // With allow_running = false, runner returns job unchanged (old deadlock path).
    let skipped = runner.run(job_id, false).await.expect("skip");
    assert_eq!(skipped["status"], "running");

    // With allow_running = true, runner executes the claimed job to completion!
    let done = runner.run(job_id, true).await.expect("run");
    assert_eq!(done["status"], "completed");
    let ep = repo.get_episode(&eid).expect("get ep").expect("ep");
    assert_eq!(ep["status"], EpisodeStatus::AwaitingScriptReview.as_str());
}

#[tokio::test]
async fn mode_b_blocks_on_missing_specs_and_flow_blocks_on_missing_frames() {
    let (_tmp, repo) = open_temp_repo();
    // Mode B missing scene spec
    let (_pid_b, eid_b) = create_project_and_episode(&repo, "code", "audio_ready");
    repo.update_episode_storyboard(&eid_b, &json!([{ "number": 1, "narration": "Dark hall." }]))
        .expect("sb");
    let runner_b = JobRunner::new(repo.clone())
        .with_config_dir(repo_config_dir())
        .with_templates_dir(repo_templates_dir())
        .with_mode_b_renderer(Arc::new(MockRenderer));
    let jb = runner_b.enqueue(&eid_b, "video").expect("enqueue");
    let res_b = runner_b
        .run(jb["id"].as_str().expect("id"), false)
        .await
        .expect("run");
    assert_eq!(res_b["status"], "failed");
    assert_eq!(
        res_b["result"]["blocked_reason"],
        MODE_B_SPEC_BLOCKED_REASON
    );

    // Flow missing starting frame (media provider fails -> NEVER placeholder)
    let (_pid_a, eid_a) = create_project_and_episode(&repo, "flow", "audio_ready");
    repo.update_episode_storyboard(&eid_a, &json!([{ "number": 1, "narration": "Dark hall." }]))
        .expect("sb");
    let runner_a = JobRunner::new(repo)
        .with_config_dir(repo_config_dir())
        .with_media(Arc::new(MockMedia {
            fail_images: true,
            durations_seen: Arc::new(Mutex::new(Vec::new())),
        }));
    let ja = runner_a.enqueue(&eid_a, "video").expect("enqueue");
    let res_a = runner_a
        .run(ja["id"].as_str().expect("id"), false)
        .await
        .expect("run");
    assert_eq!(res_a["status"], "failed");
    assert_eq!(
        res_a["result"]["blocked_reason"],
        STARTING_FRAME_BLOCKED_REASON
    );
}

#[tokio::test]
async fn audio_fails_closed_without_provider_no_silence_fallback() {
    let (_tmp, repo) = open_temp_repo();
    let (_pid, eid) = create_project_and_episode(&repo, "flow", "assets_ready");
    repo.update_episode_storyboard(&eid, &json!([{ "number": 1, "narration": "Silent test." }]))
        .expect("sb");
    let runner = JobRunner::new(repo).with_config_dir(repo_config_dir());
    let job = runner.enqueue(&eid, "audio").expect("enqueue");
    // Ensure unset NIGHTMARE_AUDIO_MODE fails closed (unless user shell has one set)
    if std::env::var("NIGHTMARE_AUDIO_MODE")
        .unwrap_or_default()
        .is_empty()
    {
        let done = runner
            .run(job["id"].as_str().expect("id"), false)
            .await
            .expect("run");
        assert_eq!(done["status"], "failed");
    }
}

// ---------------------------------------------------------------------------
// 4. EpisodeProductionService end-to-end (quality gate runs before final review!)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn production_service_end_to_end_runs_quality_gate_and_exports_package() {
    let (tmp, repo) = open_temp_repo();
    let proj = repo
        .create_project("Nightmare", "Horror", "Victor Kane bible")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid");

    let durations_seen = Arc::new(Mutex::new(Vec::new()));
    let media = Arc::new(MockMedia {
        fail_images: false,
        durations_seen: Arc::clone(&durations_seen),
    });

    // Pre-create a dummy uploaded image so Flow assets stage advances immediately.
    let img_path = tmp.path().join("uploaded_scene1.png");
    fs::write(&img_path, b"PNG_BYTES").expect("write png");

    // Pre-seed episode at assets_approved? Better: run full flow from start()!
    let runner = JobRunner::new(repo.clone())
        .with_llm(Arc::new(MockLlm {
            response: "The screaming started before anyone opened the cellar door. Victor Kane stepped down carefully into the damp silence. Wait, was that breathing?".to_string(),
        }))
        .with_media(media)
        .with_audio(Arc::new(MockAudio))
        .with_config_dir(repo_config_dir())
        .with_templates_dir(repo_templates_dir())
        .with_outputs_root(tmp.path().join("outputs"));

    let service = EpisodeProductionService::new(repo.clone(), runner, None);
    let source = SourceStory {
        title: "The Cellar".to_string(),
        url: "https://reddit.com/r/nosleep/e2e-flow-test".to_string(),
        text: "Knocking came from below the floor.".to_string(),
    };

    // Start + rewrite + storyboard via auto_prepare
    let ep = service
        .auto_prepare(pid, &source, "flow")
        .await
        .expect("auto_prepare");
    let eid = ep["id"].as_str().expect("eid").to_string();
    assert_eq!(ep["status"], EpisodeStatus::AwaitingAssetReview.as_str());

    // Attach uploaded asset image to every storyboard scene so assets stage transitions to assets_ready
    let mut sb = ep["storyboard"].as_array().cloned().expect("sb array");
    for sc in &mut sb {
        sc.as_object_mut()
            .expect("obj")
            .insert("asset_path".to_string(), json!(img_path.to_string_lossy()));
    }
    repo.update_episode_storyboard(&eid, &Value::Array(sb))
        .expect("update sb");

    // Continue full pipeline with approve_all = true (real FFmpeg assembly on tiny test MP4)
    let finished = service.resume(&eid, true).await.expect("resume");
    assert_eq!(
        finished["status"],
        EpisodeStatus::FinalApproved.as_str()
    );
    let activities = repo.list_activity(&eid).expect("activity");
    assert!(
        activities.iter().any(|a| a["level"] == "quality_gate"),
        "quality_gate MUST execute before final review; got: {activities:?}"
    );
    // And verify all Flow clip durations were hard-clamped <= 10s
    for d in durations_seen.lock().expect("lock").iter().flatten() {
        assert!(*d <= 10, "video duration exceeded 10s cap: {d}");
    }
    let out_dir = tmp.path().join("outputs").join(&eid);
    assert!(out_dir.join("final_no_voiceover.mp4").is_file());
    assert!(out_dir.join("edit_decision_list.json").is_file());
    assert!(out_dir.join("edit_script.md").is_file());
    assert!(out_dir.join("episode_manifest.json").is_file());
    assert!(out_dir.join("image_prompts.csv").is_file());
    assert!(out_dir.join("storyboard.html").is_file());
}

#[tokio::test]
async fn mode_c_resumable_quota_block_and_full_pipeline_with_traces() {
    let (tmp, repo) = open_temp_repo();
    let proj = repo
        .create_project("Nightmare C", "Horror", "Victor Kane bible")
        .expect("proj");
    let pid = proj["id"].as_str().expect("pid").to_string();
    repo.upsert_character(
        &pid,
        "Victor Kane",
        "Slender sharp-featured man in dark wool overcoat",
        &json!({}),
        true,
        false,
        None,
    )
    .expect("char");

    // 1. First bridge hits quota on extract_beats -> resumable blocked_reason
    let mut quota_bridge_inner = MockBridge::ok_default();
    quota_bridge_inner.json_fn =
        Box::new(|_, _| Err(ProviderError::quota_exceeded("router_text", "429 quota")));
    let quota_bridge = Arc::new(GeminiBridge::new(
        Arc::new(MockBridge::ok_default()),
        Some(Arc::new(quota_bridge_inner)),
        Some(repo.clone()),
        "",
        &pid,
    ));

    let ep_blocked = EpisodeProductionService::new(
        repo.clone(),
        JobRunner::new(repo.clone())
            .with_config_dir(repo_config_dir())
            .with_templates_dir(repo_templates_dir())
            .with_outputs_root(tmp.path().join("outputs"))
            .with_mode_c_bridge(quota_bridge),
        None,
    )
    .produce(
        &pid,
        &SourceStory {
            title: "Cellar C".to_string(),
            url: "https://reddit.com/r/nosleep/mode-c-e2e".to_string(),
            text: "Knocking echoed beneath the cellar stairs.".to_string(),
        },
        true,
        "gemini",
    )
    .await
    .expect("mode c blocked resume");
    assert_eq!(ep_blocked["blocked_reason"], MODE_C_QUOTA_BLOCKED_REASON);
    let eid = ep_blocked["id"].as_str().expect("eid").to_string();

    // 2. Resume with healthy bridge + MockAudio + TinyMp4Renderer
    struct TinyMp4Renderer;
    impl ModeBRenderer for TinyMp4Renderer {
        fn render(
            &self,
            spec: &SceneSpec,
            _template_html: &str,
            output_path: &Path,
            _assets_root: &Path,
        ) -> PipelineResult<ModeBRenderResult> {
            assert!(spec.duration_seconds <= 10.0);
            MockMedia::write_tiny_mp4(output_path)?;
            Ok(ModeBRenderResult {
                output_path: output_path.to_path_buf(),
                composition_path: output_path.with_extension("html"),
                duration_seconds: spec.duration_seconds,
                fps: 24,
                warnings: Vec::new(),
                layers: Vec::new(),
                motion: MotionCapabilityReport {
                    independent_moving_layers: 2,
                    has_camera_move: true,
                    meets_minimum: true,
                    warnings: Vec::new(),
                    moving_layer_names: vec!["bg".into(), "char".into()],
                },
            })
        }
    }

    let ok_bridge2 = Arc::new(GeminiBridge::new(
        Arc::new(MockBridge::ok_default()),
        Some(Arc::new(MockBridge::ok_default())),
        Some(repo.clone()),
        &eid,
        &pid,
    ));
    let service = EpisodeProductionService::new(
        repo.clone(),
        JobRunner::new(repo.clone())
            .with_config_dir(repo_config_dir())
            .with_templates_dir(repo_templates_dir())
            .with_outputs_root(tmp.path().join("outputs"))
            .with_audio(Arc::new(MockAudio))
            .with_mode_b_renderer(Arc::new(TinyMp4Renderer))
            .with_mode_c_bridge(ok_bridge2),
        None,
    );

    let done = service
        .resume(&eid, true)
        .await
        .expect("mode c full resume");
    assert_eq!(
        done["status"],
        EpisodeStatus::FinalApproved.as_str(),
        "unexpected state: blocked_reason={}, jobs={:?}",
        done["blocked_reason"],
        repo.list_jobs(&eid).expect("jobs")
    );
    assert_eq!(done["blocked_reason"].as_str().unwrap_or(""), "");

    let traces = repo.list_llm_calls(&eid).expect("traces");
    assert!(!traces.is_empty(), "expected Mode C llm_call_traces");
    let activities = repo.list_activity(&eid).expect("activities");
    assert!(activities.iter().any(|a| a["level"] == "quality_gate"));
    let out_dir = tmp.path().join("outputs").join(&eid);
    assert!(out_dir.join("final_no_voiceover.mp4").is_file());
    assert!(out_dir.join("episode_manifest.json").is_file());
    assert!(out_dir.join("image_prompts.csv").is_file());
    assert!(out_dir.join("storyboard.html").is_file());
}

#[tokio::test]
async fn production_service_mode_b_reaches_awaiting_final_review_with_quality_gate_and_package() {
    let (tmp, repo) = open_temp_repo();
    let (_pid, eid) = create_project_and_episode(&repo, "code", "audio_ready");
    let sb = json!([
        {
            "number": 1,
            "narration": "The screaming started before the door opened!",
            "story_beat": "horror",
            "visual_description": "16:9 full-bleed dark cellar interior. Subject: slender man, matching reference image identity. Lighting: lantern. STYLE LOCK: 2.5D dark comic-book illustration.",
            "target_duration_seconds": 4.0
        }
    ]);
    repo.update_episode_storyboard(&eid, &sb).expect("sb");
    let bg_img = tmp.path().join("bg.png");
    let ch_img = tmp.path().join("ch.png");
    fs::write(&bg_img, b"PNG").expect("bg");
    fs::write(&ch_img, b"PNG").expect("ch");
    repo.upsert_spec(
        &eid,
        1,
        &json!({
            "scene_number": 1,
            "template": "comic_scene_v2.html",
            "duration_seconds": 4.0,
            "assets": { "background": bg_img.to_string_lossy(), "character": ch_img.to_string_lossy() }
        }),
        "comic_scene_v2.html",
    )
    .expect("spec");

    let runner = JobRunner::new(repo.clone())
        .with_config_dir(repo_config_dir())
        .with_templates_dir(repo_templates_dir())
        .with_outputs_root(tmp.path().join("outputs"))
        .with_mode_b_renderer(Arc::new(MockRenderer));
    let service = EpisodeProductionService::new(repo.clone(), runner, None);

    // Run video stage directly, then resume (simulating no real ffmpeg-readable video stream by
    // calling export_episode_package after quality gate verification)
    let j = service.runner.enqueue(&eid, "video").expect("enqueue");
    let done = service
        .runner
        .run(j["id"].as_str().expect("id"), false)
        .await
        .expect("run");
    assert_eq!(done["status"], "completed");
    let ep = repo.get_episode(&eid).expect("ep").expect("ep");
    assert_eq!(ep["status"], EpisodeStatus::VideoReady.as_str());

    // Remove dummy video_path so assemble skips ffprobe on synthetic test bytes while resume runs
    // quality_gate -> VideoReady -> AwaitingFinalReview -> export_episode_package end-to-end!
    let mut sb_no_vid = ep["storyboard"].as_array().cloned().expect("sb");
    sb_no_vid[0]
        .as_object_mut()
        .expect("obj")
        .remove("video_path");
    repo.update_episode_storyboard(&eid, &Value::Array(sb_no_vid))
        .expect("update sb");

    let final_ep = service.resume(&eid, true).await.expect("resume");
    assert_eq!(
        final_ep["status"],
        EpisodeStatus::FinalApproved.as_str()
    );

    let activities = repo.list_activity(&eid).expect("activities");
    assert!(activities.iter().any(|a| a["level"] == "quality_gate"));

    let out_dir = tmp.path().join("outputs").join(&eid);
    assert!(out_dir.join("episode_manifest.json").is_file());
    assert!(out_dir.join("image_prompts.csv").is_file());
    assert!(out_dir.join("storyboard.html").is_file());

    // Standalone export_episode_package preserves existing output_path if set
    let custom_video = out_dir.join("final_master.mp4");
    repo.update_episode(
        &eid,
        &json!({ "output_path": custom_video.to_string_lossy() }),
    )
    .expect("set output_path");
    export_episode_package(&repo, &eid, Some(&tmp.path().join("outputs"))).expect("export");
    let reloaded = repo.get_episode(&eid).expect("ep").expect("ep");
    assert_eq!(
        reloaded["output_path"],
        custom_video.to_string_lossy().as_ref()
    );
}

// ---------------------------------------------------------------------------
// 5. Scheduler + Worker
// ---------------------------------------------------------------------------

fn test_config() -> StudioConfig {
    let mut cfg = load_config(Some(&repo_config_dir())).expect("load config");
    cfg.resources.insert(
        "muse.video".to_string(),
        ResourceSpec {
            name: "muse.video".to_string(),
            concurrency: 1,
            reason: "shared muse2api".to_string(),
            cooldown_s: Some(0.0),
            batch_size: Some(2),
            shared_lease_with: vec![],
        },
    );
    cfg.resources.insert(
        "muse.image".to_string(),
        ResourceSpec {
            name: "muse.image".to_string(),
            concurrency: 1,
            reason: "shared muse2api".to_string(),
            cooldown_s: Some(0.0),
            batch_size: None,
            shared_lease_with: vec!["muse.video".to_string()],
        },
    );
    cfg.strategic.raw = json!({
        "budget_caps": { "credit": 10.0, "image_quota": 5.0 }
    });
    cfg
}

#[tokio::test]
async fn scheduler_shared_lease_fairness_kill_switch_budget_and_reclaim() {
    let (_tmp, repo) = open_temp_repo();
    let cfg = test_config();

    // 1. Union-find shared lease: muse.image + muse.video share one group of capacity 1
    let pool = ResourcePool::new(cfg.resources.clone());
    assert_eq!(pool.group_of("muse.image"), pool.group_of("muse.video"));
    assert_eq!(pool.capacity("muse.image"), 1);

    let sched = Scheduler::new(repo.clone(), cfg, None, None);
    assert!(sched.gate().acquire("muse.image", "w1", "j1"));
    assert!(!sched.gate().acquire("muse.video", "w2", "j2"));
    sched.gate().release("muse.image", "w1", "j1");
    assert!(sched.gate().acquire("muse.video", "w2", "j2"));
    sched.gate().release("muse.video", "w2", "j2");

    // 2. Kill switch halts tick when repo.get_kill_switch()["active"] == true
    let (_pid, ep1) = create_project_and_episode(&repo, "flow", "selected");
    let (_pid2, ep2) = create_project_and_episode(&repo, "flow", "selected");
    let ep1_row = repo.get_episode(&ep1).expect("ep1").expect("ep1");
    let _j1 = sched.plan(&ep1_row).expect("plan ep1");

    repo.set_kill_switch(true, "emergency halt")
        .expect("set kill");
    assert!(sched.is_killed(None));
    assert!(sched.tick("w1", "").is_none());
    repo.set_kill_switch(false, "").expect("clear kill");
    assert!(!sched.is_killed(None));

    // 3. Fairness yielding: DEFAULT_PRIORITY (100) -> YIELD_PRIORITY (50) after batch_size (2)
    let job_ep1 = repo
        .create_job(
            &ep1,
            "video",
            Some(DEFAULT_PRIORITY),
            Some("muse.video"),
            Some("k1"),
        )
        .expect("j_ep1");
    assert_eq!(sched.priority_for(&ep1, "muse.video"), DEFAULT_PRIORITY);
    assert!(!sched.report_units(&job_ep1, 1));
    assert!(sched.report_units(&job_ep1, 1));
    assert!(sched.yielded(&ep1, "muse.video"));
    assert_eq!(sched.priority_for(&ep1, "muse.video"), YIELD_PRIORITY);

    // 4. Multi-unit budget caps mark over-budget episode "blocked"
    let img_job = repo
        .create_job(
            &ep2,
            "starting_frames",
            Some(100),
            Some("muse.image"),
            Some("img"),
        )
        .expect("img job");
    let _ = sched.account(
        &img_job,
        0.0,
        Some(&json!({ "cost": { "image_quota": 3.0 } })),
    );
    assert_eq!(sched.episode_state(&ep2)["blocked"], json!(false));
    let _ = sched.account(&job_ep1, 0.0, Some(&json!({ "cost": { "credit": 12.0 } })));
    assert_eq!(sched.episode_state(&ep1)["blocked"], json!(true));
    let blocked_ep = repo.get_episode(&ep1).expect("get ep1").expect("ep1");
    assert_eq!(blocked_ep["status"], "blocked");
    // ep2 still under image_quota cap (3 <= 5) and unaffected by ep1 credit spend
    assert_eq!(sched.episode_state(&ep2)["blocked"], json!(false));

    // 5. Expired lease reclaim moves stuck running job back to queued
    let img_job_id = img_job["id"].as_str().expect("img id");
    repo.update_job(img_job_id, Some("completed"), Some(100), None, None)
        .expect("complete img job");
    let stale_job = repo
        .create_job(
            &ep2,
            "rewrite",
            Some(100),
            Some("code.render"),
            Some("stale"),
        )
        .expect("stale job");
    let stale_id = stale_job["id"].as_str().expect("stale id");
    let db_path = repo.database_path().expect("db path");
    let conn = Connection::open(db_path).expect("conn");
    conn.execute(
        "UPDATE jobs SET status = 'running', claimed_by = 'dead-worker', lease_until = '2020-01-01T00:00:00+00:00', attempts = 1 WHERE id = ?1",
        params![stale_id],
    )
    .expect("force expired lease");
    drop(conn);

    // Worker tick reclaims expired lease and executes claimed 'running' job via runner.run(job_id, true)!
    let runner = Arc::new(
        JobRunner::new(repo.clone())
            .with_llm(Arc::new(MockLlm {
                response: "Reclaimed job executed cleanly.".to_string(),
            }))
            .with_config_dir(repo_config_dir()),
    );
    let worker = Worker::new("worker-rs", repo.clone(), runner, sched);
    let ran = worker.run_once().await.expect("worker ran reclaimed job");
    assert_eq!(ran["id"], stale_id);
    assert_eq!(ran["status"], "completed");
}

// ---------------------------------------------------------------------------
// 6. Export CSV round-trip
// ---------------------------------------------------------------------------

#[test]
fn write_image_prompt_csv_round_trip() {
    let dir = TempDir::new().expect("temp");
    let csv_path = dir.path().join("nested").join("image_prompts.csv");
    let scenes = vec![
        json!({
            "number": 1,
            "narration": "He whispered, \"Don't look back.\"",
            "shot": "Close-up detail shot",
            "prompt": "Dark key on table, harsh shadow"
        }),
        json!({
            "number": 2,
            "narration": "Silence fell.",
            "shot": "Wide establishing shot",
            "prompt": "Empty hallway",
            "asset_status": "uploaded"
        }),
    ];
    write_image_prompt_csv(&csv_path, &scenes).expect("write csv");

    let mut rdr = csv::Reader::from_path(&csv_path).expect("read csv");
    let headers = rdr.headers().expect("headers").clone();
    assert_eq!(
        headers.iter().collect::<Vec<_>>(),
        vec![
            "scene_number",
            "narration",
            "shot",
            "image_prompt",
            "asset_status"
        ]
    );
    let rows: Vec<csv::StringRecord> = rdr.records().map(|r| r.expect("record")).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(&rows[0][0], "1");
    assert_eq!(&rows[0][1], "He whispered, \"Don't look back.\"");
    assert_eq!(&rows[0][4], "awaiting_upload");
    assert_eq!(&rows[1][0], "2");
    assert_eq!(&rows[1][4], "uploaded");
}

// ---------------------------------------------------------------------------
// 7. Stage-by-stage input/output quality gates & audio-first invariants
// ---------------------------------------------------------------------------

#[test]
fn stage_gate_mode_a_strips_no_person_strips_motion_speech_and_aligns_audio_target() {
    use studio_pipeline::stage_gate::{
        audit_and_prepare_video_inputs, audit_and_repair_assets, audit_and_repair_storyboard,
        load_stage_rule_set, persist_stage_audit,
    };

    let (_tmp, repo) = open_temp_repo();
    let out_dir = _tmp.path().join("ep-audit");
    let rules = load_stage_rule_set(Some(&repo_config_dir()));
    assert!(rules.is_some());

    // 1. Mode A strips "No person in frame."; Mode B leaves it untouched.
    let scenes = vec![json!({
        "number": 1,
        "narration": "A weary guard watches the X-ray belt in silence.",
        "visual_description": "weary guard by airport X-ray belt",
        "prompt": "16:9 full-bleed. No person in frame. Lighting: chiaroscuro. Color palette: charcoal. STYLE LOCK: 2.5D dark comic-book illustration.",
        "motion_prompt": "0-2s: Slow push-in on guard. Audio: low drone, whispered voiceover \"My name is Victor Kane.\" No text.",
        "audio_duration_seconds": 9.1,
        "target_duration_seconds": 6.0
    })];

    let (flow_sb, flow_report) =
        audit_and_repair_storyboard("ep-1", "j-1", "flow", &scenes, rules.as_ref());
    assert!(!flow_sb[0]["prompt"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .contains("no person in frame"));
    assert_eq!(flow_report.repairs_applied.len(), 1);
    assert!(flow_report.passed);

    let (mode_b_sb, mode_b_report) =
        audit_and_repair_storyboard("ep-1", "j-1", "code", &scenes, rules.as_ref());
    assert!(mode_b_sb[0]["prompt"]
        .as_str()
        .unwrap()
        .contains("No person in frame."));
    assert!(mode_b_report.repairs_applied.is_empty());

    // 2. Assets gate strips embedded speech/voiceover AND passive slow push-in independently.
    let (repaired_assets, assets_report) =
        audit_and_repair_assets("ep-1", "j-2", &flow_sb, rules.as_ref(), None);
    let mp = repaired_assets[0]["motion_prompt"].as_str().unwrap();
    assert!(!mp.to_lowercase().contains("whispered voiceover"));
    assert!(mp.to_lowercase().contains("no speech"));
    assert!(!mp.to_lowercase().contains("slow push-in"));
    assert!(mp
        .to_lowercase()
        .contains("dynamic tracking shot following the movement"));
    assert_eq!(assets_report.repairs_applied.len(), 2);
    assert_eq!(
        assets_report.repairs_applied[0].rule_id,
        "AUDIT-MOTION-001-no-embedded-speech"
    );
    assert_eq!(
        assets_report.repairs_applied[1].rule_id,
        "AUDIT-MOTION-002-static-zoom-only"
    );

    let (_pid, eid) = create_project_and_episode(&repo, "flow", "assets_ready");
    let mut persisted_report = assets_report;
    persisted_report.episode_id = eid.clone();
    persist_stage_audit(&repo, &out_dir, &persisted_report);
    let audit_file = out_dir.join("stage_audit.json");
    assert!(audit_file.is_file());
    let saved: Value = serde_json::from_str(&fs::read_to_string(&audit_file).unwrap()).unwrap();
    assert_eq!(saved["reports"][0]["stage"], json!("assets"));
    assert_eq!(
        saved["reports"][0]["repairs_applied"][0]["rule_id"],
        json!("AUDIT-MOTION-001-no-embedded-speech")
    );
    assert_eq!(
        saved["reports"][0]["repairs_applied"][1]["rule_id"],
        json!("AUDIT-MOTION-002-static-zoom-only")
    );

    // 3. Video input gate reconciles target_duration_seconds to natural audio duration (clamped 4..=10s).
    let (vid_scenes, vid_report) = audit_and_prepare_video_inputs("ep-1", "j-3", &repaired_assets);
    assert_eq!(vid_scenes[0]["target_duration_seconds"], json!(9.1));
    assert_eq!(vid_report.repairs_applied.len(), 1);
    assert_eq!(
        vid_report.repairs_applied[0].rule_id,
        "AUDIT-VIDEO-AUDIO-FIRST"
    );
}

#[test]
fn stage_gate_strips_rewrite_preamble_and_keeps_speech_and_action_independent() {
    use studio_pipeline::stage_gate::{
        audit_and_repair_assets, audit_rewrite_stage_with_repairs, load_stage_rule_set,
        strip_rewrite_preamble,
    };

    let raw = "Writing your ~2,500-word Victor Kane narrative now.\n\nMy name is Victor Kane, and the corridor stayed quiet.";
    let (clean, repair) = strip_rewrite_preamble(raw);
    assert!(clean.starts_with("My name is Victor Kane"));
    let repair = repair.expect("expected preamble repair");
    assert_eq!(repair.rule_id, "AUDIT-REWRITE-PREAMBLE");

    let report = audit_rewrite_stage_with_repairs(
        "ep-p",
        "j-p",
        "Source text here.",
        &clean,
        0,
        vec![repair],
    );
    assert_eq!(report.repairs_applied.len(), 1);
    assert_eq!(report.repairs_applied[0].rule_id, "AUDIT-REWRITE-PREAMBLE");

    let unchanged_src = "The door swung open into cold darkness.\n\nWe stepped inside.";
    let (unchanged, none_repair) = strip_rewrite_preamble(unchanged_src);
    assert_eq!(unchanged, unchanged_src);
    assert!(none_repair.is_none());

    let rules = load_stage_rule_set(Some(&repo_config_dir()));
    // Speech-only scene must NOT trigger AUDIT-MOTION-002.
    let speech_only = vec![json!({
        "number": 1,
        "motion_prompt": "0-4s: Handheld tracking shot follows Alex down the hall. Audio: whispered voiceover \"Stop.\""
    })];
    let (_, rep1) = audit_and_repair_assets("ep-1", "j-1", &speech_only, rules.as_ref(), None);
    assert_eq!(rep1.repairs_applied.len(), 1);
    assert_eq!(
        rep1.repairs_applied[0].rule_id,
        "AUDIT-MOTION-001-no-embedded-speech"
    );

    // Static-zoom-only scene must NOT trigger AUDIT-MOTION-001.
    let zoom_only = vec![json!({
        "number": 2,
        "motion_prompt": "0-4s: Slow zoom on the rusted door handle. Ambient sound only, no speech."
    })];
    let (fixed2, rep2) = audit_and_repair_assets("ep-1", "j-2", &zoom_only, rules.as_ref(), None);
    assert_eq!(rep2.repairs_applied.len(), 1);
    assert_eq!(
        rep2.repairs_applied[0].rule_id,
        "AUDIT-MOTION-002-static-zoom-only"
    );
    assert!(!fixed2[0]["motion_prompt"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .contains("slow zoom"));
}

#[test]
fn segment_script_sentences_merges_short_opening_stub_forward() {
    let segs = segment_script_sentences(
        "My name is Victor Kane. For five years I worked graveyard security at a small airport watching bags.",
        16,
    );
    assert!(segs[0].starts_with("My name is Victor Kane. For five years"));
}

struct RecordingMultishotMedia {
    single_calls: Arc<Mutex<Vec<PathBuf>>>,
    multi_calls: Arc<Mutex<Vec<(Vec<PathBuf>, String, u32)>>>,
}

#[async_trait]
impl MediaProvider for RecordingMultishotMedia {
    fn name(&self) -> &str {
        "muse2api"
    }

    async fn generate_image(&self, _prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(output_path, b"IMG").unwrap();
        Ok(output_path.to_path_buf())
    }

    async fn generate_video(
        &self,
        _image_path: &Path,
        _motion_prompt: &str,
        output_path: &Path,
        _duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        self.single_calls
            .lock()
            .unwrap()
            .push(output_path.to_path_buf());
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(output_path, b"SINGLE_SYNTH").unwrap();
        Ok(output_path.to_path_buf())
    }

    async fn generate_video_multishot(
        &self,
        image_paths: &[PathBuf],
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        self.multi_calls.lock().unwrap().push((
            image_paths.to_vec(),
            motion_prompt.to_string(),
            duration_s.unwrap_or(0),
        ));
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(output_path, b"MULTI_SYNTH").unwrap();
        Ok(output_path.to_path_buf())
    }

    fn multishot_max_duration_s(&self) -> u32 {
        30
    }

    fn multishot_max_images(&self) -> usize {
        10
    }

    fn multishot_uses_at_image_tags(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn mode_a_defaults_to_multishot_and_keeps_oneshot_option() {
    use studio_pipeline::VideoShotMode;

    // 1. Default MultiShot batches scenes 1..=3 into 1 call and skips pre-rendered scene 4.
    let (tmp1, repo1) = open_temp_repo();
    let (_pid1, eid1) = create_project_and_episode(&repo1, "flow", "audio_ready");
    let ep_dir1 = tmp1.path().join("outputs").join(&eid1);
    let frames_dir1 = ep_dir1.join("starting_frames");
    let clips_dir1 = ep_dir1.join("clips");
    fs::create_dir_all(&frames_dir1).unwrap();
    fs::create_dir_all(&clips_dir1).unwrap();
    let pre_clip4 = clips_dir1.join("scene-004.mp4");
    fs::write(&pre_clip4, b"EXISTING_4").unwrap();

    let mut sb1 = Vec::new();
    for n in 1..=4 {
        let fp = frames_dir1.join(format!("scene-{n:03}.png"));
        fs::write(&fp, b"PNG").unwrap();
        sb1.push(json!({
            "number": n,
            "narration": format!("Scene {n} narration line."),
            "visual_description": format!("Scene {n} character sprints past doorway."),
            "motion_prompt": format!("0-4s: Scene {n} tracking shot."),
            "motion_prompt_plan_version": 3,
            "audio_duration_seconds": 5.0,
            "target_duration_seconds": 5.0,
            "asset_path": fp.to_string_lossy(),
            "starting_frame_path": fp.to_string_lossy(),
        }));
    }
    repo1
        .update_episode_storyboard(&eid1, &Value::Array(sb1))
        .unwrap();

    let media1 = Arc::new(RecordingMultishotMedia {
        single_calls: Arc::new(Mutex::new(Vec::new())),
        multi_calls: Arc::new(Mutex::new(Vec::new())),
    });
    let runner1 = JobRunner::new(repo1.clone())
        .with_outputs_root(tmp1.path().join("outputs"))
        .with_config_dir(repo_config_dir())
        .with_media(media1.clone());
    let job1 = runner1.enqueue(&eid1, "video").unwrap();
    let done1 = runner1
        .run(job1["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(done1["status"], json!("completed"), "done1={done1}");
    assert_eq!(done1["result"]["shot_mode"], json!("multishot"));
    assert_eq!(done1["result"]["multishot_groups"], json!(1));
    assert!(media1.single_calls.lock().unwrap().is_empty());
    let mcalls = media1.multi_calls.lock().unwrap().clone();
    assert_eq!(mcalls.len(), 1);
    assert_eq!(mcalls[0].0.len(), 3);
    assert!(mcalls[0].1.contains("@Image1"));
    assert!(mcalls[0].1.contains("@Image3"));
    assert_eq!(mcalls[0].2, 15);
    assert!(clips_dir1.join("group-001-003.mp4").is_file());
    assert!(clips_dir1.join("scene-001.mp4").is_file());
    assert!(clips_dir1.join("scene-003.mp4").is_file());
    assert_eq!(fs::read(&pre_clip4).unwrap(), b"EXISTING_4");

    // 2. Explicit OneShot calls generate_video per scene.
    let (tmp2, repo2) = open_temp_repo();
    let (_pid2, eid2) = create_project_and_episode(&repo2, "flow", "audio_ready");
    let frames_dir2 = tmp2
        .path()
        .join("outputs")
        .join(&eid2)
        .join("starting_frames");
    fs::create_dir_all(&frames_dir2).unwrap();
    let mut sb2 = Vec::new();
    for n in 1..=3 {
        let fp = frames_dir2.join(format!("scene-{n:03}.png"));
        fs::write(&fp, b"PNG").unwrap();
        sb2.push(json!({
            "number": n,
            "narration": format!("Scene {n} narration line."),
            "visual_description": format!("Scene {n} character sprints past doorway."),
            "motion_prompt": format!("0-4s: Scene {n} tracking shot."),
            "motion_prompt_plan_version": 3,
            "audio_duration_seconds": 5.0,
            "target_duration_seconds": 5.0,
            "asset_path": fp.to_string_lossy(),
            "starting_frame_path": fp.to_string_lossy(),
        }));
    }
    repo2
        .update_episode_storyboard(&eid2, &Value::Array(sb2))
        .unwrap();
    let media2 = Arc::new(RecordingMultishotMedia {
        single_calls: Arc::new(Mutex::new(Vec::new())),
        multi_calls: Arc::new(Mutex::new(Vec::new())),
    });
    let runner2 = JobRunner::new(repo2.clone())
        .with_outputs_root(tmp2.path().join("outputs"))
        .with_config_dir(repo_config_dir())
        .with_media(media2.clone())
        .with_video_shot_mode(Some(VideoShotMode::OneShot));
    let job2 = runner2.enqueue(&eid2, "video").unwrap();
    let done2 = runner2
        .run(job2["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(done2["status"], json!("completed"), "done2={done2}");
    assert_eq!(done2["result"]["shot_mode"], json!("oneshot"));
    assert_eq!(media2.single_calls.lock().unwrap().len(), 3);
    assert!(media2.multi_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mode_c_video_uses_audio_duration_and_assemble_syncs_scene_voiceover() {
    let (tmp, repo) = open_temp_repo();
    let (pid, eid) = create_project_and_episode(&repo, "gemini", "audio_ready");
    let out_dir = tmp.path().join("outputs").join(&eid);
    let audio_dir = out_dir.join("audio");
    let clips_dir = out_dir.join("clips");
    fs::create_dir_all(&audio_dir).unwrap();
    fs::create_dir_all(&clips_dir).unwrap();

    // Generate a real 2.2s MP3 via FFmpeg so AudioDriven mux runs end-to-end.
    let audio_path = audio_dir.join("scene-001.mp3");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2.2",
            "-c:a",
            "libmp3lame",
            "-q:a",
            "6",
        ])
        .arg(&audio_path)
        .output()
        .expect("ffmpeg sine mp3");
    assert!(
        status.status.success(),
        "ffmpeg mp3 failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let bg_img = tmp.path().join("bg.png");
    let ch_img = tmp.path().join("ch.png");
    fs::write(&bg_img, b"PNG").unwrap();
    fs::write(&ch_img, b"PNG").unwrap();

    repo.update_episode_storyboard(
        &eid,
        &json!([{
            "number": 1,
            "narration": "The recorder clicked on by itself.",
            "story_beat": "horror",
            "visual_description": "16:9 dark hallway.",
            "target_duration_seconds": 6.0,
            "audio_duration_seconds": 2.2,
            "audio_path": audio_path.to_string_lossy(),
        }]),
    )
    .unwrap();
    repo.upsert_spec(
        &eid,
        1,
        &json!({
            "scene_number": 1,
            "template": "comic_scene_v2.html",
            "duration_seconds": 6.0,
            "assets": { "background": bg_img.to_string_lossy(), "character": ch_img.to_string_lossy() }
        }),
        "comic_scene_v2.html",
    )
    .unwrap();

    struct DurationRecordingRenderer {
        seen_durations: Arc<Mutex<Vec<f64>>>,
    }
    impl ModeBRenderer for DurationRecordingRenderer {
        fn render(
            &self,
            spec: &SceneSpec,
            _template_html: &str,
            output_path: &Path,
            _assets_root: &Path,
        ) -> PipelineResult<ModeBRenderResult> {
            self.seen_durations
                .lock()
                .unwrap()
                .push(spec.duration_seconds);
            if let Some(parent) = output_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            let st = std::process::Command::new("ffmpeg")
                .args([
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!(
                        "color=c=black:s=1280x720:d={:.2}:r=24",
                        spec.duration_seconds
                    ),
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                    "-an",
                ])
                .arg(output_path)
                .output()
                .expect("ffmpeg test clip");
            assert!(
                st.status.success(),
                "ffmpeg clip failed: {}",
                String::from_utf8_lossy(&st.stderr)
            );
            Ok(ModeBRenderResult {
                output_path: output_path.to_path_buf(),
                composition_path: output_path.with_extension("html"),
                duration_seconds: spec.duration_seconds,
                fps: 24,
                warnings: Vec::new(),
                layers: Vec::new(),
                motion: MotionCapabilityReport {
                    independent_moving_layers: 2,
                    has_camera_move: true,
                    meets_minimum: true,
                    warnings: Vec::new(),
                    moving_layer_names: vec!["bg".into(), "char".into()],
                },
            })
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let bridge = Arc::new(GeminiBridge::new(
        Arc::new(MockBridge::ok_default()),
        Some(Arc::new(MockBridge::ok_default())),
        Some(repo.clone()),
        &eid,
        &pid,
    ));
    let runner = JobRunner::new(repo.clone())
        .with_config_dir(repo_config_dir())
        .with_templates_dir(repo_templates_dir())
        .with_outputs_root(tmp.path().join("outputs"))
        .with_mode_b_renderer(Arc::new(DurationRecordingRenderer {
            seen_durations: seen.clone(),
        }))
        .with_mode_c_bridge(bridge);

    let vjob = runner.enqueue(&eid, "video").unwrap();
    let vdone = runner
        .run(vjob["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(vdone["status"], json!("completed"), "vdone={vdone}");
    let durations = seen.lock().unwrap().clone();
    assert_eq!(durations.len(), 1);
    assert!((durations[0] - 2.2).abs() < 1e-6, "durations={durations:?}");

    let ajob = runner.enqueue(&eid, "assemble").unwrap();
    let adone = runner
        .run(ajob["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(adone["status"], json!("completed"), "adone={adone}");
    let final_path = PathBuf::from(adone["result"]["final_video"].as_str().unwrap());
    assert_eq!(
        final_path.file_name().and_then(|n| n.to_str()),
        Some("final_master_with_voiceover.mp4")
    );
    assert!(final_path.is_file());
    assert!(fs::metadata(&final_path).unwrap().len() > 1000);
}

#[tokio::test]
async fn mode_c_storyboard_auto_saves_episode_cast_to_db_and_file() {
    let (tmp, repo) = open_temp_repo();
    let (pid, eid) = create_project_and_episode(&repo, "gemini", "script_approved");
    repo.update_episode(
        &eid,
        &json!({
            "script_final": "Victor Kane opened the cellar door. Beth Reid stepped back into the dark."
        }),
    )
    .unwrap();
    let bridge = Arc::new(GeminiBridge::new(
        Arc::new(MockBridge::ok_default()),
        Some(Arc::new(MockBridge::ok_default())),
        Some(repo.clone()),
        &eid,
        &pid,
    ));
    let runner = JobRunner::new(repo.clone())
        .with_config_dir(repo_config_dir())
        .with_templates_dir(repo_templates_dir())
        .with_outputs_root(tmp.path().join("outputs"))
        .with_mode_c_bridge(bridge);

    let job = runner.enqueue(&eid, "storyboard").unwrap();
    let done = runner
        .run(job["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(done["status"], json!("completed"), "done={done}");

    let db_cast = repo.get_episode_cast(&eid).unwrap();
    assert_eq!(db_cast.len(), 2);
    assert_eq!(db_cast[0]["name"], json!("Victor Kane"));
    assert_eq!(db_cast[1]["name"], json!("Beth Reid"));
    assert!(tmp
        .path()
        .join("outputs")
        .join(&eid)
        .join("episode_cast.json")
        .is_file());
}

#[test]
fn cluster_backgrounds_enforces_40_plus_backgrounds_for_219_scenes() {
    use std::collections::BTreeSet;
    use studio_pipeline::recommended_min_backgrounds;

    assert_eq!(recommended_min_backgrounds(10), 0);
    assert_eq!(recommended_min_backgrounds(19), 0);
    assert_eq!(recommended_min_backgrounds(219), 40);
    assert_eq!(recommended_min_backgrounds(220), 40);

    // Mirror c9ba90fe's 10 canonical environments across 219 scenes.
    let counts = [
        ("art gallery", 94usize),
        ("gallery office", 42),
        ("pine forest", 25),
        ("snowy forest clearing", 18),
        ("reception interior", 12),
        ("tenement apartment", 8),
        ("reception building", 8),
        ("snowy street", 5),
        ("black sedan", 5),
        ("childhood room", 2),
    ];
    let mut scenes = Vec::new();
    let mut num = 1i64;
    for (env, cnt) in counts {
        for _ in 0..cnt {
            scenes.push(json!({ "number": num, "environment": env }));
            num += 1;
        }
    }
    assert_eq!(scenes.len(), 219);

    let clusters = cluster_backgrounds(&scenes, 0);
    assert_eq!(clusters.len(), 40, "expected >=40 background clusters for 219 scenes");

    let mut labels = BTreeSet::new();
    let mut seen_scenes = BTreeSet::new();
    let mut max_size = 0usize;
    let mut gallery_hints = BTreeSet::new();
    for cl in &clusters {
        let label = cl["label"].as_str().unwrap().to_string();
        assert!(labels.insert(label.clone()), "duplicate label: {label}");
        let arr = cl["scene_numbers"].as_array().unwrap();
        max_size = max_size.max(arr.len());
        for v in arr {
            let n = v.as_i64().unwrap();
            assert!(seen_scenes.insert(n), "duplicate scene {n}");
        }
        if label.contains("art_gallery") {
            gallery_hints.insert(cl["hint"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(seen_scenes.len(), 219);
    assert!(max_size <= 8, "expected max cluster size <= 8, got {max_size}");
    assert!(
        gallery_hints.len() > 1,
        "expected split art gallery clusters to carry distinct angle hints: {gallery_hints:?}"
    );
}

#[tokio::test]
async fn plan_art_set_batches_40_backgrounds_and_blocks_duplicate_library_reuse() {
    use studio_core::asset_library::save_to_library;
    use studio_pipeline::{load_mode_c_prompts, plan_art_set_prompts_with_library};

    struct BatchingArtBridge {
        bg_calls: Arc<Mutex<Vec<usize>>>,
    }
    #[async_trait]
    impl StructuredLlmBridge for BatchingArtBridge {
        async fn generate_json(
            &self,
            _step: &str,
            prompt: &str,
            _system: &str,
            _schema: &Value,
        ) -> ProviderResult<Value> {
            let mut assets = Vec::new();
            let mut count = 0usize;
            for line in prompt.lines() {
                if let Some(lbl) = line.strip_prefix("- ") {
                    let lbl = lbl.trim();
                    if !lbl.is_empty() {
                        count += 1;
                        assets.push(json!({
                            "kind": "background",
                            "label": lbl,
                            "prompt": format!(
                                "STYLE LOCK: 2.5D dark comic-book illustration. No person in frame. Dark graphic-novel illustration of {lbl}, \
                                tightly inked linework, painterly cel shading, deep charcoal shadows, slate walls, muted amber track light, \
                                cinematic chiaroscuro, wide 16:9 composition, misty corridor light, damp floor reflections, weathered walls."
                            ),
                        }));
                    }
                }
            }
            self.bg_calls.lock().unwrap().push(count);
            Ok(json!({ "assets": assets }))
        }
        async fn generate_image(
            &self,
            _step: &str,
            _prompt: &str,
            _aspect_ratio: &str,
            _image_size: &str,
            _background: &str,
        ) -> ProviderResult<Vec<u8>> {
            Ok(vec![137, 80, 78, 71, 13, 10, 26, 10])
        }
    }

    let tmp = TempDir::new().unwrap();
    let lib_root = tmp.path().join("library");
    let sample_png = tmp.path().join("bg.png");
    fs::write(&sample_png, b"\x89PNG\r\n\x1a\nFAKE").unwrap();
    save_to_library(
        "proj-batch",
        "background",
        "art_gallery",
        &sample_png,
        "No person in frame. Old art gallery.",
        "old-ep",
        Some(&lib_root),
    )
    .unwrap();

    let bg_calls = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(BatchingArtBridge {
        bg_calls: bg_calls.clone(),
    });
    let bridge = GeminiBridge::new(provider.clone(), Some(provider), None, "ep-batch", "proj-batch");
    let prompts = load_mode_c_prompts(Some(&repo_config_dir().join("prompt/mode_c.yaml"))).unwrap();

    let mut backgrounds = Vec::new();
    for i in 1..=40 {
        let label = if i == 1 {
            "bg_01_art_gallery".to_string()
        } else {
            format!("bg_{i:02}_art_gallery_v{i}")
        };
        backgrounds.push(json!({
            "label": label,
            "hint": format!("art gallery — angle {i}"),
            "scene_numbers": [i],
        }));
    }

    let plan = plan_art_set_prompts_with_library(
        &bridge,
        &prompts,
        "Batch Test",
        &[],
        "proj-batch",
        "16:9",
        "1K",
        &backgrounds,
        None,
        &[],
        None,
        true,
        Some(&lib_root),
    )
    .await
    .unwrap();

    assert_eq!(plan.len(), 40);
    let calls = bg_calls.lock().unwrap().clone();
    assert!(
        calls.len() >= 4,
        "expected 40 backgrounds to be batched across >=4 LLM calls, got {calls:?}"
    );
    let reused_count = plan
        .iter()
        .filter(|e| e["reused"].as_bool() == Some(true))
        .count();
    assert!(
        reused_count <= 1,
        "expected split _v* variants never to duplicate a single library image, reused={reused_count}"
    );
}

#[test]
fn mode_c_render_clips_batches_only_uncached_scenes_and_preserves_order() {
    use studio_media::mode_b::BatchSceneInput;

    struct RecordingBatchRenderer {
        batch_calls: Arc<Mutex<Vec<Vec<u32>>>>,
    }
    impl ModeBRenderer for RecordingBatchRenderer {
        fn render(
            &self,
            _spec: &SceneSpec,
            _template_html: &str,
            _output_path: &Path,
            _assets_root: &Path,
        ) -> PipelineResult<ModeBRenderResult> {
            panic!("render_clips should call render_batch, not single render");
        }
        fn render_batch(
            &self,
            items: &[BatchSceneInput],
            _assets_root: &Path,
        ) -> PipelineResult<Vec<ModeBRenderResult>> {
            self.batch_calls
                .lock()
                .unwrap()
                .push(items.iter().map(|i| i.spec.scene_number).collect());
            Ok(items
                .iter()
                .map(|i| {
                    if let Some(p) = i.output_path.parent() {
                        fs::create_dir_all(p).unwrap();
                    }
                    fs::write(&i.output_path, b"mp4-stub").unwrap();
                    ModeBRenderResult {
                        output_path: i.output_path.clone(),
                        composition_path: i.output_path.with_extension("html"),
                        duration_seconds: i.spec.duration_seconds,
                        fps: 24,
                        warnings: Vec::new(),
                        layers: Vec::new(),
                        motion: MotionCapabilityReport {
                            independent_moving_layers: 2,
                            has_camera_move: true,
                            meets_minimum: true,
                            warnings: Vec::new(),
                            moving_layer_names: vec!["bg".into(), "char".into()],
                        },
                    }
                })
                .collect())
        }
    }

    let tmp = TempDir::new().unwrap();
    let out_dir = tmp.path().join("ep");
    let clips_dir = out_dir.join("clips");
    let assets_dir = out_dir.join("assets");
    fs::create_dir_all(&clips_dir).unwrap();
    fs::create_dir_all(&assets_dir).unwrap();
    // Pre-cache scene 2 so only scenes 1 and 3 go into render_batch.
    fs::write(clips_dir.join("scene-002.mp4"), b"cached-scene-2").unwrap();

    let scenes = vec![
        json!({"number": 1, "target_duration_seconds": 3.0}),
        json!({"number": 2, "target_duration_seconds": 4.0}),
        json!({"number": 3, "target_duration_seconds": 5.0}),
    ];
    let mut specs = BTreeMap::new();
    for n in 1..=3i64 {
        specs.insert(
            n,
            json!({
                "template": "comic_scene_v2.html",
                "spec": {
                    "scene_number": n,
                    "duration_seconds": (n + 2) as f64,
                    "assets": {"background": "bg.png", "character": "c.png"},
                }
            }),
        );
    }
    let batch_calls = Arc::new(Mutex::new(Vec::new()));
    let renderer = RecordingBatchRenderer {
        batch_calls: batch_calls.clone(),
    };
    let clips = studio_pipeline::mode_c_pipeline::render_clips(
        &scenes,
        &specs,
        &BTreeMap::new(),
        &out_dir,
        &assets_dir,
        &BTreeMap::new(),
        Some(&renderer),
    )
    .unwrap();

    let nums: Vec<i64> = clips
        .iter()
        .map(|c| c["scene_number"].as_i64().unwrap())
        .collect();
    assert_eq!(nums, vec![1, 2, 3]);
    assert_eq!(clips[1]["reused"].as_bool(), Some(true));
    assert_eq!(
        *batch_calls.lock().unwrap(),
        vec![vec![1u32, 3u32]],
        "expected only uncached scenes [1, 3] sent to render_batch"
    );
}

// Story TTS mode is provider-agnostic: any AudioProvider name must go through
// run_story_tts_audio when NIGHTMARE_TTS_MODE=story (regression: the old gate
// only allowed "voice_studio", so CeloAI silently fell back to per-scene TTS).
#[tokio::test]
async fn story_tts_mode_routes_any_provider_through_story_chunks() {
    let (tmp, repo) = open_temp_repo();
    let (_pid, eid) = create_project_and_episode(&repo, "flow", "assets_approved");
    let scenes: Vec<serde_json::Value> = (1..=3)
        .map(|n| {
            json!({
                "number": n,
                "narration": format!("Scene {n} narration words follow the dark hallway."),
            })
        })
        .collect();
    repo.update_episode_storyboard(&eid, &json!(scenes)).expect("sb");

    let runner = JobRunner::new(repo)
        .with_audio(Arc::new(MockAudio))
        .with_config_dir(repo_config_dir())
        .with_outputs_root(tmp.path().join("outputs"));
    let job = runner.enqueue(&eid, "audio").expect("enqueue");

    // SAFETY: test-local single-threaded tokio runtime; env is process-wide so
    // restore immediately after the run.
    unsafe { std::env::set_var("NIGHTMARE_TTS_MODE", "story") };
    let done = runner.run(job["id"].as_str().expect("id"), false).await.expect("run");
    unsafe { std::env::remove_var("NIGHTMARE_TTS_MODE") };

    assert_eq!(done["status"], "completed", "story job should succeed: {}", done);
    let out_dir = tmp.path().join("outputs").join(&eid);
    // Chunked render artifact must exist (chunk-001) — proof we took the
    // story path, not per-scene audio/scene-001.mp3 files.
    assert!(
        out_dir.join("audio_story").join("chunks").join("chunk-001.wav").is_file(),
        "chunk-001.wav missing — story path not taken"
    );
    assert!(
        out_dir.join("master_story_voiceover.wav").is_file(),
        "master story voiceover missing"
    );
    assert!(
        out_dir.join("story_alignment.json").is_file(),
        "alignment missing"
    );
}

struct ModelRecordingMedia {
    model: Option<String>,
    video_calls: Arc<Mutex<Vec<PathBuf>>>,
}

#[async_trait]
impl MediaProvider for ModelRecordingMedia {
    fn name(&self) -> &str {
        "muse2api"
    }

    fn video_model_name(&self) -> Option<&str> {
        self.model.as_deref()
    }

    async fn generate_image(&self, _prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(output_path, b"PNG").unwrap();
        Ok(output_path.to_path_buf())
    }

    async fn generate_video(
        &self,
        _image_path: &Path,
        _motion_prompt: &str,
        output_path: &Path,
        _duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        self.video_calls.lock().unwrap().push(output_path.to_path_buf());
        if let Some(p) = output_path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(output_path, b"SINGLE_SYNTH").unwrap();
        Ok(output_path.to_path_buf())
    }

    fn multishot_uses_at_image_tags(&self) -> bool {
        true
    }
}

fn seed_one_scene_for_video(tmp: &TempDir, repo: &StudioRepository, eid: &str) {
    let episode_dir = tmp.path().join("outputs").join(eid);
    let frames_dir = episode_dir.join("starting_frames");
    fs::create_dir_all(&frames_dir).unwrap();
    let frame = frames_dir.join("scene-001.png");
    fs::write(&frame, b"PNG").unwrap();
    repo.update_episode_storyboard(
        eid,
        &json!([{
            "number": 1,
            "narration": "Scene 1 narration line.",
            "visual_description": "A figure walks through a dark corridor.",
            "motion_prompt": "0-4s: slow push-in tracking shot.",
            "motion_prompt_plan_version": 3,
            "audio_duration_seconds": 5.0,
            "target_duration_seconds": 5.0,
            "asset_path": frame.to_string_lossy(),
            "starting_frame_path": frame.to_string_lossy(),
        }]),
    )
    .unwrap();
}

#[tokio::test]
async fn mode_a_rejects_muse_video_model_without_calling_provider() {
    let (tmp, repo) = open_temp_repo();
    let (pid, eid) = create_project_and_episode(&repo, "flow", "audio_ready");
    repo.update_strategy(
        &pid,
        &json!({ "mode_a_video_model": "muse-video-2.0" }),
        "test strategy",
        &json!({}),
        "orchestrator",
    )
    .unwrap();
    seed_one_scene_for_video(&tmp, &repo, &eid);

    let media = Arc::new(ModelRecordingMedia {
        model: Some("muse-video-2.0".to_string()),
        video_calls: Arc::new(Mutex::new(Vec::new())),
    });
    let runner = JobRunner::new(repo)
        .with_outputs_root(tmp.path().join("outputs"))
        .with_config_dir(repo_config_dir())
        .with_media(media.clone());
    let job = runner.enqueue(&eid, "video").unwrap();
    let done = runner.run(job["id"].as_str().unwrap(), false).await.unwrap();

    assert_eq!(done["status"], json!("failed"), "done={done}");
    let reason = done["result"]["blocked_reason"].as_str().unwrap_or("");
    assert!(
        reason.starts_with("mode_a_video_model_not_ai:"),
        "unexpected blocked_reason: {reason}"
    );
    assert!(reason.contains("muse-video-2.0"), "reason={reason}");
    assert!(media.video_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mode_a_flow_video_model_passes_guard_and_calls_provider() {
    let (tmp, repo) = open_temp_repo();
    let (_pid, eid) = create_project_and_episode(&repo, "flow", "audio_ready");
    seed_one_scene_for_video(&tmp, &repo, &eid);

    let media = Arc::new(ModelRecordingMedia {
        model: Some("flow-video".to_string()),
        video_calls: Arc::new(Mutex::new(Vec::new())),
    });
    let runner = JobRunner::new(repo)
        .with_outputs_root(tmp.path().join("outputs"))
        .with_config_dir(repo_config_dir())
        .with_media(media.clone());
    let job = runner.enqueue(&eid, "video").unwrap();
    let done = runner.run(job["id"].as_str().unwrap(), false).await.unwrap();

    assert_eq!(done["status"], json!("completed"), "done={done}");
    assert_eq!(media.video_calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn mode_a_video_continues_remaining_scenes_and_auto_recovers_transient_failure() {
    use std::collections::HashMap;
    use studio_pipeline::VideoShotMode;

    struct FlakySceneMedia {
        attempts: Arc<Mutex<HashMap<String, usize>>>,
    }
    #[async_trait]
    impl MediaProvider for FlakySceneMedia {
        fn name(&self) -> &str {
            "muse2api"
        }
        fn video_model_name(&self) -> Option<&str> {
            Some("flow-video")
        }
        async fn generate_image(
            &self,
            _prompt: &str,
            output_path: &Path,
        ) -> ProviderResult<PathBuf> {
            fs::write(output_path, b"PNG").unwrap();
            Ok(output_path.to_path_buf())
        }
        async fn generate_video(
            &self,
            _image_path: &Path,
            _motion_prompt: &str,
            output_path: &Path,
            _duration_s: Option<u32>,
        ) -> ProviderResult<PathBuf> {
            let fname = output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let count = {
                let mut map = self.attempts.lock().unwrap();
                let entry = map.entry(fname.clone()).or_insert(0);
                *entry += 1;
                *entry
            };
            // Scene 2 fails all 3 attempts in main pass, then succeeds on solo retry (#4).
            if fname == "scene-002.mp4" && count <= 3 {
                return Err(ProviderError::unavailable(
                    "muse2api",
                    "Something went wrong. Please try again.",
                ));
            }
            if let Some(parent) = output_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(output_path, b"MP4_OK").unwrap();
            Ok(output_path.to_path_buf())
        }
        fn multishot_uses_at_image_tags(&self) -> bool {
            false
        }
    }

    let (tmp, repo) = open_temp_repo();
    let (_pid, eid) = create_project_and_episode(&repo, "flow", "audio_ready");
    let episode_dir = tmp.path().join("outputs").join(&eid);
    let frames_dir = episode_dir.join("starting_frames");
    fs::create_dir_all(&frames_dir).unwrap();
    let mut scenes = Vec::new();
    for num in 1..=3 {
        let frame = frames_dir.join(format!("scene-{num:03}.png"));
        fs::write(&frame, b"PNG").unwrap();
        scenes.push(json!({
            "number": num,
            "narration": format!("Scene {num} narration."),
            "visual_description": format!("Scene {num} visual."),
            "motion_prompt": format!("0-4s: Scene {num} slow camera move."),
            "motion_prompt_plan_version": 3,
            "audio_duration_seconds": 4.0,
            "target_duration_seconds": 4.0,
            "asset_path": frame.to_string_lossy(),
            "starting_frame_path": frame.to_string_lossy(),
        }));
    }
    repo.update_episode_storyboard(&eid, &Value::Array(scenes))
        .unwrap();
    // Pre-existing open manual_tasks row on scene 1 must NOT block or skip automatic generation.
    repo.create_manual_task(&eid, 1, "main", "prior transient error", "img", "vid", &json!([]))
        .unwrap();
    assert_eq!(repo.open_manual_scene_numbers(&eid).unwrap(), vec![1]);

    let attempts = Arc::new(Mutex::new(HashMap::new()));
    let media = Arc::new(FlakySceneMedia {
        attempts: attempts.clone(),
    });
    let runner = JobRunner::new(repo.clone())
        .with_outputs_root(tmp.path().join("outputs"))
        .with_config_dir(repo_config_dir())
        .with_media(media)
        .with_video_shot_mode(Some(VideoShotMode::OneShot));
    let job = runner.enqueue(&eid, "video").unwrap();
    let done = runner.run(job["id"].as_str().unwrap(), false).await.unwrap();

    assert_eq!(done["status"], json!("completed"), "done={done}");
    for num in 1..=3 {
        let clip = episode_dir.join("clips").join(format!("scene-{num:03}.mp4"));
        assert!(clip.is_file() && fs::metadata(&clip).unwrap().len() > 0, "missing clip {clip:?}");
    }
    assert!(
        repo.open_manual_scene_numbers(&eid).unwrap().is_empty(),
        "scene 1 manual task should have been auto_resolved"
    );
    let recorded = attempts.lock().unwrap().clone();
    assert_eq!(recorded.get("scene-001.mp4").copied(), Some(1));
    assert_eq!(recorded.get("scene-002.mp4").copied(), Some(4));
    assert_eq!(recorded.get("scene-003.mp4").copied(), Some(1));
}
