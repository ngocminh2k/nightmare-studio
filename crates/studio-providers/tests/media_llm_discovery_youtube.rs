use async_trait::async_trait;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use chrono::{TimeZone, Utc};
use serde_json::{json, Value as JsonValue};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use studio_db::StudioRepository;
use studio_providers::contracts::{
    ChatMessage, LlmProvider, MediaProvider, ProviderError, ProviderResult, SourceProvider,
    SourceStory, StructuredLlmBridge,
};
use studio_providers::discovery::{
    build_ego_discovery_script, canonical_reddit_post_url, parse_ego_output,
    EgoBrowserSourceProvider, EgoRunResult, FallbackSourceProvider, FirecrawlSourceProvider,
    LocalFileSourceProvider, RedditSourceProvider, DEFAULT_EGO_PROFILE,
};
use studio_providers::llm::{
    parse_chat_completion, public_provider_status, read_router_api_key_from_db, ProviderSettings,
    RouterLLMProvider, RouterSystemOneClient,
};
use studio_providers::media::{
    clamp_muse2api_duration, clamp_muse2api_duration_for_model, clamp_video_duration,
    image_file_to_data_uri, is_flow_bridge_model, public_media_status, CanvasCDPSettings,
    GoogleVeoMediaProvider, MediaNotConfiguredProvider, Muse2ApiMediaProvider,
};
use studio_providers::registry::ProviderRegistry;
use studio_providers::watchdog::{
    fetch_live_benchmark_channels, format_strategy_memory_for_prompt, run_watchdog_for_episode,
};
use studio_providers::youtube::{
    build_episode_youtube_package, build_video_metadata, build_youtube_oauth_url,
    exchange_oauth_code, extract_chapters_from_alignment, fetch_authenticated_channel,
    fetch_occupied_vn_publish_dates, generate_episode_thumbnails, generate_srt_from_alignment,
    load_env, next_daily_vn_publish_iso, publish_episode_to_youtube, refresh_access_token,
    safe_episode_output_dir, summarize_seo_evidence_meta, upload_thumbnail,
    upload_video_resumable, upsert_env_file, verify_youtube_oauth, DEFAULT_OAUTH_REDIRECT_URI,
    YOUTUBE_OAUTH_SCOPES,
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

#[test]
fn clamp_video_duration_and_media_status_invariants() {
    assert_eq!(clamp_video_duration(Some(15), 8), 10);
    assert_eq!(clamp_video_duration(Some(99), 8), 10);
    assert_eq!(clamp_video_duration(Some(5), 8), 4);
    assert_eq!(clamp_video_duration(Some(7), 8), 6);
    assert_eq!(clamp_video_duration(Some(9), 8), 8);
    assert_eq!(clamp_video_duration(None, 8), 8);

    let s = CanvasCDPSettings {
        media_mode: "google_veo".to_string(),
        google_api_key: "SUPER_SECRET_KEY".to_string(),
        ..CanvasCDPSettings::default()
    };
    let status = public_media_status(&s);
    assert_eq!(status["configured"], json!(true));
    assert!(!status.to_string().contains("SUPER_SECRET_KEY"));
}

#[tokio::test]
async fn media_not_configured_and_veo_no_pink_noise() {
    let tmp = TempDir::new().unwrap();
    let src_img = tmp.path().join("scene-001.png");
    let mut img = image::RgbImage::from_pixel(32, 32, image::Rgb([10, 10, 15]));
    img.put_pixel(16, 16, image::Rgb([20, 20, 25]));
    img.save(&src_img).unwrap();

    // MediaNotConfiguredProvider fails closed.
    let nc = MediaNotConfiguredProvider;
    assert!(matches!(
        nc.generate_image("p", &tmp.path().join("x.png")).await,
        Err(ProviderError::Config { .. })
    ));

    // GoogleVeoMediaProvider MUST return QuotaExceeded (NEVER pink noise) and hide API key!
    let veo_app =
        Router::new().fallback(|| async { (StatusCode::TOO_MANY_REQUESTS, "quota exhausted") });
    let veo_base = spawn_server(veo_app).await;
    let veo = GoogleVeoMediaProvider::new(CanvasCDPSettings {
        media_mode: "google_veo".to_string(),
        google_api_key: "SECRET_VEO_KEY_999".to_string(),
        veo_base_url: veo_base,
        ..CanvasCDPSettings::default()
    });
    let veo_err = veo
        .generate_video(&src_img, "pan left", &tmp.path().join("v.mp4"), Some(15))
        .await;
    assert!(matches!(veo_err, Err(ProviderError::QuotaExceeded { .. })));
    assert!(!veo_err
        .unwrap_err()
        .to_string()
        .contains("SECRET_VEO_KEY_999"));
}

#[tokio::test]
async fn llm_sqlite_key_parse_fallback_and_systemone_cooldown() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("data.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE apiKeys (key TEXT, isActive INTEGER, createdAt TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO apiKeys VALUES ('old-key', 1, '2026-01-01'), ('new-key', 1, '2026-06-01'), ('dead-key', 0, '2026-12-01')",
            [],
        )
        .unwrap();
    }
    assert_eq!(read_router_api_key_from_db(&db_path), "new-key");

    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\ndata: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\ndata: [DONE]\n";
    assert_eq!(parse_chat_completion(sse).unwrap(), "Hello");
    assert!(parse_chat_completion("{\"choices\":[{\"message\":{\"content\":null}}]}").is_err());

    let muse_llm_status = public_provider_status(&ProviderSettings {
        llm_mode: "muse2api".to_string(),
        router_base_url: "http://127.0.0.1:18610/v1".to_string(),
        router_api_key: "HIDDEN_MUSE_KEY".to_string(),
        llm_model: "muse-spark".to_string(),
        ..ProviderSettings::default()
    });
    assert_eq!(muse_llm_status["llm"]["configured"], json!(true));
    assert_eq!(
        muse_llm_status["llm"]["mode"],
        json!("muse2api: muse-spark")
    );
    assert!(!muse_llm_status.to_string().contains("HIDDEN_MUSE_KEY"));

    let pub_status = public_provider_status(&ProviderSettings {
        router_api_key: "HIDDEN_TOKEN".to_string(),
        ..ProviderSettings::default()
    });
    assert_eq!(pub_status["llm"]["configured"], json!(true));
    assert!(!pub_status.to_string().contains("HIDDEN_TOKEN"));

    let app = Router::new().route(
        "/chat/completions",
        post(|Json(body): Json<JsonValue>| async move {
            let model = body.get("model").and_then(JsonValue::as_str).unwrap_or("");
            if model == "primary-bad" {
                (StatusCode::BAD_REQUEST, "unsupported").into_response()
            } else {
                (
                    StatusCode::OK,
                    Json(json!({"choices": [{"message": {"content": "from fallback"}}]})),
                )
                    .into_response()
            }
        }),
    );
    let base = spawn_server(app).await;
    let provider = RouterLLMProvider::new(ProviderSettings {
        router_base_url: base,
        llm_model: "primary-bad".to_string(),
        llm_fallback_model: "backup-ok".to_string(),
        llm_max_retries: 1,
        llm_retry_delay_seconds: 0,
        ..ProviderSettings::default()
    });
    assert_eq!(
        provider.generate(&[ChatMessage::user("hi")]).await.unwrap(),
        "from fallback"
    );

    // RouterSystemOneClient falls back to DeterministicSystemOneClient when remote fails.
    let s1 = RouterSystemOneClient::new("http://127.0.0.1:9", "", None, Some(config_dir()));
    let ans = s1
        .evaluate_async(&json!("Dead silence."), &json!({"shot_duration": {}}))
        .await;
    assert_eq!(ans["shot_duration"], json!(4.0));
    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    assert!(s1.is_on_cooldown("openrouter/typesafe/jev-1.13", now_epoch));
}

