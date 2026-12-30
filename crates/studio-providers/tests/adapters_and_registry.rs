use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value as JsonValue};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use studio_providers::adapters::base::{
    build_auth_headers, classify_http_status, join_url, render_template, resolve_json_pointer,
};
use studio_providers::adapters::gemini::{
    GeminiAdapter, GeminiImageOptions, DEFAULT_GEMINI_IMAGE_SIZE, INTERACTIONS_API_REVISION,
};
use studio_providers::adapters::http_json::HttpJsonAdapter;
use studio_providers::adapters::openai_compatible::OpenAICompatibleAdapter;
use studio_providers::adapters::router_text::{
    parse_router_json_object, sanitize_json_control_chars, RouterTextAdapter,
};
use studio_providers::adapters::CommandAdapter;
use studio_providers::contracts::{ProviderAdapter, ProviderError};
use studio_providers::health::{
    cooldown_seconds_for, is_quota_error, is_throttle_error, probe, CircuitBreaker,
};
use studio_providers::registry::ProviderRegistry;
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test]
async fn http_get_sends_descriptive_user_agent() {
    let app = Router::new().route("/", get(|headers: HeaderMap| async move {
        assert_eq!(headers.get("user-agent").and_then(|v| v.to_str().ok()), Some("NightmareStudio/1.0"));
        "ok"
    }));
    let base = spawn_server(app).await;
    assert_eq!(studio_providers::adapters::base::http_get(&base, &BTreeMap::new(), 5.0, "test").await.unwrap(), b"ok");
}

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

#[test]
fn base_helpers_templates_pointers_auth_and_error_classification() {
    let mut ctx = BTreeMap::new();
    ctx.insert("voice".to_string(), json!("mrkane"));
    ctx.insert("text".to_string(), json!("hello world"));
    let tmpl = json!({"voice": "{voice}", "nested": ["{text}", 42]});
    assert_eq!(
        render_template(&tmpl, &ctx),
        json!({"voice": "mrkane", "nested": ["hello world", 42]})
    );

    assert_eq!(join_url("http://host/", "/v1/x"), "http://host/v1/x");
    assert_eq!(join_url("http://host", "v1/x"), "http://host/v1/x");

    let doc = json!({"data": {"items": [{"audio": "abc"}]}});
    assert_eq!(
        resolve_json_pointer(&doc, "$.data.items[0].audio").unwrap(),
        &json!("abc")
    );
    assert!(resolve_json_pointer(&doc, "data.items").is_err());
    assert!(resolve_json_pointer(&doc, "$.data.missing").is_err());

    assert!(build_auth_headers(&json!("none")).unwrap().is_empty());
    let bearer = build_auth_headers(&json!({"type": "bearer", "token": "tok"})).unwrap();
    assert_eq!(
        bearer.get("Authorization").map(String::as_str),
        Some("Bearer tok")
    );
    let hdr =
        build_auth_headers(&json!({"type": "header", "name": "x-goog-api-key", "value": "k"}))
            .unwrap();
    assert_eq!(hdr.get("x-goog-api-key").map(String::as_str), Some("k"));
    assert!(build_auth_headers(&json!("bogus")).is_err());

    let e429 = classify_http_status(
        429,
        "slow down",
        "p",
        "https://u:p@api.test/x?key=SECRET123",
    );
    assert!(matches!(e429, ProviderError::Throttled { .. }));
    assert!(!e429.to_string().contains("SECRET123"));
    assert!(!e429.to_string().contains("u:p@"));

    assert!(matches!(
        classify_http_status(402, "", "p", "u"),
        ProviderError::QuotaExceeded { .. }
    ));
    assert!(matches!(
        classify_http_status(403, "", "p", "u"),
        ProviderError::QuotaExceeded { .. }
    ));
    assert!(matches!(
        classify_http_status(400, "", "p", "u"),
        ProviderError::InvalidInput { .. }
    ));
    assert!(matches!(
        classify_http_status(404, "", "p", "u"),
        ProviderError::InvalidInput { .. }
    ));
    assert!(matches!(
        classify_http_status(503, "", "p", "u"),
        ProviderError::Unavailable { .. }
    ));
}

