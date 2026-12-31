use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use studio_core::domain::EpisodeStatus;
use studio_db::StudioRepository;
use studio_pipeline::{EpisodeProductionService, JobRunner};
use tempfile::TempDir;

// Process env vars are global; serialize every test in this binary that touches them.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn repo_config_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config")
}

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn new() -> Self {
        Self { saved: Vec::new() }
    }

    fn set(&mut self, key: &str, value: &str) {
        self.remember(key);
        unsafe { std::env::set_var(key, value) };
    }

    fn remove(&mut self, key: &str) {
        self.remember(key);
        unsafe { std::env::remove_var(key) };
    }

    fn remember(&mut self, key: &str) {
        if !self.saved.iter().any(|(k, _)| k == key) {
            self.saved.push((key.to_string(), std::env::var(key).ok()));
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.iter().rev() {
            match value {
                Some(v) => unsafe { std::env::set_var(key, v) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }
}

fn open_temp_repo() -> (TempDir, StudioRepository) {
    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("studio.db");
    let repo = StudioRepository::open(&db_path).expect("open temp repo");
    (dir, repo)
}

fn awaiting_final_review_episode(repo: &StudioRepository) -> String {
    let proj = repo
        .create_project("Nightmare", "Horror series", "Victor Kane brand bible")
        .expect("project");
    let pid = proj["id"].as_str().expect("pid").to_string();
    let ep = repo
        .create_episode(
            &pid,
            "The Whispering Cellar",
            &format!("https://reddit.com/r/nosleep/{}", uuid::Uuid::new_v4()),
            "A man heard knocking beneath the cellar stairs at 3 AM.",
            "flow",
        )
        .expect("episode");
    let eid = ep["id"].as_str().expect("eid").to_string();
    repo.update_episode_storyboard(
        &eid,
        &json!([{ "number": 1, "narration": "The knocking came from below." }]),
    )
    .expect("storyboard");
    repo.update_episode_status(&eid, "awaiting_final_review")
        .expect("status");
    repo.add_activity(&eid, "quality_gate", "pre-existing gate pass")
        .expect("activity");
    eid
}

fn service_with_config(
    repo: &StudioRepository,
    tmp: &TempDir,
) -> (EpisodeProductionService, PathBuf) {
    let outputs = tmp.path().join("outputs");
    let runner = JobRunner::new(repo.clone())
        .with_config_dir(repo_config_dir())
        .with_outputs_root(outputs.clone());
    (
        EpisodeProductionService::new(repo.clone(), runner, None),
        outputs,
    )
}

fn write_valid_package_and_master(out_dir: &Path) {
    std::fs::create_dir_all(out_dir.join("clips")).expect("out dir");
    std::fs::write(
        out_dir.join("final_master_with_voiceover.mp4"),
        vec![0xAAu8; 4096],
    )
    .expect("master");
    std::fs::write(
        out_dir.join("youtube_package.json"),
        json!({
            "title_a": "The Whispering Cellar",
            "description": "A dark story from beneath the floors.",
            "tags": ["horror", "nosleep"]
        })
        .to_string(),
    )
    .expect("pkg");
    std::fs::write(out_dir.join("thumbnail_a.jpg"), vec![0xFFu8; 128]).expect("thumb");
    std::fs::write(out_dir.join("clips/scene-001.mp4"), vec![0x11u8; 256]).expect("clip");
}

struct MockYoutube {
    base: String,
    requests: Arc<Mutex<Vec<(String, String, String)>>>,
}

fn spawn_mock_youtube() -> MockYoutube {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://{addr}");
    let base_for_thread = base.clone();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let req_for_thread = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let base = base_for_thread.clone();
            let req_log = Arc::clone(&req_for_thread);
            std::thread::spawn(move || {
                let mut buf: Vec<u8> = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                let body_start = header_end + 4;
                while buf.len() < body_start + content_len {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(
                    &buf[body_start..(body_start + content_len).min(buf.len())],
                )
                .to_string();
                let mut parts = head.lines().next().unwrap_or("").split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let target = parts.next().unwrap_or("").to_string();
                let path = target.split('?').next().unwrap_or("").to_string();
                req_log
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.clone(), body));

                let (status, extra, resp_body) = if method == "GET" && path == "/youtube/v3/channels" {
                    ("200 OK", String::new(), r#"{"items":[]}"#.to_string())
                } else if method == "POST" && path == "/upload/youtube/v3/videos" {
                    (
                        "200 OK",
                        format!("Location: {base}/resumable/session-1\r\n"),
                        String::new(),
                    )
                } else if method == "PUT" && path == "/resumable/session-1" {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"id":"yt-test-123"}"#.to_string(),
                    )
                } else if method == "POST" && path == "/upload/youtube/v3/thumbnails/set" {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"items":[]}"#.to_string(),
                    )
                } else {
                    ("404 Not Found", String::new(), r#"{"error":"not found"}"#.to_string())
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    MockYoutube { base, requests }
}

#[tokio::test]
async fn auto_publish_enabled_publishes_private_with_publish_at() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mock = spawn_mock_youtube();
    let mut env = EnvGuard::new();
    env.set("NIGHTMARE_YOUTUBE_REFRESH_TOKEN", "dummy-refresh");
    env.set("NIGHTMARE_YOUTUBE_ACCESS_TOKEN", "dummy-access");
    env.set(
        "NIGHTMARE_YOUTUBE_API_BASE",
        &format!("{}/youtube/v3", mock.base),
    );
    env.set(
        "NIGHTMARE_YOUTUBE_UPLOAD_BASE",
        &format!("{}/upload/youtube/v3", mock.base),
    );
    env.remove("NIGHTMARE_YOUTUBE_AUTO_PUBLISH");
    env.remove("MUSE2API_KEY");
    env.remove("GEMINI_API_KEY");

    let (tmp, repo) = open_temp_repo();
    let eid = awaiting_final_review_episode(&repo);
    let (service, outputs) = service_with_config(&repo, &tmp);
    let out_dir = outputs.join(&eid);
    write_valid_package_and_master(&out_dir);

    let result = service.resume(&eid, true).await.expect("resume succeeds");
    assert_eq!(result["status"], EpisodeStatus::Published.as_str());

    let publication: Value = serde_json::from_str(
        &std::fs::read_to_string(out_dir.join("youtube_publication.json")).expect("receipt file"),
    )
    .expect("receipt json");
    assert_eq!(publication["youtube_video_id"], json!("yt-test-123"));
    let publish_at = publication["publish_at"].as_str().expect("publish_at scheduled");
    // 17:00 Asia/Ho_Chi_Minh (UTC+7) == 10:00 UTC.
    assert!(
        publish_at.contains("T10:00:00"),
        "publish_at must be 17:00 VN (10:00 UTC): {publish_at}"
    );

    let requests = mock.requests.lock().unwrap().clone();
    let init_body = requests
        .iter()
        .find(|(m, p, _)| m == "POST" && p == "/upload/youtube/v3/videos")
        .map(|(_, _, b)| b.clone())
        .expect("upload init request");
    let meta: Value = serde_json::from_str(&init_body).expect("metadata json");
    assert_eq!(meta["status"]["privacyStatus"], json!("private"));
    assert_eq!(meta["status"]["publishAt"], json!(publish_at));

    let jobs = repo.list_jobs(&eid).expect("jobs");
    assert!(jobs
        .iter()
        .any(|j| j["kind"] == "publish" && j["status"] == "completed"));
    let final_approval = repo
        .list_reviews(&eid)
        .expect("reviews")
        .into_iter()
        .any(|r| r["gate"] == "final" && r["decision"] == "approved");
    assert!(final_approval, "approve_all must record final approval");
}

#[tokio::test]
async fn package_preparation_error_returns_err_when_auto_publish_enabled() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut env = EnvGuard::new();
    env.set("NIGHTMARE_YOUTUBE_REFRESH_TOKEN", "dummy-refresh");
    env.remove("NIGHTMARE_YOUTUBE_AUTO_PUBLISH");
    env.set("MUSE2API_KEY", "dummy-key");
    env.remove("GEMINI_API_KEY");

    let (tmp, repo) = open_temp_repo();
    let eid = awaiting_final_review_episode(&repo);
    let (service, outputs) = service_with_config(&repo, &tmp);
    let out_dir = outputs.join(&eid);
    std::fs::create_dir_all(&out_dir).expect("out dir");
    std::fs::write(out_dir.join("final_master_with_voiceover.mp4"), vec![1u8; 128]).expect("master");
    std::fs::write(
        out_dir.join("story_alignment.json"),
        json!({"scenes":[{"narration":"Hi","start_time":0.0,"end_time":1.0}]}).to_string(),
    )
    .expect("alignment");
    // Make the SRT write fail deterministically before any network/bridge call.
    std::fs::create_dir_all(out_dir.join("subtitles.srt")).expect("srt dir");

    let err = service
        .resume(&eid, true)
        .await
        .expect_err("package failure must propagate");
    assert!(
        err.to_string().contains("SEO/Thumbnail"),
        "unexpected error: {err}"
    );
    let activities = repo.list_activity(&eid).expect("activity");
    assert!(activities
        .iter()
        .any(|a| a["level"] == "packaging"
            && a["message"].as_str().unwrap_or("").contains("lỗi")));
    let ep = repo.get_episode(&eid).expect("ep").expect("ep");
    assert_eq!(ep["status"], "awaiting_final_review");
}

#[tokio::test]
async fn publish_job_error_returns_err_instead_of_ok() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut env = EnvGuard::new();
    env.set("NIGHTMARE_YOUTUBE_REFRESH_TOKEN", "dummy-refresh");
    env.remove("NIGHTMARE_YOUTUBE_AUTO_PUBLISH");
    env.remove("MUSE2API_KEY");
    env.remove("GEMINI_API_KEY");

    let (tmp, repo) = open_temp_repo();
    let eid = awaiting_final_review_episode(&repo);
    let (service, outputs) = service_with_config(&repo, &tmp);
    let out_dir = outputs.join(&eid);
    std::fs::create_dir_all(out_dir.join("clips")).expect("out dir");
    std::fs::write(out_dir.join("final_master_with_voiceover.mp4"), vec![1u8; 256]).expect("master");
    std::fs::write(out_dir.join("clips/scene-001.mp4"), vec![1u8; 64]).expect("clip");
    std::fs::write(
        out_dir.join("story_alignment.json"),
        json!({"scenes":[{"narration":"Hi","start_time":0.0,"end_time":1.0}]}).to_string(),
    )
    .expect("alignment");
    std::fs::create_dir_all(out_dir.join("subtitles.srt")).expect("srt dir");

    let err = service
        .resume(&eid, true)
        .await
        .expect_err("publish job failure must propagate as Err");
    assert!(
        err.to_string().contains("publish job failed"),
        "unexpected error: {err}"
    );
    let ep = repo.get_episode(&eid).expect("ep").expect("ep");
    assert_eq!(ep["status"], "final_approved");
    let jobs = repo.list_jobs(&eid).expect("jobs");
    assert!(jobs
        .iter()
        .any(|j| j["kind"] == "publish" && j["status"] == "failed"));
    // A failed run is retryable: final_approved + auto-publish still tries publish again.
    let second = service.resume(&eid, true).await;
    assert!(second.is_err(), "retry should also surface publish failure");
}