#[tokio::test]
async fn discovery_reddit_firecrawl_egobrowser_fallback_and_local_file() {
    let listing_html = r#"
        <div class="thing"><a class="title" href="/r/nosleep/comments/abc123/my_story/">My Horror Story</a></div>
    "#;
    let posts = RedditSourceProvider::parse_listing_posts(listing_html);
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].1,
        "https://old.reddit.com/r/nosleep/comments/abc123/my_story/"
    );

    let story_html = r#"<div class="entry unvoted"><div class="usertext-body"><div class="md"><p>Para one.</p><p>Para two.</p></div></div></div>"#;
    assert_eq!(
        RedditSourceProvider::extract_story_text(story_html),
        "Para one.\nPara two."
    );

    // Canonical Reddit post URL collapses www/old/slug/query/fragment.
    assert_eq!(
        canonical_reddit_post_url(
            "https://old.reddit.com/r/nosleep/comments/AbC123/slug/?sort=top#frag"
        ),
        "https://www.reddit.com/r/nosleep/comments/abc123"
    );

    // EgoBrowser script embeds profile "Ngọc Minh" and parses base64 markers.
    let provider = EgoBrowserSourceProvider::default();
    assert_eq!(provider.profile, DEFAULT_EGO_PROFILE);
    let script = build_ego_discovery_script(&provider.config_json(&HashSet::new()));
    assert!(script.contains(DEFAULT_EGO_PROFILE));

    let story_json = json!({
        "title": "The Basement Door",
        "url": "https://www.reddit.com/r/nosleep/comments/xyz987/basement/",
        "text": "It knocked three times from beneath the concrete slab."
    });
    let story_b64 = base64::engine::general_purpose::STANDARD.encode(story_json.to_string());
    let parsed = parse_ego_output(&EgoRunResult {
        returncode: 0,
        stdout: format!("noise\nNIGHTMARE_EGO_STORY={story_b64}\n"),
        stderr: String::new(),
    })
    .unwrap();
    assert_eq!(parsed.title, "The Basement Door");

    let err_b64 = base64::engine::general_purpose::STANDARD.encode("profile missing");
    let parsed_err = parse_ego_output(&EgoRunResult {
        returncode: 1,
        stdout: format!("NIGHTMARE_EGO_ERROR={err_b64}"),
        stderr: String::new(),
    });
    assert!(parsed_err
        .unwrap_err()
        .to_string()
        .contains("profile missing"));

    // Non-standalone sequel story rejected by parse_ego_output.
    let seq_b64 = base64::engine::general_purpose::STANDARD.encode(
        json!({"title": "The Basement Door Part 2", "url": "u", "text": "body"}).to_string(),
    );
    assert!(matches!(
        parse_ego_output(&EgoRunResult {
            returncode: 0,
            stdout: format!("NIGHTMARE_EGO_STORY={seq_b64}"),
            stderr: String::new(),
        }),
        Err(ProviderError::BadOutput { .. })
    ));

    // Firecrawl + Arctic Shift mock server.
    let long_body = "Horror sentence in the dark pine woods. ".repeat(40);
    let fc_app = Router::new()
        .route(
            "/api/posts/search",
            get({
                let body = long_body.clone();
                move || {
                    let b = body.clone();
                    async move {
                        Json(json!({"data": [{
                            "created_utc": 1700000000,
                            "permalink": "/r/nosleep/comments/as001/cabin/",
                            "title": "The Watchtower Cabin",
                            "selftext": b,
                            "score": 120
                        }]}))
                    }
                }
            }),
        )
        .route(
            "/v2/search",
            post({
                let body = long_body.clone();
                move || {
                    let b = body.clone();
                    async move {
                        Json(json!({"data": {"web": [{
                            "url": "https://www.reddit.com/r/nosleep/comments/fc001/tunnel/",
                            "title": "Tunnel Echoes",
                            "markdown": b
                        }]}}))
                    }
                }
            }),
        );
    let fc_base = spawn_server(fc_app).await;
    let fc = FirecrawlSourceProvider {
        api_key: "fc-test".to_string(),
        firecrawl_base: format!("{fc_base}/v2"),
        arctic_shift_url: format!("{fc_base}/api/posts/search"),
    };
    let batch = fc
        .discover_nosleep_batch(&HashSet::new(), 5, 10, 1000, 10, 1)
        .await
        .unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].title, "The Watchtower Cabin");
    let single = fc.discover(&HashSet::new()).await.unwrap();
    assert_eq!(single.title, "Tunnel Echoes");

    // FallbackSourceProvider skips failing provider and returns second story.
    let failing = EgoBrowserSourceProvider::default()
        .with_runner(|_, _| async { Err(ProviderError::unavailable("ego_browser", "offline")) });
    let tmp = TempDir::new().unwrap();
    let local_path = tmp.path().join("scraped.json");
    std::fs::write(
        &local_path,
        json!([{"title": "Local Story", "url": "https://old.reddit.com/r/nosleep/comments/loc1/s/", "text": "Cold wind."}]).to_string(),
    )
    .unwrap();
    let fb = FallbackSourceProvider::new(vec![
        Arc::new(failing),
        Arc::new(LocalFileSourceProvider::new(local_path)),
    ]);
    let found = fb.discover(&HashSet::new()).await.unwrap();
    assert_eq!(found.title, "Local Story");

    let mut seen = HashSet::new();
    seen.insert("https://www.reddit.com/r/nosleep/comments/loc1/other-slug/".to_string());
    assert!(fb.discover(&seen).await.is_err());
}

struct MockPackagingBridge {
    png_bytes: Vec<u8>,
}

#[async_trait]
impl StructuredLlmBridge for MockPackagingBridge {
    async fn generate_json(
        &self,
        _step: &str,
        _prompt: &str,
        _system_instruction: &str,
        _schema: &JsonValue,
    ) -> ProviderResult<JsonValue> {
        Ok(json!({
            "title_a": "The Door Knocked Twice | Reddit Horror Story",
            "title_b": "Never Open It | Scary Story",
            "description": "Atmospheric dread.\nChapters:\n00:00 Opening",
            "tags": ["nosleep", "reddit horror", "nosleep"],
            "thumb_a_hook_lines": ["DO NOT", "ANSWER"],
            "thumb_a_prompt": "35mm dark hallway on right, black left",
            "thumb_b_hook_lines": ["IT HEARD", "YOU"],
            "thumb_b_prompt": "night CCTV doorway on right, black left",
        }))
    }

    async fn generate_image(
        &self,
        _step: &str,
        _prompt: &str,
        _aspect_ratio: &str,
        _image_size: &str,
        _background: &str,
    ) -> ProviderResult<Vec<u8>> {
        Ok(self.png_bytes.clone())
    }
}