#[tokio::test]
async fn health_probe_and_circuit_breaker_work() {
    let app = Router::new().route("/health", get(|| async { (StatusCode::OK, "ok") }));
    let base = spawn_server(app).await;
    let res = probe(&base, "/health", 200, 3.0).await;
    assert!(res.ok);
    assert_eq!(res.status, 200);

    let bad = probe(&base, "/missing", 200, 3.0).await;
    assert!(!bad.ok);
    assert_eq!(bad.status, 404);

    assert!(is_throttle_error(
        "PUBLIC_ERROR_UNUSUAL_ACTIVITY_TOO_MUCH_TRAFFIC"
    ));
    assert!(is_quota_error("RESOURCE_EXHAUSTED: daily_quota"));

    let now = Arc::new(Mutex::new(1000.0_f64));
    let clock_ref = now.clone();
    let breaker = CircuitBreaker::with_clock(60.0, 2, move || *clock_ref.lock().unwrap());
    breaker.record_failure("flowkit", "err1", None);
    assert!(!breaker.is_blocked("flowkit"));
    breaker.record_failure("flowkit", "err2", None);
    assert!(breaker.is_blocked("flowkit"));
    assert_eq!(breaker.remaining("flowkit"), 60.0);
    *now.lock().unwrap() = 1061.0;
    assert!(!breaker.is_blocked("flowkit"));
    breaker.record_success("flowkit");
    assert_eq!(breaker.state("flowkit").consecutive_failures, 0);

    let reg = ProviderRegistry::from_dir(Some(&config_dir())).unwrap();
    let muse = reg.provider("muse2api").unwrap();
    assert_eq!(
        cooldown_seconds_for(muse, "429 unusual_activity", 10.0),
        1800.0
    );
}

