use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value as JsonValue};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use studio_providers::audio::{
    configured_audio_provider, ensure_voicestudio_engine, parse_voicestudio_endpoint,
    AudioSettings, VoiceStudioAudioProvider,
};
use studio_providers::contracts::{AudioProvider, ProviderError, TtsRequest};
use studio_providers::sfx::{
    discover_sfx_catalog, generate_voicestudio_sfx, materialize_generated_sfx_cues,
    sfx_cache_filename,
};
use studio_providers::story_tts::{
    align_chunk_scenes_from_words, pack_story_chunks, render_story_chunk, sanitize_story_markup,
    strip_story_tags, transcribe_chunk_words, RenderStoryChunkOptions, StoryChunk,
    DEFAULT_ALLOWED_EMOTIONS,
};
use studio_providers::tts::{
    Chunker, PostProcessor, TtsCache, TtsService, VoiceRegistry, FINDING_DURATION_IMPLAUSIBLE,
    MIN_AUDIO_BYTES,
};
use tempfile::TempDir;
use tokio::net::TcpListener;

async fn spawn_server(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    format!("http://{addr}")
}

fn config_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config")
}

fn generate_test_mp3(path: &std::path::Path, silent: bool, duration_s: f64) -> Option<Vec<u8>> {
    let ffmpeg = which::which("ffmpeg").ok()?;
    let filter = if silent {
        "anullsrc=r=44100:cl=mono".to_string()
    } else {
        "sine=frequency=440:sample_rate=44100".to_string()
    };
    let status = Command::new(ffmpeg)
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            &filter,
            "-t",
            &format!("{duration_s:.2}"),
            "-c:a",
            "libmp3lame",
            "-b:a",
            "64k",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    std::fs::read(path).ok()
}

#[test]
fn chunker_splits_at_sentence_and_clause_edges_without_breaking_words() {
    let chunker = Chunker::new(8);
    let text = "One two three four. Five six seven eight nine ten, eleven twelve thirteen.";
    let chunks = chunker.split(text);
    assert!(chunks.len() >= 2);
    for c in &chunks {
        assert!(c.split_whitespace().count() <= 8, "chunk too long: {c}");
    }
    assert_eq!(chunks.join(" "), text);
}

#[test]
fn tts_cache_key_stability_and_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let cache = TtsCache::new(tmp.path().join("cache"), true);
    let k1 = cache.key("Hello.", "mrkane", "abcd1234abcd1234");
    let k2 = cache.key("Hello.", "mrkane", "abcd1234abcd1234");
    assert_eq!(k1, k2);
    assert!(cache.get(&k1, "mp3").is_none());

    let src = tmp.path().join("src.mp3");
    std::fs::write(&src, vec![0x42u8; (MIN_AUDIO_BYTES + 100) as usize]).unwrap();
    cache.store(&k1, &src, "mp3").unwrap();
    assert!(cache.get(&k1, "mp3").is_some());
}