#[tokio::test]
async fn youtube_helpers_resumable_308_upload_package_and_watchdog_memory() {
    let tmp = TempDir::new().unwrap();

    // load_env handles BOM, comments, and quotes.
    let env_file = tmp.path().join(".env");
    std::fs::write(&env_file, "\u{feff}# comment\nNIGHTMARE_YOUTUBE_CLIENT_ID=\"cid\"\nNIGHTMARE_YOUTUBE_CLIENT_SECRET='csec'\nNIGHTMARE_YOUTUBE_REFRESH_TOKEN=rtok\n").unwrap();
    let env = load_env(&env_file);
    assert_eq!(
        env.get("NIGHTMARE_YOUTUBE_CLIENT_ID").map(String::as_str),
        Some("cid")
    );

    // VN UTC+7 17:00 schedule skips today when past 16:45 VN and skips occupied dates.
    let now_utc = Utc.with_ymd_and_hms(2026, 12, 24, 10, 0, 0).unwrap(); // 17:00 VN
    let mut occupied = HashSet::new();
    occupied.insert("2026-12-25".to_string());
    let slot = next_daily_vn_publish_iso(17, 0, Some(now_utc), &occupied);
    assert_eq!(slot, "2026-12-26T10:00:00Z");

    // Safe output dir blocks path traversal.
    assert!(safe_episode_output_dir(tmp.path(), "../escape").is_err());
    assert!(safe_episode_output_dir(tmp.path(), "ep_123-abc").is_ok());

    // SRT & chapters extraction.
    let ep_dir = tmp.path().join("ep_1");
    std::fs::create_dir_all(&ep_dir).unwrap();
    let align_path = ep_dir.join("story_alignment.json");
    std::fs::write(
        &align_path,
        json!({
            "scenes": [
                {"narration": "First line.", "start_time": 0.0, "end_time": 5.0},
                {"narration": "Second line.", "start_time": 5.0, "end_time": 12.0},
                {"narration": "Third line.", "start_time": 12.0, "end_time": 25.0}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let srt_path = ep_dir.join("subtitles.srt");
    assert_eq!(
        generate_srt_from_alignment(&align_path, &srt_path).unwrap(),
        3
    );
    assert!(std::fs::read_to_string(&srt_path)
        .unwrap()
        .contains("00:00:00,000 --> 00:00:05,000"));
    let chapters = extract_chapters_from_alignment(&align_path, 2);
    assert_eq!(chapters[0]["timestamp"], json!("00:00"));

    // Metadata deduplicates tags and forces private when publishAt is present.
    let meta = build_video_metadata(
        "Title",
        "Desc",
        &[
            "Horror".to_string(),
            "horror".to_string(),
            "NoSleep".to_string(),
        ],
        "24",
        "public",
        Some("2026-12-26T10:00:00Z"),
        "en",
    )
    .unwrap();
    assert_eq!(meta["status"]["privacyStatus"], json!("private"));
    assert_eq!(meta["snippet"]["tags"].as_array().unwrap().len(), 2);

    assert_eq!(
        summarize_seo_evidence_meta(
            &json!({"channels": {"a": {"top_videos": [1, 2]}}, "top_benchmark_tags": ["x"]})
        )["videos_analyzed"],
        json!(2)
    );

    // Mock YouTube + Analytics server.
    let chunk_hits = Arc::new(AtomicUsize::new(0));
    let ch_cl = chunk_hits.clone();
    let base_holder = Arc::new(Mutex::new(String::new()));
    let bh_cl = base_holder.clone();
    let yt_app = Router::new()
        .route("/token", post(|| async { Json(json!({"access_token": "acc-tok"})) }))
        .route("/youtube/v3/channels", get(|| async {
            Json(json!({"items": [{
                "id": "ch-1",
                "snippet": {"title": "Bench"},
                "statistics": {"subscriberCount": "1000", "viewCount": "50000", "videoCount": "10"},
                "contentDetails": {"relatedPlaylists": {"uploads": "PL1"}}
            }]}))
        }))
        .route("/youtube/v3/playlistItems", get(|| async {
            Json(json!({"items": [{"snippet": {"resourceId": {"videoId": "vid1"}}}]}))
        }))
        .route("/youtube/v3/videos", get(|| async {
            Json(json!({"items": [{
                "id": "vid1",
                "snippet": {"title": "Test Ep", "publishedAt": "2026-12-20T10:00:00Z"},
                "statistics": {"viewCount": "1200", "likeCount": "90", "commentCount": "10"},
                "status": {"privacyStatus": "public", "publishAt": "2026-12-25T10:00:00Z"}
            }]}))
        }))
        .route("/youtubeanalytics/v2/reports", get(|axum::extract::RawQuery(q): axum::extract::RawQuery| async move {
            let qs = q.unwrap_or_default();
            if qs.contains("elapsedVideoTimeRatio") {
                Json(json!({"rows": [[0.0, 1.0], [0.2, 0.85], [0.5, 0.30], [0.8, 0.25]]}))
            } else {
                Json(json!({"rows": [[1200, 500, 180.0, 42.5]]}))
            }
        }))
        .route("/upload/youtube/v3/videos", post(move || {
            let b = bh_cl.lock().unwrap().clone();
            async move {
                (StatusCode::OK, [("Location", format!("{b}/resumable/session-1"))], "")
            }
        }))
        .route("/resumable/session-1", put(move |_body: axum::body::Bytes| {
            let n = ch_cl.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    (StatusCode::PERMANENT_REDIRECT, [("Range", "bytes=0-262143")], "").into_response()
                } else {
                    (StatusCode::OK, Json(json!({"id": "yt-new-99"}))).into_response()
                }
            }
        }))
        .route("/upload/youtube/v3/thumbnails/set", post(|_body: axum::body::Bytes| async {
            Json(json!({"items": [{"default": {"url": "ok"}}]}))
        }));
    let base = spawn_server(yt_app).await;
    *base_holder.lock().unwrap() = base.clone();

    let tok = refresh_access_token(&env, Some(&format!("{base}/token")))
        .await
        .unwrap();
    assert_eq!(tok, "acc-tok");
    let occ = fetch_occupied_vn_publish_dates(&tok, Some(&format!("{base}/youtube/v3"))).await;
    assert!(occ.contains("2026-12-25"));

    // Multi-chunk 308 resume test (300 KB file with 256 KB chunk size).
    let video_file = ep_dir.join("final_master_with_voiceover.mp4");
    std::fs::write(&video_file, vec![0xAAu8; 300_000]).unwrap();
    let vid_id = upload_video_resumable(
        &video_file,
        &meta,
        &tok,
        262_144,
        Some(&format!("{base}/upload/youtube/v3")),
    )
    .await
    .unwrap();
    assert_eq!(vid_id, "yt-new-99");
    assert_eq!(chunk_hits.load(Ordering::SeqCst), 2);

    // Packaging + thumbnail composition with MockPackagingBridge.
    let mut raw_img = image::RgbImage::from_pixel(1280, 720, image::Rgb([15, 18, 22]));
    for y in 0..720 {
        for x in 640..1280 {
            raw_img.put_pixel(x, y, image::Rgb([80, 40, 40]));
        }
    }
    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageRgb8(raw_img)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let bridge = MockPackagingBridge { png_bytes };
    let repo = StudioRepository::open_in_memory().unwrap();
    let proj = repo.create_project("Nightmare", "Horror", "en").unwrap();
    let proj_id = proj["id"].as_str().unwrap();
    let ep = repo
        .create_episode(
            proj_id,
            "Door Knock",
            "https://example.com/1",
            "raw",
            "flow",
        )
        .unwrap();
    let ep_id = ep["id"].as_str().unwrap();
    let pkg_dir = tmp.path().join(ep_id);
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(
        pkg_dir.join("story_alignment.json"),
        json!({"scenes": [{"narration": "Start.", "start_time": 0.0, "end_time": 10.0}]})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        pkg_dir.join("final_master_with_voiceover.mp4"),
        vec![0xBBu8; 5000],
    )
    .unwrap();

    let pkg = build_episode_youtube_package(
        &ep,
        &pkg_dir,
        &tmp.path().join("missing_ev.json"),
        &slot,
        &bridge,
    )
    .await
    .unwrap();
    let thumbs = generate_episode_thumbnails(&pkg_dir, &pkg, &bridge, true)
        .await
        .unwrap();
    assert!(thumbs["thumbnail_a"].is_file());
    assert!(thumbs["thumbnail_b"].is_file());

    let thumb_res = upload_thumbnail(
        &vid_id,
        &thumbs["thumbnail_a"],
        &tok,
        Some(&format!("{base}/upload/youtube/v3")),
    )
    .await
    .unwrap();
    assert!(thumb_res.is_object());

    let receipt = publish_episode_to_youtube(
        ep_id,
        &pkg_dir,
        Some(&repo),
        "a",
        "a",
        "private",
        Some("2026-12-26T10:00:00Z"),
        Some(17),
        Some(&tok),
        None,
        Some(&format!("{base}/youtube/v3")),
        Some(&format!("{base}/upload/youtube/v3")),
    )
    .await
    .unwrap();
    assert_eq!(receipt["youtube_video_id"], json!("yt-new-99"));
    assert!(receipt["thumbnail_uploaded"].as_bool().unwrap());

    // Watchdog + live benchmark channels + D-127 memory formatting.
    let wd = run_watchdog_for_episode(
        &repo,
        tmp.path(),
        ep_id,
        "vid1",
        Some(24),
        Some(&tok),
        Some(5000),
        Some(6.2),
        None,
        Some(&format!("{base}/youtube/v3")),
        Some(&format!("{base}/youtubeanalytics/v2")),
    )
    .await
    .unwrap();
    assert_eq!(wd["checkpoint_hours"], json!(24));
    assert_eq!(wd["strategy_updated"], json!(true));

    let bench = fetch_live_benchmark_channels(
        Some(&[json!({"handle": "@mrnightmare", "focus": "true horror"})]),
        &tmp.path().join("bench.json"),
        &tok,
        Some(&format!("{base}/youtube/v3")),
    )
    .await
    .unwrap();
    assert_eq!(bench["channels"][0]["subscribers"], json!(1000));

    let memory = format_strategy_memory_for_prompt(&repo, proj_id, 5);
    assert!(memory.contains("ACTIVE RETENTION DIRECTIVES"));
    assert!(memory.contains("CHANNEL MEMORY"));
}

#[tokio::test]
async fn muse2api_image_video_content_fallback_and_registry() {
    use axum::extract::Path as AxumPath;

    let tmp = TempDir::new().unwrap();
    let ref_img = tmp.path().join("ref.png");
    std::fs::write(&ref_img, b"\x89PNG\r\n\x1a\nref-bytes").unwrap();

    // Missing API key fails closed with Config error.
    let unconfigured = Muse2ApiMediaProvider::new(CanvasCDPSettings::default());
    let err = unconfigured
        .generate_image("A Shiba Inu astronaut", &tmp.path().join("missing.png"))
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Config { .. }));

    // Native duration 5 is preserved; >10 is hard-clamped to 10.
    assert_eq!(clamp_muse2api_duration(Some(5), 5), 5);
    assert_eq!(clamp_muse2api_duration(Some(15), 5), 10);
    assert_eq!(clamp_muse2api_duration(Some(2), 5), 4);
    assert!(is_flow_bridge_model("flow-image"));
    assert!(is_flow_bridge_model("FLOW-VIDEO"));
    assert!(!is_flow_bridge_model("muse-video"));
    assert_eq!(
        clamp_muse2api_duration_for_model("flow-video", Some(2), 5),
        3
    );
    assert_eq!(
        clamp_muse2api_duration_for_model("flow-video", Some(3), 5),
        3
    );
    assert_eq!(
        clamp_muse2api_duration_for_model("flow-video", Some(15), 5),
        10
    );
    assert_eq!(
        clamp_muse2api_duration_for_model("muse-video", Some(3), 5),
        4
    );
    assert_eq!(
        clamp_muse2api_duration_for_model("muse-video", Some(5), 5),
        5
    );
    assert_eq!(
        clamp_muse2api_duration_for_model("muse-video", Some(30), 5),
        10
    );

    // Registry resolves `muse2api` from real config/providers.yaml.
    let reg = ProviderRegistry::from_dir(Some(&config_dir())).unwrap();
    assert_eq!(
        reg.media_provider(
            "muse2api",
            Some(CanvasCDPSettings {
                media_mode: "muse2api".to_string(),
                muse2api_api_key: "test-key".to_string(),
                ..CanvasCDPSettings::default()
            })
        )
        .unwrap()
        .name(),
        "muse2api"
    );

    let poll_calls = Arc::new(AtomicUsize::new(0));
    let saw_image_body = Arc::new(Mutex::new(JsonValue::Null));
    let saw_video_body = Arc::new(Mutex::new(JsonValue::Null));
    let saw_auth = Arc::new(Mutex::new(Vec::<String>::new()));

    let p_cl = poll_calls.clone();
    let ib_cl = saw_image_body.clone();
    let vb_cl = saw_video_body.clone();
    let auth_cl = saw_auth.clone();

    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(move |headers: HeaderMap, Json(body): Json<JsonValue>| {
                let ib = ib_cl.clone();
                let auth = auth_cl.clone();
                async move {
                    if let Some(a) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
                        auth.lock().unwrap().push(a.to_string());
                    }
                    *ib.lock().unwrap() = body.clone();
                    if body["prompt"].as_str().unwrap_or("").contains("b64") {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(b"B64_PNG");
                        Json(json!({"data": [{"b64_json": b64}]}))
                    } else {
                        Json(json!({"data": [{"url": "/v1/media/shiba.png"}]}))
                    }
                }
            }),
        )
        .route(
            "/v1/media/{name}",
            get(|AxumPath(_name): AxumPath<String>| async move {
                (StatusCode::OK, b"URL_PNG_BYTES".to_vec())
            }),
        )
        .route(
            "/v1/videos",
            post(move |Json(body): Json<JsonValue>| {
                let vb = vb_cl.clone();
                async move {
                    *vb.lock().unwrap() = body.clone();
                    let prompt = body["prompt"].as_str().unwrap_or("");
                    let tid = if prompt.contains("content_fallback") {
                        "task-content"
                    } else if prompt.contains("quota_fail") {
                        "task-quota"
                    } else {
                        "task-url"
                    };
                    Json(json!({"task_id": tid, "status": "queued"}))
                }
            }),
        )
        .route(
            "/v1/videos/{task_id}",
            get(move |AxumPath(task_id): AxumPath<String>| {
                let p = p_cl.clone();
                async move {
                    match task_id.as_str() {
                        "task-url" => {
                            let n = p.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                Json(json!({"id": "task-url", "status": "processing"}))
                            } else {
                                Json(json!({"id": "task-url", "status": "completed", "video_url": "/v1/media/kitten.mp4"}))
                            }
                        }
                        "task-content" => Json(json!({"id": "task-content", "status": "completed"})),
                        _ => Json(json!({"id": "task-quota", "status": "failed", "error": "quota limit reached"})),
                    }
                }
            }),
        )
        .route(
            "/v1/videos/{task_id}/content",
            get(|AxumPath(_task_id): AxumPath<String>| async move {
                (StatusCode::OK, b"CONTENT_MP4_BYTES".to_vec())
            }),
        );

    let base = spawn_server(app).await;
    let settings = CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "muse-secret-123".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        flow_character_reference_path: ref_img.to_string_lossy().into_owned(),
        ..CanvasCDPSettings::default()
    };
    let status = public_media_status(&settings);
    assert_eq!(status["mode"], json!("muse2api"));
    assert_eq!(status["configured"], json!(true));
    assert!(!status.to_string().contains("muse-secret-123"));

    let provider = Muse2ApiMediaProvider::new(settings);

    // 1. Image via relative URL + reference image attachment.
    let img_url_out = tmp.path().join("shiba.png");
    provider
        .generate_image(
            "A Shiba Inu astronaut matching reference image",
            &img_url_out,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&img_url_out).unwrap(), b"URL_PNG_BYTES");
    let ib = saw_image_body.lock().unwrap().clone();
    assert_eq!(ib["model"], json!("muse-image"));
    assert!(ib["images"][0]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert!(saw_auth
        .lock()
        .unwrap()
        .contains(&"Bearer muse-secret-123".to_string()));

    // 2. Image via b64_json.
    let img_b64_out = tmp.path().join("b64.png");
    provider
        .generate_image("b64 test image", &img_b64_out)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&img_b64_out).unwrap(), b"B64_PNG");

    // 3. Video submit + poll -> URL download, native 5s duration & I2V image data URI.
    let vid_url_out = tmp.path().join("kitten.mp4");
    provider
        .generate_video(
            &ref_img,
            "Orange kitten on sunny grass",
            &vid_url_out,
            Some(5),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&vid_url_out).unwrap(), b"URL_PNG_BYTES");
    let vb = saw_video_body.lock().unwrap().clone();
    assert_eq!(vb["model"], json!("muse-video"));
    assert_eq!(vb["duration"], json!(5));
    assert!(vb["images"][0]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert!(vb.get("profile").is_none());
    assert!(vb.get("resolution").is_none());

    // 4. Video duration clamped to 10 + /content fallback when poll JSON lacks URL.
    let vid_content_out = tmp.path().join("content.mp4");
    provider
        .generate_video(
            &ref_img,
            "content_fallback clip",
            &vid_content_out,
            Some(15),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&vid_content_out).unwrap(),
        b"CONTENT_MP4_BYTES"
    );
    assert_eq!(saw_video_body.lock().unwrap()["duration"], json!(10));

    // 5. Failed quota task returns QuotaExceeded (no pink noise fallback).
    let vid_fail_out = tmp.path().join("fail.mp4");
    let fail_err = provider
        .generate_video(&ref_img, "quota_fail clip", &vid_fail_out, Some(5))
        .await
        .unwrap_err();
    assert!(matches!(fail_err, ProviderError::QuotaExceeded { .. }));
    assert!(!vid_fail_out.exists());
}