#[tokio::test]
async fn http_json_adapter_sync_base64_and_async_poll_and_credential_isolation() {
    let polls = Arc::new(AtomicUsize::new(0));
    let captured_foreign_auth = Arc::new(Mutex::new(Option::<String>::None));

    let foreign_auth = captured_foreign_auth.clone();
    let foreign_app = Router::new().route(
        "/asset.bin",
        get(move |headers: HeaderMap| {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            *foreign_auth.lock().unwrap() = auth;
            async { (StatusCode::OK, b"FOREIGN_BYTES".to_vec()) }
        }),
    );
    let foreign_base = spawn_server(foreign_app).await;
    let foreign_url = format!("{foreign_base}/asset.bin");

    let polls_cl = polls.clone();
    let b64 = base64::engine::general_purpose::STANDARD.encode(b"AUDIO_PAYLOAD");
    let b64_cl = b64.clone();
    let app = Router::new()
        .route(
            "/sync-b64",
            post(move || {
                let v = b64_cl.clone();
                async move { Json(json!({"data": {"audio": v}})) }
            }),
        )
        .route(
            "/sync-url",
            post(move || {
                let u = foreign_url.clone();
                async move { Json(json!({"data": {"url": u}})) }
            }),
        )
        .route(
            "/submit",
            post(|| async { Json(json!({"job_id": "job-42"})) }),
        )
        .route(
            "/jobs/job-42",
            get(move || {
                let n = polls_cl.fetch_add(1, Ordering::SeqCst);
                let payload = b64.clone();
                async move {
                    if n == 0 {
                        Json(json!({"status": "pending"}))
                    } else {
                        Json(json!({"status": "done", "audio": payload}))
                    }
                }
            }),
        );
    let base = spawn_server(app).await;

    let mut b64_adapter = HttpJsonAdapter::new("test_b64");
    b64_adapter.base_url = base.clone();
    b64_adapter.path = "/sync-b64".to_string();
    b64_adapter.response =
        json!({"mode": "json_pointer", "audio": "$.data.audio", "encoding": "base64"});
    assert_eq!(
        b64_adapter.fetch(&BTreeMap::new()).await.unwrap(),
        b"AUDIO_PAYLOAD"
    );

    let mut url_adapter = HttpJsonAdapter::new("test_url");
    url_adapter.base_url = base.clone();
    url_adapter.path = "/sync-url".to_string();
    url_adapter.auth = json!({"type": "bearer", "token": "TOP_SECRET"});
    url_adapter.response =
        json!({"mode": "json_pointer", "audio": "$.data.url", "encoding": "url"});
    assert_eq!(
        url_adapter.fetch(&BTreeMap::new()).await.unwrap(),
        b"FOREIGN_BYTES"
    );
    assert_eq!(
        *captured_foreign_auth.lock().unwrap(),
        None,
        "credentials must NOT leak to foreign host"
    );

    let mut async_adapter = HttpJsonAdapter::new("test_async");
    async_adapter.base_url = base;
    async_adapter.async_block = json!({
        "submit": {"path": "/submit", "response_id": "$.job_id"},
        "poll": {"path": "/jobs/{job_id}", "interval_s": 0.05, "timeout_s": 5.0, "done_when": "$.status == \"done\"", "audio": "$.audio", "encoding": "base64"},
    });
    assert_eq!(
        async_adapter.fetch(&BTreeMap::new()).await.unwrap(),
        b"AUDIO_PAYLOAD"
    );
    assert!(polls.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn openai_compatible_adapter_coerces_numbers_and_rejects_empty() {
    let seen = Arc::new(Mutex::new(JsonValue::Null));
    let seen_cl = seen.clone();
    let app = Router::new()
        .route(
            "/speech",
            post(move |Json(body): Json<JsonValue>| {
                *seen_cl.lock().unwrap() = body;
                async { (StatusCode::OK, b"MP3BYTES".to_vec()) }
            }),
        )
        .route(
            "/empty",
            post(|| async { (StatusCode::OK, Vec::<u8>::new()) }),
        );
    let base = spawn_server(app).await;

    let mut adapter = OpenAICompatibleAdapter::new("vs");
    adapter.base_url = base.clone();
    adapter.path = "/speech".to_string();
    adapter.extra_body.insert("num_step".to_string(), json!(32));
    adapter
        .extra_body
        .insert("guidance_scale".to_string(), json!(2.0));
    let mut ctx = BTreeMap::new();
    ctx.insert("model".to_string(), json!("omnivoice"));
    ctx.insert("text".to_string(), json!("Darkness fell."));
    ctx.insert("voice".to_string(), json!("mrkane"));
    ctx.insert("format".to_string(), json!("mp3"));
    ctx.insert("speed".to_string(), json!("0.88"));
    let bytes = adapter.fetch(&ctx).await.unwrap();
    assert_eq!(bytes, b"MP3BYTES");
    let body = seen.lock().unwrap().clone();
    assert_eq!(body["speed"], json!(0.88));
    assert_eq!(body["num_step"], json!(32));

    adapter.path = "/empty".to_string();
    assert!(matches!(
        adapter.fetch(&ctx).await,
        Err(ProviderError::BadOutput { .. })
    ));
}

#[tokio::test]
async fn command_adapter_executes_without_shell() {
    let tmp = TempDir::new().unwrap();
    let out_file = tmp.path().join("out.txt");
    let (argv, stdin_tmpl) = if cfg!(windows) {
        (
            vec![
                "powershell.exe".to_string(),
                "-NoProfile".to_string(),
                "-Command".to_string(),
                "Set-Content -Path $env:TEST_CMD_OUT -Value ([Console]::In.ReadToEnd()) -NoNewline"
                    .to_string(),
            ],
            Some("{text}".to_string()),
        )
    } else {
        (
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "cat > \"$1\"".to_string(),
                "--".to_string(),
                "{out}".to_string(),
            ],
            Some("{text}".to_string()),
        )
    };
    if cfg!(windows) {
        std::env::set_var("TEST_CMD_OUT", &out_file);
    }
    let mut adapter = CommandAdapter::new("cmd_test", argv);
    adapter.stdin = stdin_tmpl;
    let mut ctx = BTreeMap::new();
    ctx.insert("text".to_string(), json!("safe $value \"quoted\""));
    let res = adapter.fetch_to_file(&ctx, &out_file).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(res).unwrap(),
        "safe $value \"quoted\""
    );
}