#[tokio::test]
async fn tts_post_processor_and_service_fail_closed_on_silent_or_tiny_audio() {
    let tmp = TempDir::new().unwrap();
    let processor = PostProcessor::new(studio_providers::tts::DspChain::identity());

    // 1. Truncated file (< 1000 bytes) fails closed.
    let tiny = tmp.path().join("tiny.mp3");
    std::fs::write(&tiny, b"too small").unwrap();
    assert!(matches!(
        processor.verify(&tiny, 2),
        Err(ProviderError::BadOutput { .. })
    ));

    // 2. Real non-silent tone passes; silent anullsrc fails closed!
    let tone_path = tmp.path().join("tone.mp3");
    let silent_path = tmp.path().join("silent.mp3");
    let Some(tone_bytes) = generate_test_mp3(&tone_path, false, 1.2) else {
        eprintln!("skipping ffmpeg-dependent audio assertions (ffmpeg not installed)");
        return;
    };
    let silent_bytes = generate_test_mp3(&silent_path, true, 1.2).expect("silent fixture");

    let ok_probe = processor.verify(&tone_path, 3).unwrap();
    assert!(!ok_probe.silent());
    assert!(ok_probe.duration_s > 0.3);

    // Implausible duration warns (adds finding) but does not fail non-silent audio.
    let warn_probe = processor.verify(&tone_path, 40).unwrap();
    assert!(warn_probe
        .findings
        .contains(&FINDING_DURATION_IMPLAUSIBLE.to_string()));

    let silent_err = processor.verify(&silent_path, 3);
    assert!(matches!(silent_err, Err(ProviderError::BadOutput { .. })));

    // 3. End-to-end TtsService against mock axum server.
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_cl = mode.clone();
    let app = Router::new().route(
        "/v1/audio/speech",
        post(move || {
            let m = mode_cl.load(Ordering::SeqCst);
            let good = tone_bytes.clone();
            let bad = silent_bytes.clone();
            async move {
                if m == 0 {
                    (StatusCode::OK, good)
                } else {
                    (StatusCode::OK, bad)
                }
            }
        }),
    );
    let base = spawn_server(app).await;

    let mut reg = VoiceRegistry::from_dir(Some(&config_dir())).unwrap();
    let mut cfg = reg.config.clone();
    cfg.tts["adapters"]["voicestudio_local"]["base_url"] = json!(base);
    cfg.tts["voices"]["mrkane"]["dsp"] = json!("none");
    // Point the default voice at the local test server adapter regardless of
    // the cloud provider declared in config/tts.yaml.
    cfg.tts["voices"]["mrkane"]["adapter"] = json!("voicestudio_local");
    reg = VoiceRegistry::from_config(cfg).unwrap();

    let service =
        TtsService::new(reg).with_cache(TtsCache::new(tmp.path().join("tts_cache"), true));
    let out_ok = tmp.path().join("scene-001.mp3");
    let req_ok = TtsRequest::new("Hello from darkness.", "mrkane", out_ok.clone());
    service.synthesize(&req_ok).await.unwrap();
    assert!(out_ok.is_file());

    // Silent server output MUST fail and leave NO artifact behind.
    mode.store(1, Ordering::SeqCst);
    let out_bad = tmp.path().join("scene-002.mp3");
    let req_bad = TtsRequest::new("A totally different sentence.", "mrkane", out_bad.clone());
    assert!(matches!(
        service.synthesize(&req_bad).await,
        Err(ProviderError::BadOutput { .. })
    ));
    assert!(!out_bad.exists(), "silent output must be cleaned up");
}