#[tokio::test]
async fn muse2api_flow_bridge_image_video_retry_and_402() {
    use axum::extract::Path as AxumPath;
    let tmp = TempDir::new().unwrap();
    let ref_img = tmp.path().join("ref.png");
    let mut img = image::RgbImage::from_pixel(16, 16, image::Rgb([30, 30, 40]));
    img.put_pixel(8, 8, image::Rgb([90, 90, 110]));
    img.save(&ref_img).unwrap();

    let img_attempts = Arc::new(AtomicUsize::new(0));
    let saw_img = Arc::new(Mutex::new(JsonValue::Null));
    let saw_vid = Arc::new(Mutex::new(JsonValue::Null));

    let ia = img_attempts.clone();
    let si = saw_img.clone();
    let sv = saw_vid.clone();

    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(move |Json(body): Json<JsonValue>| {
                let ia = ia.clone();
                let si = si.clone();
                async move {
                    *si.lock().unwrap() = body;
                    if ia.fetch_add(1, Ordering::SeqCst) == 0 {
                        return (StatusCode::TOO_MANY_REQUESTS, "Flow bridge busy").into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"data": [{"url": "/v1/media/flow.png"}]})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/media/{name}",
            get(|AxumPath(_name): AxumPath<String>| async move {
                (StatusCode::OK, b"FLOW_BYTES".to_vec())
            }),
        )
        .route(
            "/v1/videos",
            post(move |Json(body): Json<JsonValue>| {
                let sv = sv.clone();
                async move {
                    let prompt = body["prompt"].as_str().unwrap_or("").to_string();
                    *sv.lock().unwrap() = body;
                    if prompt.contains("no_credits") {
                        return (StatusCode::PAYMENT_REQUIRED, "not enough credits")
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"task_id": "flow-vid-1", "status": "queued"})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/videos/{task_id}",
            get(|AxumPath(_task_id): AxumPath<String>| async move {
                Json(json!({
                    "id": "flow-vid-1",
                    "status": "completed",
                    "video": {"url": "/v1/media/flow.mp4"}
                }))
            }),
        );

    let base = spawn_server(app).await;
    let flow_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        muse2api_video_model: "flow-video".to_string(),
        muse2api_video_resolution: "720p".to_string(),
        muse2api_profile: "auto".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        flow_character_reference_path: ref_img.to_string_lossy().into_owned(),
        ..CanvasCDPSettings::default()
    });

    // 1. flow-image sends profile + images reference (updated API.md), truncates >4000 chars, retries once on 429.
    let long_prompt = format!("matching reference image {}", "x".repeat(4200));
    let out_img = tmp.path().join("flow.png");
    flow_provider
        .generate_image(&long_prompt, &out_img)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out_img).unwrap(), b"FLOW_BYTES");
    assert_eq!(img_attempts.load(Ordering::SeqCst), 2);
    let ib = saw_img.lock().unwrap().clone();
    assert_eq!(ib["model"], json!("flow-image"));
    assert_eq!(ib["profile"], json!("auto"));
    assert!(ib["images"][0]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert_eq!(ib["prompt"].as_str().unwrap().chars().count(), 4000);

    // 2. flow-video sends images reference (updated API.md), resolution=720p & profile, reads video.url from poll JSON.
    let out_vid = tmp.path().join("flow.mp4");
    flow_provider
        .generate_video(&ref_img, "Slow drone shot", &out_vid, Some(3))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out_vid).unwrap(), b"FLOW_BYTES");
    let vb = saw_vid.lock().unwrap().clone();
    assert_eq!(vb["model"], json!("flow-video"));
    assert_eq!(vb["duration"], json!(3));
    assert_eq!(vb["resolution"], json!("720p"));
    assert_eq!(vb["profile"], json!("auto"));
    assert!(vb["images"][0]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));

    // 3. HTTP 402 classifies as QuotaExceeded.
    let out_err = tmp.path().join("no_credits.mp4");
    let err = flow_provider
        .generate_video(&ref_img, "no_credits test", &out_err, Some(5))
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::QuotaExceeded { .. }));
    assert!(!out_err.exists());
}

#[tokio::test]
async fn muse2api_transcodes_webp_to_png_and_sniffs_data_uri_magic_bytes() {
    let tmp = TempDir::new().unwrap();
    let img = image::RgbImage::from_pixel(16, 16, image::Rgb([40, 20, 60]));
    let mut webp_buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut webp_buf, image::ImageFormat::WebP)
        .unwrap();
    let webp_bytes = webp_buf.into_inner();
    assert_eq!(&webp_bytes[8..12], b"WEBP");

    // 1. Magic-byte sniffing reports image/webp even when extension is .png.
    let misnamed = tmp.path().join("misnamed.png");
    std::fs::write(&misnamed, &webp_bytes).unwrap();
    let data_uri = image_file_to_data_uri(&misnamed).expect("data uri");
    assert!(data_uri.starts_with("data:image/webp;base64,"));

    // 2. Muse2ApiMediaProvider transcodes WebP response to real PNG bytes when output path is .png.
    let wb = webp_bytes.clone();
    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(|| async { Json(json!({"data": [{"url": "/v1/media/pic.webp"}]})) }),
        )
        .route(
            "/v1/media/pic.webp",
            get(move || {
                let wb = wb.clone();
                async move { (StatusCode::OK, wb) }
            }),
        );
    let base = spawn_server(app).await;
    let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "test-key".to_string(),
        ..CanvasCDPSettings::default()
    });
    let out_png = tmp.path().join("scene-001.png");
    provider
        .generate_image("dark hallway", &out_png)
        .await
        .unwrap();
    let saved = std::fs::read(&out_png).unwrap();
    assert!(
        saved.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected transcoded PNG magic header"
    );
    let out_uri = image_file_to_data_uri(&out_png).expect("png uri");
    assert!(out_uri.starts_with("data:image/png;base64,"));
}