#[tokio::test]
async fn gemini_adapter_defaults_to_1k_sends_revision_and_falls_back_on_404_only() {
    let seen_rev = Arc::new(Mutex::new(String::new()));
    let seen_img_body = Arc::new(Mutex::new(JsonValue::Null));
    let attempts = Arc::new(AtomicUsize::new(0));

    let rev_cl = seen_rev.clone();
    let img_cl = seen_img_body.clone();
    let att_cl = attempts.clone();

    // Build a tiny 20x20 chroma-green PNG with a red center square.
    let mut img = image::RgbaImage::from_pixel(20, 20, image::Rgba([0, 255, 0, 255]));
    for y in 6..14 {
        for x in 6..14 {
            img.put_pixel(x, y, image::Rgba([200, 30, 30, 255]));
        }
    }
    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);

    let png_b64_gc = png_b64.clone();
    let app = Router::new()
        .route(
            "/v1beta/interactions",
            post(move |headers: HeaderMap, Json(body): Json<JsonValue>| {
                let rev = headers
                    .get("api-revision")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *rev_cl.lock().unwrap() = rev;
                let model = body
                    .get("model")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                let is_image = body
                    .get("response_format")
                    .and_then(|r| r.get("type"))
                    .and_then(JsonValue::as_str)
                    == Some("image");
                if is_image {
                    *img_cl.lock().unwrap() = body.clone();
                }
                let png_b64_inner = png_b64.clone();
                async move {
                    if is_image {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "steps": [{"type": "model_output", "content": [{"type": "image", "data": png_b64_inner}]}]
                            })),
                        )
                            .into_response()
                    } else if model == "missing-model" {
                        (
                            StatusCode::NOT_FOUND,
                            Json(json!({"error": {"message": "Model 'missing-model' not found"}})),
                        )
                            .into_response()
                    } else if model == "bad-model" {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": {"message": "bad schema"}})),
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "steps": [{"type": "model_output", "content": [{"type": "text", "text": "{\"ok\":true,\"via\":\"interactions\"}"}]}]
                            })),
                        )
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/v1beta/models/missing-model:generateContent",
            post(|| async {
                Json(json!({
                    "candidates": [{"content": {"parts": [{"text": "{\"ok\":true,\"via\":\"generateContent\"}"}]}}]
                }))
            }),
        )
        .route(
            "/v1beta/models/img-model:generateContent",
            post(move || {
                let n = att_cl.fetch_add(1, Ordering::SeqCst);
                let png_b64_inner = png_b64_gc.clone();
                async move {
                    if n == 0 {
                        (StatusCode::SERVICE_UNAVAILABLE, "503 UNAVAILABLE").into_response()
                    } else {
                        (StatusCode::OK, Json(json!({
                            "candidates": [{"content": {"parts": [{"inlineData": {"data": png_b64_inner}}]}}]
                        }))).into_response()
                    }
                }
            }),
        );
    let base = spawn_server(app).await;

    let mut adapter = GeminiAdapter::new("gemini");
    adapter.base_url = base.clone();
    adapter.text_model = "ok-model".to_string();
    adapter.image_model = "img-model".to_string();
    adapter.auth = json!({"type": "header", "name": "x-goog-api-key", "value": "KEY"});
    adapter.backoff_schedule_s = vec![0.01, 0.02];

    let (parsed, _, _) = adapter.generate_json("hi", "sys", None, "").await.unwrap();
    assert_eq!(parsed["via"], json!("interactions"));
    assert_eq!(*seen_rev.lock().unwrap(), INTERACTIONS_API_REVISION);

    // 404 "not found" triggers fallback to :generateContent.
    let (fb_parsed, _, _) = adapter
        .generate_json("hi", "sys", None, "missing-model")
        .await
        .unwrap();
    assert_eq!(fb_parsed["via"], json!("generateContent"));

    // 400 does NOT silently fallback.
    let bad_err = adapter.generate_json("hi", "sys", None, "bad-model").await;
    assert!(matches!(bad_err, Err(ProviderError::InvalidInput { .. })));

    // Default image_size MUST be "1K".
    let opts = GeminiImageOptions::default();
    assert_eq!(opts.image_size, "1K");
    assert_eq!(DEFAULT_GEMINI_IMAGE_SIZE, "1K");
    let (_, _, _) = adapter.generate_image("a door", &opts).await.unwrap();
    assert_eq!(
        seen_img_body.lock().unwrap()["response_format"]["image_size"],
        json!("1K")
    );

    // :generateContent image retries 503 and cleans chroma green to transparent RGBA.
    let mut gc_adapter = adapter.clone();
    gc_adapter.image_path = "/v1beta/models/{model}:generateContent".to_string();
    let (rgba_bytes, _, _) = gc_adapter.generate_image("a prop", &opts).await.unwrap();
    let decoded = image::load_from_memory(&rgba_bytes).unwrap().to_rgba8();
    assert_eq!(
        decoded.get_pixel(0, 0)[3],
        0,
        "green corner must be keyed transparent"
    );
    assert_eq!(
        decoded.get_pixel(10, 10)[3],
        255,
        "red center must stay opaque"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn router_text_forces_stream_decodes_sse_sanitizes_control_chars_and_respects_d149() {
    let raw_dirty = "```json\n{\"title\": \"Line1\nLine2\tTabbed\rCR\", \"ok\": true}\n```";
    let sanitized = sanitize_json_control_chars("{\"a\":\"x\ny\tz\x07\"}");
    assert_eq!(sanitized, "{\"a\":\"x\\ny\\tz\\u0007\"}");
    let parsed = parse_router_json_object(raw_dirty).unwrap();
    assert_eq!(parsed["title"], json!("Line1\nLine2\tTabbed\rCR"));
    assert_eq!(parsed["ok"], json!(true));

    let seen_stream = Arc::new(Mutex::new(false));
    let seen_models = Arc::new(Mutex::new(Vec::<String>::new()));
    let stream_cl = seen_stream.clone();
    let models_cl = seen_models.clone();
    let sse_error_calls = Arc::new(AtomicUsize::new(0));
    let err_cl = sse_error_calls.clone();

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<JsonValue>| {
            *stream_cl.lock().unwrap() = body.get("stream").and_then(JsonValue::as_bool).unwrap_or(false);
            let model = body.get("model").and_then(JsonValue::as_str).unwrap_or("").to_string();
            models_cl.lock().unwrap().push(model.clone());
            let c = err_cl.fetch_add(1, Ordering::SeqCst);
            async move {
                if model == "sse-err" {
                    let body = "data: {\"error\": \"upstream dead\"}\n\ndata: [DONE]\n\n";
                    return (StatusCode::OK, body).into_response();
                }
                if model == "flaky-minh" && c == 0 {
                    let body = "data: {\"model\":\"flaky-minh\",\"choices\":[{\"delta\":{\"content\":\"not json\"}}]}\n\ndata: [DONE]\n\n";
                    return (StatusCode::OK, body).into_response();
                }
                let body = concat!(
                    "data: {\"model\":\"minh\",\"choices\":[{\"delta\":{\"content\":\"```json\\n{\\\"msg\\\": \\\"hi\\n\"}}]}\n\n",
                    "data: {\"model\":\"minh\",\"choices\":[{\"delta\":{\"content\":\"there\\\"}\\n```\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                );
                (StatusCode::OK, body).into_response()
            }
        }),
    );
    let base = spawn_server(app).await;

    let mut adapter = RouterTextAdapter::new("router_text");
    adapter.base_url = base;
    adapter.text_model = "flaky-minh".to_string();
    adapter.fallback_model = String::new(); // D-149: empty fallback => retry same model only
    adapter.max_retries = 2;
    adapter.retry_delay_seconds = 0.01;

    let (obj, _raw, used) = adapter
        .generate_json("make json", "sys", Some(&json!({})), "")
        .await
        .unwrap();
    assert!(*seen_stream.lock().unwrap(), "stream: true MUST be forced");
    assert_eq!(used, "flaky-minh");
    assert_eq!(obj["msg"], json!("hi\nthere"));
    assert!(seen_models
        .lock()
        .unwrap()
        .iter()
        .all(|m| m == "flaky-minh"));

    let mut err_adapter = adapter.clone();
    err_adapter.text_model = "sse-err".to_string();
    err_adapter.max_retries = 1;
    assert!(matches!(
        err_adapter.generate_text("x", "", "").await,
        Err(ProviderError::Unavailable { .. })
    ));
}