#[tokio::test]
async fn audio_fail_closed_and_voicestudio_pin_profiles_and_engine_gating() {
    std::env::remove_var("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA");
    assert!(matches!(
        configured_audio_provider(Some(&AudioSettings::default()), Some(&config_dir())),
        Err(ProviderError::Config { .. })
    ));
    for forbidden in ["deterministic", "mock", "silence", "pink_noise"] {
        let s = AudioSettings {
            audio_mode: forbidden.to_string(),
            ..AudioSettings::default()
        };
        assert!(matches!(
            configured_audio_provider(Some(&s), Some(&config_dir())),
            Err(ProviderError::Config { .. })
        ));
    }

    let (base_clean, hdrs) = parse_voicestudio_endpoint("http://192.168.1.74:3901/?pin=914051");
    assert_eq!(base_clean, "http://192.168.1.74:3901");
    assert_eq!(
        hdrs.get("X-OmniVoice-Pin").map(String::as_str),
        Some("914051")
    );

    let seen_pin = Arc::new(Mutex::new(String::new()));
    let seen_bodies = Arc::new(Mutex::new(Vec::<JsonValue>::new()));
    let profile_hits = Arc::new(AtomicUsize::new(0));

    let pin_cl = seen_pin.clone();
    let bodies_cl = seen_bodies.clone();
    let hits_cl = profile_hits.clone();
    let app = Router::new()
        .route(
            "/health",
            get(|| async { Json(json!({"engine": "cosyvoice"})) }),
        )
        .route(
            "/profiles",
            get(move |headers: HeaderMap| {
                hits_cl.fetch_add(1, Ordering::SeqCst);
                *pin_cl.lock().unwrap() = headers
                    .get("x-omnivoice-pin")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                async { Json(json!([{"name": "mrkane", "id": "ab36bbf3"}])) }
            }),
        )
        .route(
            "/v1/audio/speech",
            post(move |Json(body): Json<JsonValue>| {
                bodies_cl.lock().unwrap().push(body);
                async { (StatusCode::OK, b"FAKE_MP3_DATA_FOR_UNIT_TEST".to_vec()) }
            }),
        );
    let base = spawn_server(app).await;
    let url_with_pin = format!("{base}/?pin=914051");

    let eng = ensure_voicestudio_engine(&url_with_pin, "cosyvoice", 5.0)
        .await
        .unwrap();
    assert_eq!(eng["already_active"], json!(true));

    let tmp = TempDir::new().unwrap();
    let omni = VoiceStudioAudioProvider::new(AudioSettings {
        audio_mode: "voice_studio".to_string(),
        voice_studio_url: url_with_pin.clone(),
        default_model: "omnivoice".to_string(),
        ..AudioSettings::default()
    });
    omni.generate_speech(
        "Test one.",
        &tmp.path().join("o.mp3"),
        Some("mrkane"),
        Some(0.88),
    )
    .await
    .unwrap();
    // Second call uses cached profile id.
    omni.generate_speech(
        "Test two.",
        &tmp.path().join("o2.mp3"),
        Some("mrkane"),
        Some(0.88),
    )
    .await
    .unwrap();
    assert_eq!(*seen_pin.lock().unwrap(), "914051");
    assert_eq!(profile_hits.load(Ordering::SeqCst), 1);

    let cosy = VoiceStudioAudioProvider::new(AudioSettings {
        audio_mode: "voice_studio".to_string(),
        voice_studio_url: url_with_pin,
        default_model: "cosyvoice".to_string(),
        ..AudioSettings::default()
    });
    cosy.generate_speech_with_instruct(
        "Whisper now.",
        &tmp.path().join("c.mp3"),
        Some("ab36bbf3"),
        Some(0.86),
        Some("whispered dread"),
    )
    .await
    .unwrap();

    let bodies = seen_bodies.lock().unwrap().clone();
    assert_eq!(bodies[0]["voice"], json!("ab36bbf3"));
    assert_eq!(
        bodies[0]["model"],
        json!("cosyvoice"),
        "auto-detected active cosyvoice engine must override omnivoice config"
    );
    assert!(
        bodies[0].get("num_step").is_none(),
        "auto-detected cosyvoice MUST omit num_step"
    );
    assert!(
        bodies[0].get("guidance_scale").is_none(),
        "auto-detected cosyvoice MUST omit guidance_scale"
    );
    assert!(
        bodies[2].get("num_step").is_none(),
        "cosyvoice MUST omit num_step"
    );
    assert!(
        bodies[2].get("guidance_scale").is_none(),
        "cosyvoice MUST omit guidance_scale"
    );
    assert_eq!(bodies[2]["instruct"], json!("whispered dread"));

    // Verify explicit omnivoice payload preserves num_step=32 & guidance_scale=2.0.
    let omni_payload = omni.build_payload("Test omni.", "ab36bbf3", 0.88, None);
    assert_eq!(omni_payload["model"], json!("omnivoice"));
    assert_eq!(omni_payload["num_step"], json!(32));
    assert_eq!(omni_payload["guidance_scale"], json!(2.0));
}