#[tokio::test]
async fn muse2api_multishot_sends_multiple_images_and_respects_model_caps() {
    use axum::extract::Path as AxumPath;
    let tmp = TempDir::new().unwrap();
    let mut img_paths = Vec::new();
    for i in 0..5u8 {
        let p = tmp.path().join(format!("ref-{i}.png"));
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([i * 40, 20, 60]));
        img.save(&p).unwrap();
        img_paths.push(p);
    }

    let captured = Arc::new(Mutex::new(Vec::<JsonValue>::new()));
    let cap = captured.clone();
    let app = Router::new()
        .route(
            "/v1/videos",
            post(move |Json(body): Json<JsonValue>| {
                let cap = cap.clone();
                async move {
                    cap.lock().unwrap().push(body);
                    (
                        StatusCode::OK,
                        Json(json!({"task_id": "ms-1", "status": "queued"})),
                    )
                }
            }),
        )
        .route(
            "/v1/videos/{task_id}",
            get(|AxumPath(_id): AxumPath<String>| async move {
                Json(json!({
                    "id": "ms-1",
                    "status": "completed",
                    "video": {"url": "/v1/media/ms.mp4"}
                }))
            }),
        )
        .route(
            "/v1/media/{name}",
            get(|AxumPath(_name): AxumPath<String>| async move {
                (StatusCode::OK, b"MS_MP4_BYTES".to_vec())
            }),
        );
    let base = spawn_server(app).await;

    let muse_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base.clone(),
        muse2api_api_key: "ms-key".to_string(),
        muse2api_video_model: "muse-video".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });
    assert_eq!(muse_provider.multishot_max_duration_s(), 30);
    assert_eq!(muse_provider.multishot_max_images(), 10);
    assert!(muse_provider.multishot_uses_at_image_tags());

    let out_muse = tmp.path().join("muse-group.mp4");
    muse_provider
        .generate_video_multishot(
            &img_paths[..3],
            "multi-shot @Image1 @Image2 @Image3",
            &out_muse,
            Some(24),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out_muse).unwrap(), b"MS_MP4_BYTES");

    let flow_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "ms-key".to_string(),
        muse2api_video_model: "flow-video".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });
    assert_eq!(flow_provider.multishot_max_duration_s(), 10);
    assert_eq!(flow_provider.multishot_max_images(), 4);
    assert!(!flow_provider.multishot_uses_at_image_tags());

    let out_flow = tmp.path().join("flow-group.mp4");
    flow_provider
        .generate_video_multishot(&img_paths, "multi-shot Image 1..4", &out_flow, Some(24))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out_flow).unwrap(), b"MS_MP4_BYTES");

    let bodies = captured.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["duration"], json!(24));
    assert_eq!(bodies[0]["images"].as_array().unwrap().len(), 3);
    assert_eq!(bodies[1]["duration"], json!(10));
    assert_eq!(bodies[1]["images"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn muse2api_image_with_multiple_references_sends_all_data_uris() {
    let tmp = TempDir::new().unwrap();
    let mut refs = Vec::new();
    for i in 0..5u8 {
        let p = tmp.path().join(format!("cast-{i}.png"));
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([10 + i * 30, 20, 40]));
        img.save(&p).unwrap();
        refs.push(p);
    }

    let captured = Arc::new(Mutex::new(Vec::<JsonValue>::new()));
    let cap = captured.clone();
    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(move |Json(body): Json<JsonValue>| {
                let cap = cap.clone();
                async move {
                    cap.lock().unwrap().push(body);
                    Json(json!({"data": [{"url": "/v1/media/group.png"}]}))
                }
            }),
        )
        .route(
            "/v1/media/group.png",
            get(|| async move { (StatusCode::OK, b"GROUP_PNG".to_vec()) }),
        );
    let base = spawn_server(app).await;

    let muse_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base.clone(),
        muse2api_api_key: "img-key".to_string(),
        muse2api_image_model: "muse-image".to_string(),
        ..CanvasCDPSettings::default()
    });
    let out1 = tmp.path().join("out1.bin");
    muse_provider
        .generate_image_with_references("group scene", &refs[..4], &out1)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out1).unwrap(), b"GROUP_PNG");

    let flow_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "img-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        ..CanvasCDPSettings::default()
    });
    let out2 = tmp.path().join("out2.bin");
    flow_provider
        .generate_image_with_references("group scene flow", &refs, &out2)
        .await
        .unwrap();

    let bodies = captured.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["images"].as_array().unwrap().len(), 4);
    assert!(bodies[0]["images"][0]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert_eq!(bodies[1]["images"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn muse2api_flow_image_with_options_forwards_background_format_and_profile() {
    let tmp = TempDir::new().unwrap();
    let captured = Arc::new(Mutex::new(Vec::<JsonValue>::new()));
    let cap = captured.clone();
    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(move |Json(body): Json<JsonValue>| {
                let cap = cap.clone();
                async move {
                    cap.lock().unwrap().push(body);
                    Json(json!({"data": [{"url": "/v1/media/sprite.png"}]}))
                }
            }),
        )
        .route(
            "/v1/media/sprite.png",
            get(|| async move { (StatusCode::OK, b"PNG_SPRITE".to_vec()) }),
        );
    let base = spawn_server(app).await;

    let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        muse2api_profile: "auto".to_string(),
        ..CanvasCDPSettings::default()
    });
    let out_png = tmp.path().join("character_victor.png");
    provider
        .generate_image_with_options(
            "Victor dark graphic novel sprite",
            &[],
            Some("16:9"),
            Some("transparent"),
            &out_png,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out_png).unwrap(), b"PNG_SPRITE");

    let bodies = captured.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], json!("flow-image"));
    assert_eq!(bodies[0]["size"], json!("16:9"));
    assert_eq!(bodies[0]["background"], json!("transparent"));
    assert_eq!(bodies[0]["output_format"], json!("png"));
    assert_eq!(bodies[0]["profile"], json!("auto"));
}

#[tokio::test]
async fn muse2api_flow_image_auto_removes_star_while_muse_image_keeps_bytes() {
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let tmp = TempDir::new().unwrap();
    // Build a 1344x756 dark image with a synthetic 51x51 Google Flow star at (1193, 605).
    let mut img = RgbImage::from_pixel(1344, 756, Rgb([28, 34, 42]));
    let mask = studio_media::google_flow_logo::GOOGLE_FLOW_STAR_MASK_51;
    for ly in 0..51usize {
        for lx in 0..51usize {
            let m = mask[ly * 51 + lx] as f32;
            if m > 0.0 {
                let a = (m / 77.0) * 0.30;
                let px = img.get_pixel_mut(1193 + lx as u32, 605 + ly as u32);
                for c in 0..3 {
                    px[c] = (px[c] as f32 * (1.0 - a) + 255.0 * a).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    let mut png_bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .unwrap();
    let payload_bytes = Arc::new(png_bytes);
    let pb = payload_bytes.clone();

    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(|| async move { Json(json!({"data": [{"url": "/v1/media/star.png"}]})) }),
        )
        .route(
            "/v1/media/star.png",
            get(move || {
                let pb = pb.clone();
                async move { (StatusCode::OK, (*pb).clone()) }
            }),
        );
    let base = spawn_server(app).await;

    let flow_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base.clone(),
        muse2api_api_key: "flow-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        ..CanvasCDPSettings::default()
    });
    let flow_out = tmp.path().join("flow_clean.png");
    flow_provider
        .generate_image_with_options("gallery", &[], Some("16:9"), Some("opaque"), &flow_out)
        .await
        .unwrap();
    let cleaned = image::open(&flow_out).unwrap().to_rgb8();
    let center = cleaned.get_pixel(1218, 630);
    assert!(
        center[0].abs_diff(28) <= 6 && center[1].abs_diff(34) <= 6 && center[2].abs_diff(42) <= 6,
        "expected flow-image logo center to be restored near [28,34,42], got {center:?}"
    );

    let muse_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "muse-key".to_string(),
        muse2api_image_model: "muse-image".to_string(),
        ..CanvasCDPSettings::default()
    });
    let muse_out = tmp.path().join("muse_untouched.png");
    muse_provider
        .generate_image_with_options("gallery", &[], Some("16:9"), Some("opaque"), &muse_out)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&muse_out).unwrap(),
        *payload_bytes,
        "muse-image output must not be modified"
    );
}