#[test]
fn registry_loads_workspace_config_and_blocks_synthetic_providers() {
    let reg = ProviderRegistry::from_dir(Some(&config_dir())).unwrap();
    let tts_route = reg.route("tts").unwrap();
    assert_eq!(tts_route.primary.id, "voicestudio");
    assert!(
        tts_route.fallback.is_empty(),
        "fallback must stay empty (P-5)"
    );

    let llm_route = reg.route("llm_text").unwrap();
    assert_eq!(llm_route.primary.id, "muse_llm");
    assert!(llm_route.fallback.is_empty());

    let image_route = reg.route("image").unwrap();
    assert_eq!(image_route.primary.id, "muse2api");
    assert!(image_route.fallback.is_empty());

    let video_route = reg.route("video").unwrap();
    assert_eq!(video_route.primary.id, "muse2api");
    assert!(video_route.fallback.is_empty());

    assert!(matches!(
        reg.route("nonexistent"),
        Err(ProviderError::Config { .. })
    ));
    assert!(matches!(
        reg.media_provider("bogus_mode", None),
        Err(ProviderError::Config { .. })
    ));

    let mut fake_cfg = reg.config.clone();
    let mut spec = reg.provider("voicestudio").unwrap().clone();
    spec.id = "pink_noise".to_string();
    fake_cfg.providers.insert("pink_noise".to_string(), spec);
    let synthetic_reg = ProviderRegistry::new(fake_cfg, None);
    std::env::remove_var("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA");
    assert!(matches!(
        synthetic_reg.adapter("pink_noise"),
        Err(ProviderError::Config { .. })
    ));
}