#[tokio::test]
async fn story_tts_markup_packing_fallback_render_transcribe_and_align() {
    let raw = "[voice:Narrator] [emotion:dread] [bogus] The [slow]door opened [fast]slowly.";
    let cleaned = sanitize_story_markup(
        raw,
        "The door opened slowly.",
        "Narrator",
        "uneasy",
        &DEFAULT_ALLOWED_EMOTIONS,
    );
    assert!(!cleaned.contains("[bogus]"));
    assert!(!cleaned.contains("[slow]"));
    assert!(!cleaned.contains("[fast]"));
    assert_eq!(strip_story_tags(&cleaned), "The door opened slowly.");

    let scenes = vec![
        json!({"scene_number": 1, "emotion": "calm", "narration": "First sentence here.", "markup": "[voice:Narrator] [emotion:calm] First sentence here."}),
        json!({"scene_number": 2, "emotion": "dread", "narration": "Second sentence here.", "markup": "[voice:Narrator] [emotion:dread] Second sentence here."}),
    ];
    let chunks = pack_story_chunks(&scenes, "Nightmare", 1000);
    assert_eq!(chunks.len(), 1);
    assert!(chunks[0].text.len() <= 1000);

    let spans = align_chunk_scenes_from_words(
        &scenes,
        &[
            json!({"word": "First", "start": 0.0, "end": 0.4}),
            json!({"word": "sentence", "start": 0.4, "end": 0.8}),
            json!({"word": "here", "start": 0.8, "end": 1.2}),
            json!({"word": "Second", "start": 1.5, "end": 1.9}),
            json!({"word": "sentence", "start": 1.9, "end": 2.3}),
            json!({"word": "here", "start": 2.3, "end": 2.8}),
        ],
        3.0,
    );
    assert_eq!(spans.len(), 2);
    assert!(spans[0].end_s <= spans[1].start_s + 0.001);
    assert!((spans[1].end_s - 3.0).abs() < 0.01);

    // Progressive fallback on /audiobook/preview 500 -> simplified markup 200 -> GET /audio/...
    let preview_calls = Arc::new(AtomicUsize::new(0));
    let pc = preview_calls.clone();
    let app = Router::new()
        .route(
            "/audiobook/preview",
            post(move |Json(body): Json<JsonValue>| {
                let n = pc.fetch_add(1, Ordering::SeqCst);
                let txt = body
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                async move {
                    if n == 0 && txt.contains("[slow]") {
                        (StatusCode::INTERNAL_SERVER_ERROR, "span error").into_response()
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"output": "out/chunk.wav", "duration_s": 2.5})),
                        )
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/audio/out/chunk.wav",
            get(|| async { (StatusCode::OK, vec![0x55u8; 2048]) }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(|| async {
                Json(json!({"words": [{"word": "Hello", "start": 0.0, "end": 0.5}]}))
            }),
        );
    let base = spawn_server(app).await;

    let tmp = TempDir::new().unwrap();
    let wav_out = tmp.path().join("chunk-001.wav");
    let chunk = StoryChunk {
        index: 1,
        scene_numbers: vec![1],
        text: "# Title - Part 1\n\n[voice:Narrator] [slow]Hello world.[/slow]".to_string(),
        scenes: vec![],
    };
    let opts = RenderStoryChunkOptions::new(&base, "ab36bbf3", wav_out.clone());
    let rendered = render_story_chunk(&chunk, &opts).await.unwrap();
    assert_eq!(rendered.duration_s, 2.5);
    assert!(preview_calls.load(Ordering::SeqCst) >= 2);

    let words = transcribe_chunk_words(&wav_out, &base, &BTreeMap::new(), 10.0).await;
    assert_eq!(words.len(), 1);
    assert_eq!(words[0]["word"], json!("Hello"));
}

#[tokio::test]
async fn sfx_catalog_discovery_generation_fallback_and_materialize() {
    let tmp = TempDir::new().unwrap();
    let sfx_root = tmp.path().join("sfx");
    std::fs::create_dir_all(sfx_root.join("doors")).unwrap();
    std::fs::write(sfx_root.join("doors/Creak.wav"), vec![1u8; 100]).unwrap();
    std::fs::write(sfx_root.join("Creak.mp3"), vec![1u8; 100]).unwrap();

    let catalog = discover_sfx_catalog(&sfx_root);
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog[0].id, "creak");
    assert_eq!(catalog[1].id, "creak_2");

    let (id1, file1) = sfx_cache_filename("heavy iron door slam", 3.0);
    let (id2, file2) = sfx_cache_filename("  HEAVY   iron door slam ", 3.0);
    assert_eq!(id1, id2);
    assert_eq!(file1, file2);

    let b64_audio = base64::engine::general_purpose::STANDARD.encode(vec![0x33u8; 1500]);
    let app = Router::new()
        .route(
            "/api/sfx/status",
            get(|| async { Json(json!({"available": true})) }),
        )
        .route(
            "/elevenlabs/v1/sound-generation",
            post(|| async { StatusCode::NOT_FOUND }),
        )
        .route(
            "/api/sfx/generate",
            post(move || {
                let data = b64_audio.clone();
                async move { Json(json!({"audio_base64": data})) }
            }),
        );
    let base = spawn_server(app).await;

    let gen_dir = sfx_root.join("generated");
    let (gen_id, gen_path) =
        generate_voicestudio_sfx("distant wolf howl", 3.5, &gen_dir, &base, None, 10.0)
            .await
            .unwrap();
    assert!(gen_path.is_file());
    assert!(gen_id.starts_with("gen_"));

    let cues = vec![
        json!({"scene_number": 1, "sfx_id": "creak"}),
        json!({"scene_number": 2, "sfx_id": "generate", "generate_prompt": "distant wolf howl", "max_duration_s": 3.5}),
    ];
    let (resolved, expanded) =
        materialize_generated_sfx_cues(&cues, &catalog, &gen_dir, &base).await;
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[1]["sfx_id"], json!(gen_id));
    assert_eq!(expanded.len(), 3);

    // Offline SFX endpoint safely drops only unmaterialized generate cues.
    let (res_off, _) =
        materialize_generated_sfx_cues(&cues, &catalog, &gen_dir, "http://127.0.0.1:9").await;
    assert_eq!(res_off.len(), 1);
    assert_eq!(res_off[0]["sfx_id"], json!("creak"));
}