#[test]
fn audio_manifest_generates_valid_srt_and_chapters() {
    use studio_providers::youtube::{
        extract_chapters_from_audio_manifest, generate_srt_from_audio_manifest,
    };

    let tmp = TempDir::new().unwrap();
    let manifest = tmp.path().join("audio_manifest.json");
    let srt_out = tmp.path().join("subtitles.srt");
    std::fs::write(
        &manifest,
        serde_json::to_string_pretty(&json!({
            "episode_id": "ep-1",
            "clips": [
                {"scene_number": 1, "duration_seconds": 3.5, "narration": "The door opened by itself."},
                {"scene_number": 2, "duration_seconds": 4.25, "narration": "Someone stood in the hall."},
                {"scene_number": 3, "duration_seconds": 2.0, "narration": "It had my face."}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cues = generate_srt_from_audio_manifest(&manifest, &srt_out).unwrap();
    assert_eq!(cues, 3);
    let srt = std::fs::read_to_string(&srt_out).unwrap();
    assert!(srt.contains("00:00:00,000 --> 00:00:03,500"));
    assert!(srt.contains("00:00:03,500 --> 00:00:07,750"));
    assert!(srt.contains("It had my face."));

    let chapters = extract_chapters_from_audio_manifest(&manifest, 2);
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters[0]["timestamp"], json!("00:00"));
    assert_eq!(chapters[1]["timestamp"], json!("00:07"));
}

#[tokio::test]
async fn youtube_package_prompt_includes_channel_manager_title_rules_and_learnings() {
    use studio_providers::youtube::build_episode_youtube_package_with_learnings;

    struct CaptureBridge {
        prompts: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait]
    impl studio_providers::contracts::StructuredLlmBridge for CaptureBridge {
        async fn generate_json(
            &self,
            _step: &str,
            prompt: &str,
            system: &str,
            _schema: &JsonValue,
        ) -> ProviderResult<JsonValue> {
            self.prompts
                .lock()
                .unwrap()
                .push(format!("{system}\n---\n{prompt}"));
            Ok(json!({
                "title_a": "If Your Phone Shows a Third Option... DON'T PRESS IT",
                "title_b": "Something Replaced My Brother Before Dawn",
                "description": "Cold open horror.",
                "tags": ["creepypasta", "scary stories", "nosleep"],
                "thumb_a_hook_lines": ["DON'T", "PRESS IT"],
                "thumb_a_prompt": "left dark right phone",
                "thumb_b_hook_lines": ["NOT MY", "BROTHER"],
                "thumb_b_prompt": "left dark right door"
            }))
        }
        async fn generate_image(
            &self,
            _step: &str,
            _prompt: &str,
            _aspect_ratio: &str,
            _image_size: &str,
            _background: &str,
        ) -> ProviderResult<Vec<u8>> {
            unimplemented!()
        }
    }

    let tmp = TempDir::new().unwrap();
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let prev = std::env::current_dir().unwrap();
    let _ = std::env::set_current_dir(&repo_root);
    let captured = Arc::new(Mutex::new(Vec::new()));
    let bridge = CaptureBridge {
        prompts: captured.clone(),
    };
    let ev_path = tmp.path().join("ev.json");
    let ep = json!({
        "id": "ep-test",
        "title": "Test Story",
        "source_url": "https://reddit.com/r/nosleep/test",
        "script_final": "The mirror blinked before I did."
    });
    let res = build_episode_youtube_package_with_learnings(
        &ep,
        tmp.path(),
        &ev_path,
        "2026-12-26T10:00:00Z",
        &bridge,
        &["CTR 1.20%: lead with a concrete warning hook.".to_string()],
    )
    .await;
    let _ = std::env::set_current_dir(&prev);
    res.unwrap();

    let prompts = captured.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("| Reddit Horror Story"));
    assert!(prompts[0].contains("WINNING PATTERN:"));
    assert!(prompts[0].contains("CTR 1.20%: lead with a concrete warning hook."));
}

#[tokio::test]
async fn muse2api_flow_image_rotates_past_402_exhausted_profile_to_next_profile() {
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let tmp = TempDir::new().unwrap();
    let mut img = RgbImage::from_pixel(1344, 756, Rgb([28, 34, 42]));
    let mask = studio_media::google_flow_logo::GOOGLE_FLOW_STAR_MASK_51;
    for ly in 0..51usize {
        for lx in 0..51usize {
            let m = mask[ly * 51 + lx] as f32;
            if m > 0.0 {
                let a = (m / 77.0) * 0.30;
                let px = img.get_pixel_mut(1193 + lx as u32, 605 + ly as u32);
                for c in 0..3 {
                    px[c] = (px[c] as f32 * (1.0 - a) + 255.0 * a).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    let mut png_bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .unwrap();
    let pb = Arc::new(png_bytes);
    let seen_profiles = Arc::new(Mutex::new(Vec::<String>::new()));
    let sp = seen_profiles.clone();

    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async move {
                Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "flow-image", "profiles": ["tify", "Ava", "Nhat Minh"]},
                        {"id": "muse-image-2.0"}
                    ]
                }))
            }),
        )
        .route(
            "/v1/images/generations",
            post(move |Json(body): Json<JsonValue>| {
                let sp = sp.clone();
                async move {
                    let prof = body["profile"].as_str().unwrap_or("").to_string();
                    sp.lock().unwrap().push(prof.clone());
                    if prof == "auto" || prof == "tify" {
                        return (
                            StatusCode::PAYMENT_REQUIRED,
                            Json(json!({
                                "error": {
                                    "message": "Flow bridge: profile tify: Flow model limit reached: Nano Banana 3 đã hết lượt tạo trong ngày (còn 0 ảnh)"
                                }
                            })),
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"data": [{"url": "/v1/media/ava.png"}]})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/media/ava.png",
            get(move || {
                let pb = pb.clone();
                async move { (StatusCode::OK, (*pb).clone()) }
            }),
        );

    let base = spawn_server(app).await;
    let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        muse2api_profile: "auto".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });

    let out1 = tmp.path().join("rotated1.png");
    provider
        .generate_image_with_options("gallery wide", &[], Some("16:9"), Some("opaque"), &out1)
        .await
        .unwrap();
    let cleaned = image::open(&out1).unwrap().to_rgb8();
    let center = cleaned.get_pixel(1218, 630);
    assert!(
        center[0].abs_diff(28) <= 6 && center[1].abs_diff(34) <= 6 && center[2].abs_diff(42) <= 6,
        "expected rotated Flow image logo to be cleaned near [28,34,42], got {center:?}"
    );
    let calls_after_first = seen_profiles.lock().unwrap().clone();
    assert_eq!(calls_after_first, vec!["auto".to_string(), "Ava".to_string()]);

    // Second call skips cooled-down `tify` directly without wasting a 402 round-trip.
    let out2 = tmp.path().join("rotated2.png");
    provider
        .generate_image_with_options("gallery close", &[], Some("16:9"), Some("opaque"), &out2)
        .await
        .unwrap();
    let calls_after_second = seen_profiles.lock().unwrap().clone();
    assert_eq!(
        calls_after_second,
        vec!["auto".to_string(), "Ava".to_string(), "Ava".to_string()]
    );
}

#[tokio::test]
async fn muse2api_image_fallback_uses_configured_list_and_preserves_background() {
    let tmp = TempDir::new().unwrap();
    let seen_requests =
        Arc::new(Mutex::new(Vec::<(String, Option<String>, Option<String>)>::new()));
    let sr = seen_requests.clone();

    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async move {
                Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "flow-image", "profiles": ["tify", "Ava"]},
                        {"id": "muse-image-2.0"}
                    ]
                }))
            }),
        )
        .route(
            "/v1/images/generations",
            post(move |Json(body): Json<JsonValue>| {
                let sr = sr.clone();
                async move {
                    let model = body["model"].as_str().unwrap_or("").to_string();
                    let profile = body
                        .get("profile")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    let background = body
                        .get("background")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    sr.lock().unwrap().push((model.clone(), profile.clone(), background));
                    if model == "muse-image-2.0" {
                        return (
                            StatusCode::OK,
                            Json(json!({"data": [{"url": "/v1/media/muse2.png"}]})),
                        )
                            .into_response();
                    }
                    let pname = profile.unwrap_or_else(|| "tify".to_string());
                    let msg = format!("Flow bridge: profile {pname}: Flow model limit reached");
                    (
                        StatusCode::PAYMENT_REQUIRED,
                        Json(json!({"error": {"message": msg}})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/media/muse2.png",
            get(|| async move { (StatusCode::OK, b"MUSE2_OPAQUE_BYTES".to_vec()) }),
        );

    let base = spawn_server(app).await;
    let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        muse2api_profile: "auto".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });

    let opaque_out = tmp.path().join("opaque_bg.png");
    provider
        .generate_image_with_options(
            "snowy forest clearing",
            &[],
            Some("16:9"),
            Some("opaque"),
            &opaque_out,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&opaque_out).unwrap(), b"MUSE2_OPAQUE_BYTES");
    let trace = provider.last_model_info().unwrap();
    assert_eq!(trace.0, "muse-image-2.0");
    assert_eq!(trace.1.as_deref(), Some("flow-image"));

    // §4.1.3: transparent follows the same configured list and preserves `background`;
    // fallback models never receive the Flow `profile` field.
    let sprite_out = tmp.path().join("sprite.png");
    provider
        .generate_image_with_options(
            "character isolated",
            &[],
            Some("1:1"),
            Some("transparent"),
            &sprite_out,
        )
        .await
        .unwrap();
    let reqs = seen_requests.lock().unwrap().clone();
    assert!(reqs.iter().any(|(m, p, b)| m == "muse-image-2.0"
        && p.is_none()
        && b.as_deref() == Some("opaque")));
    assert!(
        reqs.iter().any(|(m, p, b)| m == "muse-image-2.0"
            && p.is_none()
            && b.as_deref() == Some("transparent")),
        "transparent fallback must preserve background and omit profile: {reqs:?}"
    );
}

#[tokio::test]
async fn muse2api_image_fallback_order_and_hard_error_stops_chain() {
    let tmp = TempDir::new().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s1 = seen.clone();
    let s2 = seen.clone();

    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async move {
                Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "flow-image", "profiles": ["Ava"]},
                        {"id": "muse-image-2.0"},
                        {"id": "muse-image"}
                    ]
                }))
            }),
        )
        .route(
            "/v1/images/generations",
            post(move |Json(body): Json<JsonValue>| {
                let seen = s1.clone();
                async move {
                    let model = body["model"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().push(model.clone());
                    match model.as_str() {
                        "flow-image" => (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"error": {"message": "throttled"}})),
                        )
                            .into_response(),
                        "muse-image-2.0" => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": {"message": "invalid prompt"}})),
                        )
                            .into_response(),
                        _ => (
                            StatusCode::OK,
                            Json(json!({"data": [{"url": "/v1/media/ok.png"}]})),
                        )
                            .into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1/media/ok.png",
            get(|| async move { (StatusCode::OK, b"OK".to_vec()) }),
        );

    let base = spawn_server(app).await;
    let base_for_s2 = base.clone();
    let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        muse2api_image_fallback_models: vec![
            "muse-image-2.0".to_string(),
            "muse-image".to_string(),
        ],
        muse2api_profile: "auto".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });

    // Retryable primary error -> next model; hard error on first fallback stops immediately.
    let out = tmp.path().join("out.png");
    let err = provider
        .generate_image_with_options("x", &[], Some("16:9"), Some("opaque"), &out)
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::InvalidInput { .. }), "got {err:?}");
    let calls_after_hard = seen.lock().unwrap().clone();
    assert_eq!(calls_after_hard.last().map(String::as_str), Some("muse-image-2.0"));
    assert!(calls_after_hard.iter().all(|m| m == "flow-image" || m == "muse-image-2.0"));
    assert!(!calls_after_hard.iter().any(|m| m == "muse-image"));

    // Empty fallback list disables fallback entirely (quota wait as before).
    let s2_provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base_for_s2,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_image_model: "flow-image".to_string(),
        muse2api_image_fallback_models: Vec::new(),
        muse2api_profile: "auto".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });
    let seen_before = seen.lock().unwrap().len();
    let _s2 = s2_provider;
    let _ = _s2
        .generate_image_with_options("x", &[], Some("16:9"), Some("opaque"), &out)
        .await
        .unwrap_err();
    let after = seen.lock().unwrap().clone();
    assert!(after[seen_before..]
        .iter()
        .all(|m| m == "flow-image"));
    let _ = s2;
}