#[tokio::test]
async fn auto_publish_disabled_ends_at_final_approved_without_publish() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut env = EnvGuard::new();
    env.set("NIGHTMARE_YOUTUBE_REFRESH_TOKEN", "dummy-refresh");
    env.set("NIGHTMARE_YOUTUBE_AUTO_PUBLISH", "0");
    env.remove("MUSE2API_KEY");
    env.remove("GEMINI_API_KEY");

    let (tmp, repo) = open_temp_repo();
    let eid = awaiting_final_review_episode(&repo);
    let (service, _outputs) = service_with_config(&repo, &tmp);

    let result = service.resume(&eid, true).await.expect("resume succeeds");
    assert_eq!(result["status"], EpisodeStatus::FinalApproved.as_str());
    let jobs = repo.list_jobs(&eid).expect("jobs");
    assert!(
        !jobs.iter().any(|j| j["kind"] == "publish"),
        "publish must not run when auto-publish disabled: {jobs:?}"
    );
}

#[tokio::test]
async fn missing_refresh_token_ends_at_final_approved_without_publish() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut env = EnvGuard::new();
    env.remove("NIGHTMARE_YOUTUBE_REFRESH_TOKEN");
    env.remove("NIGHTMARE_YOUTUBE_AUTO_PUBLISH");
    env.remove("MUSE2API_KEY");
    env.remove("GEMINI_API_KEY");

    let (tmp, repo) = open_temp_repo();
    let eid = awaiting_final_review_episode(&repo);
    let (service, _outputs) = service_with_config(&repo, &tmp);

    let result = service.resume(&eid, true).await.expect("resume succeeds");
    assert_eq!(result["status"], EpisodeStatus::FinalApproved.as_str());
    let jobs = repo.list_jobs(&eid).expect("jobs");
    assert!(
        !jobs.iter().any(|j| j["kind"] == "publish"),
        "publish must not run without refresh token: {jobs:?}"
    );
}