#[allow(dead_code)]
fn _keep_imports_used(_: State<()>, _: impl IntoResponse) {}

// Voice params containing ${VAR} / ${VAR:-default} must be expanded at parse
// time so adapters receive real values (CeloAI voice ID regression).
#[test]
fn voice_params_expand_env_placeholders() {
    unsafe { std::env::set_var("NIGHTMARE_TEST_TTS_VOICE_ID", "52384e38-abc-123") };
    let mut reg = VoiceRegistry::from_dir(Some(&config_dir())).unwrap();
    reg.config.tts["voices"]["mrkane"]["params"]["voice"] =
        json!("${NIGHTMARE_TEST_TTS_VOICE_ID}");
    reg.config.tts["voices"]["mrkane"]["params"]["model"] =
        json!("${NIGHTMARE_TEST_TTS_MISSING_VAR:-speech-2.8-hd}");
    reg.config.tts["voices"]["mrkane"]["params"]["provider"] =
        json!("${NIGHTMARE_TEST_TTS_EMPTY:-}");
    reg = VoiceRegistry::from_config(reg.config).unwrap();
    let voice = reg.voice("mrkane").unwrap();
    assert_eq!(voice.params["voice"], json!("52384e38-abc-123"));
    assert_eq!(voice.params["model"], json!("speech-2.8-hd"));
    assert_eq!(voice.params["provider"], json!(""));
}