#[tokio::test]
async fn router_llm_hot_swap_fallback_routes_muse_and_router_bases() {
    let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let c1 = calls.clone();
    let c2 = calls.clone();
    let muse_app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<JsonValue>| {
            let c1 = c1.clone();
            async move {
                let model = body["model"].as_str().unwrap_or("").to_string();
                c1.lock().unwrap().push(("muse".to_string(), model));
                (StatusCode::INTERNAL_SERVER_ERROR, "muse down").into_response()
            }
        }),
    );
    let router_app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<JsonValue>| {
            let c2 = c2.clone();
            async move {
                let model = body["model"].as_str().unwrap_or("").to_string();
                c2.lock().unwrap().push(("router".to_string(), model));
                (
                    StatusCode::OK,
                    Json(json!({"choices": [{"message": {"content": "ok from router"}}]})),
                )
                    .into_response()
            }
        }),
    );
    let muse_base = spawn_server(muse_app).await;
    let router_base = spawn_server(router_app).await;
    let provider = RouterLLMProvider::new(ProviderSettings {
        router_base_url: format!("{router_base}/v1"),
        router_api_key: "router-key".to_string(),
        muse_base_url: format!("{muse_base}/v1"),
        muse_api_key: "muse-key".to_string(),
        llm_model: "muse-spark".to_string(),
        llm_fallback_models: vec!["minh".to_string()],
        llm_max_retries: 1,
        llm_retry_delay_seconds: 0,
        ..ProviderSettings::default()
    });
    let out = provider
        .generate(&[ChatMessage::user("hi")])
        .await
        .unwrap();
    assert_eq!(out, "ok from router");
    let seen = calls.lock().unwrap().clone();
    assert_eq!(seen[0], ("muse".to_string(), "muse-spark".to_string()));
    assert!(seen.iter().any(|(b, m)| b == "router" && m == "minh"));
}

#[tokio::test]
async fn youtube_oauth_helpers_env_upsert_and_exchange() {
    use std::collections::BTreeMap;

    // 1. OAuth URL builder includes exact scopes, offline access, consent prompt, redirect_uri & state.
    let auth_url = build_youtube_oauth_url("client-id-123", DEFAULT_OAUTH_REDIRECT_URI, "state-abc")
        .expect("build auth url");
    assert!(auth_url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    assert!(auth_url.contains("client_id=client-id-123"));
    assert!(auth_url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A8080%2F"));
    assert!(auth_url.contains("response_type=code"));
    assert!(auth_url.contains("access_type=offline"));
    assert!(auth_url.contains("prompt=consent"));
    assert!(auth_url.contains("state=state-abc"));
    for scope in YOUTUBE_OAUTH_SCOPES {
        assert!(auth_url.contains(&urlencoding::encode(scope).into_owned()));
    }
    assert!(build_youtube_oauth_url("", DEFAULT_OAUTH_REDIRECT_URI, "state-abc").is_err());

    // 2. Atomic .env upsert creates new file, updates keys in-place, preserves comments & rejects injection.
    let tmp = TempDir::new().unwrap();
    let env_path = tmp.path().join(".env");
    let mut initial = BTreeMap::new();
    initial.insert("NIGHTMARE_YOUTUBE_CLIENT_ID".to_string(), "cid-1".to_string());
    upsert_env_file(&env_path, &initial).expect("create env");
    assert_eq!(load_env(&env_path)["NIGHTMARE_YOUTUBE_CLIENT_ID"], "cid-1");

    std::fs::write(
        &env_path,
        "\u{feff}# YouTube config\nKEEP_ME=\"hello\"\nNIGHTMARE_YOUTUBE_REFRESH_TOKEN=old-tok\n\nOTHER=123\n",
    )
    .unwrap();
    let mut updates = BTreeMap::new();
    updates.insert(
        "NIGHTMARE_YOUTUBE_REFRESH_TOKEN".to_string(),
        "new-tok-xyz".to_string(),
    );
    updates.insert(
        "NIGHTMARE_YOUTUBE_CHANNEL_ID".to_string(),
        "UC999888".to_string(),
    );
    upsert_env_file(&env_path, &updates).expect("upsert env");
    let updated_raw = std::fs::read_to_string(&env_path).unwrap();
    assert!(updated_raw.contains("# YouTube config"));
    assert!(updated_raw.contains("KEEP_ME=\"hello\""));
    assert!(updated_raw.contains("OTHER=123"));
    assert!(updated_raw.contains("NIGHTMARE_YOUTUBE_REFRESH_TOKEN=new-tok-xyz"));
    assert!(!updated_raw.contains("old-tok"));
    assert!(updated_raw.contains("NIGHTMARE_YOUTUBE_CHANNEL_ID=UC999888"));
    let loaded = load_env(&env_path);
    assert_eq!(loaded["NIGHTMARE_YOUTUBE_REFRESH_TOKEN"], "new-tok-xyz");
    assert_eq!(loaded["NIGHTMARE_YOUTUBE_CHANNEL_ID"], "UC999888");
    assert_eq!(loaded["KEEP_ME"], "hello");

    let mut bad_val = BTreeMap::new();
    bad_val.insert("NIGHTMARE_YOUTUBE_REFRESH_TOKEN".to_string(), "a\nEVIL=1".to_string());
    assert!(upsert_env_file(&env_path, &bad_val).is_err());

    let mut bad_key = BTreeMap::new();
    bad_key.insert("bad-key".to_string(), "val".to_string());
    assert!(upsert_env_file(&env_path, &bad_key).is_err());

    // A failed atomic write must leave the existing target untouched and no staging file behind.
    let blocked_parent = tmp.path().join("blocked-parent");
    std::fs::write(&blocked_parent, "not-a-directory").unwrap();
    let blocked_env = blocked_parent.join(".env");
    let mut blocked_update = BTreeMap::new();
    blocked_update.insert("NIGHTMARE_YOUTUBE_REFRESH_TOKEN".to_string(), "should-not-write".to_string());
    assert!(upsert_env_file(&blocked_env, &blocked_update).is_err());
    assert!(!tmp.path().join("blocked-parent.env").exists());

    // 3. Mock OAuth token + YouTube channels endpoints.
    let app = Router::new()
        .route(
            "/token",
            post(|body: String| async move {
                if body.contains("grant_type=authorization_code") && body.contains("code=good-code")
                {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "access_token": "acc-oauth-123",
                            "refresh_token": "ref-oauth-456",
                            "scope": "https://www.googleapis.com/auth/youtube.upload"
                        })),
                    )
                } else if body.contains("grant_type=refresh_token")
                    && body.contains("refresh_token=ref-oauth-456")
                {
                    (
                        StatusCode::OK,
                        Json(json!({ "access_token": "acc-refreshed-789" })),
                    )
                } else {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "invalid_grant", "error_description": "Token expired" })),
                    )
                }
            }),
        )
        .route(
            "/youtube/v3/channels",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer acc-oauth-123" || auth == "Bearer acc-refreshed-789" {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "items": [{
                                "id": "UC12345",
                                "snippet": { "title": "Mr. Kane's Horror Stories" }
                            }]
                        })),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "bad token" })))
                }
            }),
        );
    let base = spawn_server(app).await;

    let ex = exchange_oauth_code(
        "cid-1",
        "csec-1",
        "good-code",
        DEFAULT_OAUTH_REDIRECT_URI,
        Some(&format!("{base}/token")),
    )
    .await
    .expect("exchange code");
    assert_eq!(ex.access_token, "acc-oauth-123");
    assert_eq!(ex.refresh_token.as_deref(), Some("ref-oauth-456"));
    let dbg = format!("{ex:?}");
    assert!(!dbg.contains("acc-oauth-123"));
    assert!(!dbg.contains("ref-oauth-456"));

    let ch = fetch_authenticated_channel(&ex.access_token, Some(&format!("{base}/youtube/v3")))
        .await
        .expect("fetch channel");
    assert_eq!(ch.channel_id, "UC12345");
    assert_eq!(ch.channel_title, "Mr. Kane's Horror Stories");

    let mut verify_env = BTreeMap::new();
    verify_env.insert("NIGHTMARE_YOUTUBE_CLIENT_ID".to_string(), "cid-1".to_string());
    verify_env.insert("NIGHTMARE_YOUTUBE_CLIENT_SECRET".to_string(), "csec-1".to_string());
    verify_env.insert("NIGHTMARE_YOUTUBE_REFRESH_TOKEN".to_string(), "ref-oauth-456".to_string());
    let verified = verify_youtube_oauth(
        &verify_env,
        Some(&format!("{base}/token")),
        Some(&format!("{base}/youtube/v3")),
    )
    .await
    .expect("verify ok");
    assert_eq!(verified.channel_id, "UC12345");

    verify_env.insert("NIGHTMARE_YOUTUBE_REFRESH_TOKEN".to_string(), "expired".to_string());
    let err = verify_youtube_oauth(
        &verify_env,
        Some(&format!("{base}/token")),
        Some(&format!("{base}/youtube/v3")),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("invalid_grant"));
}