#[tokio::test]
async fn probe_and_openai_adapter_extract_pin_header_without_leaking_url() {
    let seen_probe_pin = Arc::new(Mutex::new(Option::<String>::None));
    let seen_speech_pin = Arc::new(Mutex::new(Option::<String>::None));

    let pp = seen_probe_pin.clone();
    let sp = seen_speech_pin.clone();

    let app = Router::new()
        .route(
            "/profiles",
            get(move |headers: HeaderMap| {
                let pp = pp.clone();
                async move {
                    let pin = headers
                        .get("x-omnivoice-pin")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    *pp.lock().unwrap() = pin;
                    (StatusCode::OK, "[]")
                }
            }),
        )
        .route(
            "/v1/audio/speech",
            post(move |headers: HeaderMap| {
                let sp = sp.clone();
                async move {
                    let pin = headers
                        .get("x-omnivoice-pin")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    *sp.lock().unwrap() = pin;
                    (StatusCode::OK, b"MP3_BYTES".to_vec())
                }
            }),
        );

    let base = spawn_server(app).await;
    let url_with_pin = format!("{base}/?pin=123456");

    let probed = probe(&url_with_pin, "/profiles", 200, 5.0).await;
    assert!(probed.ok);
    assert_eq!(probed.status, 200);
    assert!(!probed.url.contains("123456"));
    assert!(probed.url.ends_with("/profiles"));
    assert_eq!(*seen_probe_pin.lock().unwrap(), Some("123456".to_string()));

    let mut adapter = OpenAICompatibleAdapter::new("voicestudio");
    adapter.base_url = url_with_pin;
    adapter.path = "/v1/audio/speech".to_string();
    assert!(!adapter.endpoint().contains("123456"));
    assert!(adapter.endpoint().ends_with("/v1/audio/speech"));

    let mut ctx = BTreeMap::new();
    ctx.insert("text".to_string(), json!("hello"));
    ctx.insert("model".to_string(), json!("omnivoice"));
    ctx.insert("voice".to_string(), json!("mrkane"));
    ctx.insert("format".to_string(), json!("mp3"));
    let audio = adapter.fetch(&ctx).await.unwrap();
    assert_eq!(audio, b"MP3_BYTES");
    assert_eq!(*seen_speech_pin.lock().unwrap(), Some("123456".to_string()));
}