#[tokio::test]
async fn muse2api_flow_video_sends_auto_profile_even_when_admin_profiles_lists_ava_first() {
    use axum::extract::Path as AxumPath;
    let tmp = TempDir::new().unwrap();
    let ref_img = tmp.path().join("ref.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
        .save(&ref_img)
        .unwrap();

    let seen_profiles = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let sp = seen_profiles.clone();
    let app = Router::new()
        .route(
            "/admin/flow/profiles",
            get(|| async move {
                Json(json!({
                    "profiles": [
                        {
                            "name": "Ava",
                            "selected": true,
                            "isDefault": false,
                            "missing": false,
                            "credits": 50,
                            "credits_limit": 50,
                            "credits_reset_at": 1893456000
                        },
                        {
                            "name": "dreamlikeastar1997",
                            "selected": true,
                            "isDefault": false,
                            "missing": false,
                            "credits": 50,
                            "credits_limit": 50,
                            "credits_reset_at": 1893456100
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/videos",
            post(move |Json(body): Json<JsonValue>| {
                let sp = sp.clone();
                async move {
                    let prof = body
                        .get("profile")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    sp.lock().unwrap().push(prof.clone());
                    if prof.as_deref() == Some("Ava") {
                        return (
                            StatusCode::PAYMENT_REQUIRED,
                            Json(json!({"error": {"code": "no_credits", "message": "no_credits"}})),
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"task_id": "vid-ok", "status": "queued"})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/videos/{task_id}",
            get(|AxumPath(_id): AxumPath<String>| async move {
                Json(json!({
                    "id": "vid-ok",
                    "status": "completed",
                    "video": {"url": "/v1/media/ok.mp4"}
                }))
            }),
        )
        .route(
            "/v1/media/{name}",
            get(|AxumPath(_name): AxumPath<String>| async move {
                (StatusCode::OK, b"AUTO_OK_MP4".to_vec())
            }),
        );

    let base = spawn_server(app).await;
    for (idx, prof_cfg) in ["", "auto"].into_iter().enumerate() {
        let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
            media_mode: "muse2api".to_string(),
            muse2api_url: base.clone(),
            muse2api_api_key: "flow-key".to_string(),
            muse2api_video_model: "flow-video".to_string(),
            muse2api_video_resolution: "720p".to_string(),
            muse2api_profile: prof_cfg.to_string(),
            muse2api_poll_interval_seconds: 0.05,
            muse2api_video_timeout_seconds: 15,
            ..CanvasCDPSettings::default()
        });
        let out = tmp.path().join(format!("auto_{idx}.mp4"));
        provider
            .generate_video(&ref_img, "slow camera pan", &out, Some(6))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"AUTO_OK_MP4");
    }

    let seen = seen_profiles.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![Some("auto".to_string()), Some("auto".to_string())],
        "expected both empty and 'auto' configs to send profile='auto' without pinning Ava"
    );
}

#[tokio::test]
async fn muse2api_flow_video_auto_402_no_credits_returns_quota_wait_with_reset_time() {
    let tmp = TempDir::new().unwrap();
    let ref_img = tmp.path().join("ref.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
        .save(&ref_img)
        .unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let reset_ava = now + 300;
    let reset_dream = now + 600;
    let seen_profiles = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let sp = seen_profiles.clone();
    let app = Router::new()
        .route(
            "/admin/flow/profiles",
            get(move || async move {
                Json(json!({
                    "profiles": [
                        {
                            "name": "Ava",
                            "selected": true,
                            "isDefault": false,
                            "missing": false,
                            "credits": 5,
                            "credits_limit": 5,
                            "credits_reset_at": reset_ava
                        },
                        {
                            "name": "dreamlikeastar1997",
                            "selected": true,
                            "isDefault": false,
                            "missing": false,
                            "credits": 0,
                            "credits_limit": 50,
                            "credits_reset_at": reset_dream
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/videos",
            post(move |Json(body): Json<JsonValue>| {
                let sp = sp.clone();
                async move {
                    let prof = body
                        .get("profile")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    sp.lock().unwrap().push(prof);
                    (
                        StatusCode::PAYMENT_REQUIRED,
                        Json(json!({"error": {"code": "no_credits", "message": "no_credits"}})),
                    )
                        .into_response()
                }
            }),
        );

    let base = spawn_server(app).await;
    let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_video_model: "flow-video".to_string(),
        muse2api_video_resolution: "720p".to_string(),
        muse2api_profile: String::new(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });
    let out = tmp.path().join("exhausted.mp4");
    let err = provider
        .generate_video(&ref_img, "slow push in", &out, Some(6))
        .await
        .unwrap_err();

    let seen = seen_profiles.lock().unwrap().clone();
    assert_eq!(seen, vec![Some("auto".to_string())]);
    let expected_ts = reset_dream + studio_providers::media::flow_quota_margin_seconds();
    match err {
        ProviderError::QuotaExceeded { retry_at, .. } => {
            assert_eq!(retry_at, Some(expected_ts));
        }
        other => panic!("expected QuotaExceeded with retry_at={expected_ts}, got {other:?}"),
    }
}

#[tokio::test]
async fn muse2api_flow_video_pinned_profile_402_no_credits_does_not_rotate() {
    use axum::extract::Path as AxumPath;
    let tmp = TempDir::new().unwrap();
    let ref_img = tmp.path().join("ref.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
        .save(&ref_img)
        .unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let reset_ava = now + 300;
    let reset_dream = now + 600;
    let seen_profiles = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let sp = seen_profiles.clone();
    let app = Router::new()
        .route(
            "/admin/flow/profiles",
            get(move || async move {
                Json(json!({
                    "profiles": [
                        {
                            "name": "Ava",
                            "selected": true,
                            "isDefault": false,
                            "missing": false,
                            "credits": 5,
                            "credits_limit": 5,
                            "credits_reset_at": reset_ava
                        },
                        {
                            "name": "dreamlikeastar1997",
                            "selected": true,
                            "isDefault": false,
                            "missing": false,
                            "credits": 50,
                            "credits_limit": 50,
                            "credits_reset_at": reset_dream
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/videos",
            post(move |Json(body): Json<JsonValue>| {
                let sp = sp.clone();
                async move {
                    let prof = body
                        .get("profile")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    sp.lock().unwrap().push(prof.clone());
                    if prof.as_deref() == Some("Ava") {
                        return (
                            StatusCode::PAYMENT_REQUIRED,
                            Json(json!({"error": {"code": "no_credits", "message": "no_credits"}})),
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"task_id": "vid-ok", "status": "queued"})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/videos/{task_id}",
            get(|AxumPath(_id): AxumPath<String>| async move {
                Json(json!({
                    "id": "vid-ok",
                    "status": "completed",
                    "video": {"url": "/v1/media/ok.mp4"}
                }))
            }),
        )
        .route(
            "/v1/media/{name}",
            get(|AxumPath(_name): AxumPath<String>| async move {
                (StatusCode::OK, b"OK_MP4".to_vec())
            }),
        );

    let base = spawn_server(app).await;
    let provider = Muse2ApiMediaProvider::new(CanvasCDPSettings {
        media_mode: "muse2api".to_string(),
        muse2api_url: base,
        muse2api_api_key: "flow-key".to_string(),
        muse2api_video_model: "flow-video".to_string(),
        muse2api_video_resolution: "720p".to_string(),
        muse2api_profile: "Ava".to_string(),
        muse2api_poll_interval_seconds: 0.05,
        muse2api_video_timeout_seconds: 15,
        ..CanvasCDPSettings::default()
    });
    let out = tmp.path().join("pinned.mp4");
    let err = provider
        .generate_video(&ref_img, "slow push in", &out, Some(6))
        .await
        .unwrap_err();

    let seen = seen_profiles.lock().unwrap().clone();
    assert_eq!(seen, vec![Some("Ava".to_string())]);
    let expected_ts = reset_ava + studio_providers::media::flow_quota_margin_seconds();
    match err {
        ProviderError::QuotaExceeded { retry_at, .. } => {
            assert_eq!(retry_at, Some(expected_ts));
        }
        other => panic!("expected QuotaExceeded with retry_at={expected_ts}, got {other:?}"),
    }
}

#[allow(dead_code)]
fn _unused_story(_: SourceStory) {}
