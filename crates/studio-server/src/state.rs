//! Shared Axum application state, configuration defaults, and episode/media helpers.

use crate::error::{ApiError, ApiResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use studio_acp::{AcpSessionManager, DEFAULT_MCP_URL};
use studio_core::domain::utc_now_py_iso;
use studio_db::StudioRepository;
use studio_pipeline::{EpisodeProductionService, JobRunner};
use studio_providers::audio::AudioSettings;
use studio_providers::capabilities::StudioCapabilities;
use studio_providers::contracts::SourceProvider;
use studio_providers::discovery::{
    EgoBrowserSourceProvider, FallbackSourceProvider, RedditSourceProvider,
};
use studio_providers::llm::{public_provider_status, ProviderSettings};
use studio_providers::media::{public_media_status, CanvasCDPSettings};
use studio_providers::youtube::{
    load_env, safe_episode_output_dir, DEFAULT_OAUTH_REDIRECT_PORT, DEFAULT_OAUTH_REDIRECT_URI,
};
use tokio::sync::{Mutex, RwLock};

/// Default SSE polling interval (seconds), matching `NIGHTMARE_SSE_POLL_SECONDS`.
pub const DEFAULT_SSE_POLL_SECONDS: f64 = 2.0;
/// Default SSE heartbeat comment interval (seconds), matching `NIGHTMARE_SSE_HEARTBEAT_SECONDS`.
pub const DEFAULT_SSE_HEARTBEAT_SECONDS: f64 = 15.0;

/// Status snapshot for the background YouTube Analytics Watchdog loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchdogState {
    pub auto_enabled: bool,
    pub interval_minutes: u64,
    pub last_scan_at: Option<String>,
    pub last_checked_count: u64,
    pub last_error: String,
}

impl WatchdogState {
    pub fn from_env() -> Self {
        let explicit = std::env::var("NIGHTMARE_WATCHDOG_ENABLED")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase());
        let yt_ready = std::env::var("NIGHTMARE_YOUTUBE_REFRESH_TOKEN")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let enabled = match explicit.as_deref() {
            Some("0" | "false" | "no" | "off") => false,
            Some("1" | "true" | "yes" | "on") => true,
            _ => yt_ready,
        };
        Self {
            auto_enabled: enabled,
            interval_minutes: 60,
            last_scan_at: None,
            last_checked_count: 0,
            last_error: String::new(),
        }
    }
}

/// Public status snapshot for the background stalled-episode recovery worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryState {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub last_scan_at: Option<String>,
    pub last_action: Option<Value>,
    pub last_error: String,
}

impl RecoveryState {
    pub fn from_env() -> Self {
        let enabled = match std::env::var("NIGHTMARE_RECOVERY_WORKER_ENABLED") {
            Ok(raw) => !matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            ),
            Err(_) => true,
        };
        let interval_seconds = std::env::var("NIGHTMARE_RECOVERY_WORKER_INTERVAL_SECONDS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(300)
            .max(5);
        Self {
            enabled,
            interval_seconds,
            last_scan_at: None,
            last_action: None,
            last_error: String::new(),
        }
    }
}

/// Normalize a production mode string into one of the three independent pipeline lanes.
pub fn normalize_pipeline_mode(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "code" => "code",
        "gemini" => "gemini",
        _ => "flow",
    }
}

/// Held pipeline guard for a single production mode lane (`flow`, `code`, or `gemini`).
/// Dropping the lease clears that mode's owner and releases only that mode's mutex.
pub struct PipelineLease {
    mode: String,
    _guard: tokio::sync::OwnedMutexGuard<()>,
    owners: Arc<std::sync::Mutex<HashMap<String, String>>>,
}

impl PipelineLease {
    pub fn mode(&self) -> &str {
        &self.mode
    }

    pub fn set_episode(&self, episode_id: &str) {
        let trimmed = episode_id.trim();
        if let Ok(mut map) = self.owners.lock() {
            if trimmed.is_empty() {
                map.remove(&self.mode);
            } else {
                map.insert(self.mode.clone(), trimmed.to_string());
            }
        }
    }
}

impl Drop for PipelineLease {
    fn drop(&mut self) {
        if let Ok(mut map) = self.owners.lock() {
            map.remove(&self.mode);
        }
    }
}

/// Public status snapshot for the 1-click YouTube OAuth2 Re-Auth session (zero secrets!).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YouTubeOAuthSession {
    pub session_status: String,
    pub auth_url: Option<String>,
    pub redirect_uri: String,
    pub channel_id: Option<String>,
    pub channel_title: Option<String>,
    pub token_valid: Option<bool>,
    pub last_verified_at: Option<String>,
    pub updated_at: Option<String>,
    pub expires_at: Option<String>,
    pub error: String,
}

impl Default for YouTubeOAuthSession {
    fn default() -> Self {
        Self {
            session_status: "idle".to_string(),
            auth_url: None,
            redirect_uri: DEFAULT_OAUTH_REDIRECT_URI.to_string(),
            channel_id: None,
            channel_title: None,
            token_valid: None,
            last_verified_at: None,
            updated_at: None,
            expires_at: None,
            error: String::new(),
        }
    }
}

/// Shared state passed to every Axum route handler.
#[derive(Clone)]
pub struct AppState {
    pub repository: StudioRepository,
    pub runner: JobRunner,
    pub production: EpisodeProductionService,
    pub source_provider: Arc<dyn SourceProvider>,
    pub acp_manager: AcpSessionManager,
    pub provider_settings: ProviderSettings,
    pub media_settings: CanvasCDPSettings,
    pub audio_settings: AudioSettings,
    pub repo_root: PathBuf,
    pub outputs_root: PathBuf,
    pub music_dir: PathBuf,
    pub templates_dir: PathBuf,
    pub config_dir: PathBuf,
    pub evidence_path: PathBuf,
    pub benchmarks_path: PathBuf,
    pub env_path: PathBuf,
    pub static_dir: PathBuf,
    pub youtube_tasks: Arc<RwLock<HashMap<String, Value>>>,
    pub youtube_oauth: Arc<RwLock<YouTubeOAuthSession>>,
    pub youtube_oauth_cancel: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    pub youtube_oauth_callback_port: u16,
    pub youtube_token_url: Option<String>,
    pub youtube_api_base: Option<String>,
    pub watchdog_state: Arc<RwLock<WatchdogState>>,
    pub episode_write_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Per-mode pipeline guards (`flow`, `code`, `gemini`) so Mode A never waits on Mode C or B.
    pub mode_pipeline_guards: Arc<HashMap<String, Arc<Mutex<()>>>>,
    /// Episode id currently owning each mode lane (updated by `PipelineLease`).
    pub mode_pipeline_owners: Arc<std::sync::Mutex<HashMap<String, String>>>,
    pub recovery_state: Arc<RwLock<RecoveryState>>,
    pub sse_poll_seconds: f64,
    pub sse_heartbeat_seconds: f64,
}

impl AppState {
    /// Build `AppState` rooted at `repo_root` with caller-supplied dependencies.
    /// Ideal for both custom production wiring and isolated `TempDir` tests.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        repository: StudioRepository,
        runner: JobRunner,
        production: EpisodeProductionService,
        source_provider: Arc<dyn SourceProvider>,
        acp_manager: AcpSessionManager,
        repo_root: PathBuf,
        data_root: PathBuf,
        config_dir: PathBuf,
    ) -> Self {
        let outputs_root = data_root.join("outputs");
        let music_dir = repo_root.join("assets").join("music");
        let templates_dir = repo_root.join("templates").join("mode_b");
        let evidence_path = data_root.join("youtube_seo_evidence.json");
        let benchmarks_path = data_root.join("youtube_benchmarks.json");
        let env_path = repo_root.join(".env");
        let static_dir = repo_root.join("app").join("static");
        Self {
            repository,
            runner,
            production,
            source_provider,
            acp_manager,
            provider_settings: ProviderSettings::default(),
            media_settings: CanvasCDPSettings::default(),
            audio_settings: AudioSettings::default(),
            repo_root,
            outputs_root,
            music_dir,
            templates_dir,
            config_dir,
            evidence_path,
            benchmarks_path,
            env_path,
            static_dir,
            youtube_tasks: Arc::new(RwLock::new(HashMap::new())),
            youtube_oauth: Arc::new(RwLock::new(YouTubeOAuthSession::default())),
            youtube_oauth_cancel: Arc::new(Mutex::new(None)),
            youtube_oauth_callback_port: DEFAULT_OAUTH_REDIRECT_PORT,
            youtube_token_url: None,
            youtube_api_base: None,
            watchdog_state: Arc::new(RwLock::new(WatchdogState::from_env())),
            episode_write_locks: Arc::new(Mutex::new(HashMap::new())),
            mode_pipeline_guards: Arc::new(
                ["flow", "code", "gemini"]
                    .into_iter()
                    .map(|m| (m.to_string(), Arc::new(Mutex::new(()))))
                    .collect(),
            ),
            mode_pipeline_owners: Arc::new(std::sync::Mutex::new(HashMap::new())),
            recovery_state: Arc::new(RwLock::new(RecoveryState::from_env())),
            sse_poll_seconds: read_env_f64("NIGHTMARE_SSE_POLL_SECONDS", DEFAULT_SSE_POLL_SECONDS)
                .max(0.25),
            sse_heartbeat_seconds: read_env_f64(
                "NIGHTMARE_SSE_HEARTBEAT_SECONDS",
                DEFAULT_SSE_HEARTBEAT_SECONDS,
            )
            .max(2.0),
        }
    }

    /// Construct production `AppState` from environment variables matching `app/main.py::create_app`.
    pub fn from_env(
        database_path: Option<&Path>,
        repo_root_override: Option<&Path>,
    ) -> ApiResult<Self> {
        let repo_root = repo_root_override
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let db_path = database_path
            .map(Path::to_path_buf)
            .or_else(|| {
                std::env::var("NIGHTMARE_STUDIO_DB")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| repo_root.join("data").join("studio.db"));
        let data_root = db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| repo_root.join("data"));
        let config_dir = std::env::var("NIGHTMARE_CONFIG_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root.join("config"));

        let repository = StudioRepository::open(&db_path)?;
        let provider_settings = ProviderSettings::from_environment();
        let media_settings = CanvasCDPSettings::from_environment();
        let audio_settings = AudioSettings::from_environment();

        let caps = StudioCapabilities::from_environment(Some(&config_dir));
        let runner = JobRunner::new(repository.clone())
            .with_outputs_root(data_root.join("outputs"))
            .with_config_dir(config_dir.clone())
            .with_templates_dir(repo_root.join("templates").join("mode_b"))
            .with_capabilities(caps);

        let production = EpisodeProductionService::new(repository.clone(), runner.clone(), None);
        let source_provider: Arc<dyn SourceProvider> = Arc::new(FallbackSourceProvider::new(vec![
            Arc::new(EgoBrowserSourceProvider::default()),
            Arc::new(RedditSourceProvider::new()),
        ]));
        let mcp_url = std::env::var("NIGHTMARE_MCP_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MCP_URL.to_string());
        let acp_manager = AcpSessionManager::new(repository.clone(), &repo_root, mcp_url);

        let mut state = Self::new(
            repository,
            runner,
            production,
            source_provider,
            acp_manager,
            repo_root,
            data_root,
            config_dir,
        );
        state.provider_settings = provider_settings;
        state.media_settings = media_settings;
        state.audio_settings = audio_settings;
        Ok(state)
    }

    pub fn with_source_provider(mut self, provider: Arc<dyn SourceProvider>) -> Self {
        self.source_provider = provider;
        self
    }

    pub fn with_sse_intervals(mut self, poll_seconds: f64, heartbeat_seconds: f64) -> Self {
        self.sse_poll_seconds = poll_seconds.max(0.05);
        self.sse_heartbeat_seconds = heartbeat_seconds.max(0.05);
        self
    }

    pub fn with_music_dir(mut self, music_dir: PathBuf) -> Self {
        self.music_dir = music_dir;
        self
    }

    pub fn with_templates_dir(mut self, templates_dir: PathBuf) -> Self {
        self.templates_dir = templates_dir;
        self
    }

    pub fn with_static_dir(mut self, static_dir: PathBuf) -> Self {
        self.static_dir = static_dir;
        self
    }

    pub fn with_provider_settings(mut self, settings: ProviderSettings) -> Self {
        self.provider_settings = settings;
        self
    }

    pub fn with_media_settings(mut self, settings: CanvasCDPSettings) -> Self {
        self.media_settings = settings;
        self
    }

    pub fn with_audio_settings(mut self, settings: AudioSettings) -> Self {
        self.audio_settings = settings;
        self
    }

    pub fn with_youtube_oauth_endpoints(
        mut self,
        callback_port: u16,
        token_url: Option<String>,
        api_base: Option<String>,
    ) -> Self {
        self.youtube_oauth_callback_port = callback_port;
        self.youtube_token_url = token_url;
        self.youtube_api_base = api_base;
        self
    }

    pub fn data_root(&self) -> PathBuf {
        self.repository
            .database_path()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| self.outputs_root.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.repo_root.join("data"))
    }

    /// Return the per-episode async write mutex serializing `storyboard_json` updates.
    pub async fn episode_write_lock(&self, episode_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self.episode_write_locks.lock().await;
        Arc::clone(
            guard
                .entry(episode_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Fetch an episode by id or return HTTP `404`.
    pub fn episode_or_404(&self, episode_id: &str) -> ApiResult<Value> {
        self.repository
            .get_episode(episode_id)?
            .ok_or_else(|| ApiError::not_found("Episode not found"))
    }

    /// Pick the preferred project id (favoring "victor kane", falling back to first project).
    pub fn preferred_project_id(&self, projects: &[Value], requested: Option<&str>) -> String {
        if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            return req.to_string();
        }
        for project in projects {
            let name = project
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if name.contains("victor kane") {
                if let Some(id) = project.get("id").and_then(Value::as_str) {
                    return id.to_string();
                }
            }
        }
        projects
            .first()
            .and_then(|p| p.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    /// Return the default project id for Mode C creation, auto-creating `"Night Shift"` if empty.
    pub fn default_project_id(&self) -> ApiResult<String> {
        let projects = self.repository.list_projects()?;
        if projects.is_empty() {
            let created =
                self.repository
                    .create_project("Night Shift", "Automated horror production", "")?;
            return Ok(created
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string());
        }
        Ok(self.preferred_project_id(&projects, None))
    }

    /// Try to take the pipeline guard for a single mode lane (`flow`, `code`, or `gemini`).
    /// Returns `None` only when another pipeline in the SAME mode holds that lane.
    pub fn try_lock_pipeline_for_mode(&self, mode: &str, episode_id: &str) -> Option<PipelineLease> {
        let key = normalize_pipeline_mode(mode);
        let guard_arc = self.mode_pipeline_guards.get(key)?;
        let guard = guard_arc.clone().try_lock_owned().ok()?;
        if let Ok(mut map) = self.mode_pipeline_owners.lock() {
            let trimmed = episode_id.trim();
            if trimmed.is_empty() {
                map.remove(key);
            } else {
                map.insert(key.to_string(), trimmed.to_string());
            }
        }
        Some(PipelineLease {
            mode: key.to_string(),
            _guard: guard,
            owners: self.mode_pipeline_owners.clone(),
        })
    }

    pub fn pipeline_owner_for_mode(&self, mode: &str) -> Option<String> {
        let key = normalize_pipeline_mode(mode);
        self.mode_pipeline_owners
            .lock()
            .ok()
            .and_then(|map| map.get(key).cloned())
    }

    pub fn pipeline_owners(&self) -> HashMap<String, String> {
        self.mode_pipeline_owners
            .lock()
            .ok()
            .map(|map| map.clone())
            .unwrap_or_default()
    }

    pub fn pipeline_busy_for_mode(&self, mode: &str) -> bool {
        let key = normalize_pipeline_mode(mode);
        self.mode_pipeline_guards
            .get(key)
            .is_some_and(|g| g.try_lock().is_err())
    }

    pub fn pipeline_busy(&self) -> bool {
        self.mode_pipeline_guards
            .values()
            .any(|g| g.try_lock().is_err())
    }

    /// Return `true` when an episode already has a verified YouTube publication on disk or in DB.
    pub fn episode_has_publication(&self, episode_id: &str) -> bool {
        if let Ok(out_dir) = safe_episode_output_dir(&self.outputs_root, episode_id) {
            if let Some(yt) = read_json_file(&out_dir.join("youtube_publication.json")) {
                if yt
                    .get("youtube_video_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    return true;
                }
            }
        }
        if let Ok(Some(pkg)) = self.repository.get_episode_package(episode_id) {
            let status = pkg
                .get("publish_status")
                .and_then(Value::as_str)
                .unwrap_or("");
            if matches!(status, "scheduled" | "published") {
                return true;
            }
            if pkg
                .get("publication")
                .and_then(|p| p.get("youtube_video_id"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                return true;
            }
        }
        false
    }

    /// Deduplicate a manually pasted source URL by appending `#mc2`, `#mc3`, ... on collision.
    pub fn unique_source_url(&self, raw_url: &str) -> ApiResult<String> {
        let url = raw_url.trim();
        if url.is_empty() {
            return Ok(String::new());
        }
        let existing = self.repository.source_urls()?;
        let mut candidate = url.to_string();
        let mut suffix = 2u32;
        while existing.contains(&candidate) {
            candidate = format!("{url}#mc{suffix}");
            suffix += 1;
        }
        Ok(candidate)
    }

    /// Enqueue and spawn a background job unless one of the same `kind` is already queued/running.
    pub fn start_job_if_idle(&self, episode_id: &str, kind: &str) -> ApiResult<()> {
        let existing = self.repository.list_jobs(episode_id)?;
        let busy = existing.iter().any(|job| {
            job.get("kind").and_then(Value::as_str) == Some(kind)
                && matches!(
                    job.get("status").and_then(Value::as_str),
                    Some("queued" | "running")
                )
        });
        if busy {
            return Ok(());
        }
        let job = self.runner.enqueue(episode_id, kind)?;
        if let Some(job_id) = job
            .get("id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
        {
            let runner = self.runner.clone();
            let repo = self.repository.clone();
            let ep_id = episode_id.to_string();
            let job_kind = kind.to_string();
            tokio::spawn(async move {
                if let Err(err) = runner.run(&job_id, false).await {
                    tracing::warn!("background job {job_kind} ({job_id}) failed: {err}");
                    let _ = repo.add_activity(
                        &ep_id,
                        "error",
                        &format!("Background job {job_kind} failed: {err}"),
                    );
                }
            });
        }
        Ok(())
    }

    /// Public presence-only provider readiness map (zero secret values).
    pub fn provider_payload(&self) -> Value {
        let mut map = public_provider_status(&self.provider_settings)
            .as_object()
            .cloned()
            .unwrap_or_default();
        let env_map = load_env(&self.env_path);
        let yt_configured = if !env_map.is_empty() {
            let has = |k: &str| env_map.get(k).is_some_and(|v| !v.trim().is_empty());
            has("NIGHTMARE_YOUTUBE_CLIENT_ID")
                && has("NIGHTMARE_YOUTUBE_CLIENT_SECRET")
                && has("NIGHTMARE_YOUTUBE_REFRESH_TOKEN")
        } else {
            !self.provider_settings.youtube_client_id.trim().is_empty()
                && !self.provider_settings.youtube_client_secret.trim().is_empty()
        };
        map.insert(
            "youtube".to_string(),
            json!({
                "configured": yt_configured,
                "mode": "manual approval required",
            }),
        );
        map.insert(
            "media".to_string(),
            public_media_status(&self.media_settings),
        );
        map.insert(
            "muse2api".to_string(),
            json!({
                "configured": !self.media_settings.muse2api_url.trim().is_empty()
                    && !self.media_settings.muse2api_api_key.trim().is_empty(),
                "mode": "muse2api",
                "image_model": self.media_settings.muse2api_image_model,
                "video_model": self.media_settings.muse2api_video_model,
            }),
        );
        Value::Object(map)
    }

    /// Summarize media files on disk for a single episode without leaking host paths.
    pub fn episode_media_summary(&self, episode_id: &str) -> Value {
        let empty = json!({
            "master_video_url": Value::Null,
            "master_audio_url": Value::Null,
            "thumbnail_url": Value::Null,
            "backup_thumbnail_url": Value::Null,
            "subtitles_url": Value::Null,
            "qc_frames": [],
            "youtube": Value::Null,
            "youtube_package": Value::Null,
            "scene_count": 0,
            "duration_seconds": Value::Null,
            "size_mb": Value::Null,
        });
        let Ok(out_dir) = safe_episode_output_dir(&self.outputs_root, episode_id) else {
            return empty;
        };
        if !out_dir.is_dir() {
            return empty;
        }
        let master = [
            "final_master_with_voiceover_story.mp4",
            "final_master_with_voiceover.mp4",
            "final_no_voiceover.mp4",
        ]
        .into_iter()
        .map(|name| (name, out_dir.join(name)))
        .find(|(_, p)| p.is_file() && p.metadata().map(|m| m.len() > 0).unwrap_or(false));
        let master_audio = resolve_master_audio_filename(&out_dir);

        let thumb = [
            "thumbnail_a.jpg",
            "thumbnail_v2_dread.jpg",
            "thumbnail_youtube.jpg",
        ]
        .into_iter()
        .find(|name| out_dir.join(name).is_file());
        let backup_thumb = ["thumbnail_b.jpg", "thumbnail_v2_backup_cctv.jpg"]
            .into_iter()
            .find(|name| out_dir.join(name).is_file());
        let subtitles_url = out_dir
            .join("subtitles.srt")
            .is_file()
            .then(|| format!("/api/media/episode/{episode_id}/subtitles.srt"));

        let qc_dir = out_dir.join("qc_frames");
        let mut qc_frames = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&qc_dir) {
            let mut names: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    let path = e.path();
                    if path.is_file()
                        && path
                            .extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|s| s.eq_ignore_ascii_case("png"))
                    {
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .map(ToString::to_string)
                    } else {
                        None
                    }
                })
                .collect();
            names.sort();
            for name in names {
                qc_frames.push(format!("/api/media/episode/{episode_id}/qc_frames/{name}"));
            }
        }

        let yt_meta = read_json_file(&out_dir.join("youtube_publication.json"));
        let yt_pkg = read_json_file(&out_dir.join("youtube_package.json"));

        let (scene_count, duration_seconds) = read_alignment_stats(&out_dir);
        let size_mb = master.as_ref().and_then(|(_, p)| {
            p.metadata()
                .ok()
                .map(|m| round1(m.len() as f64 / (1024.0 * 1024.0)))
        });

        json!({
            "master_video_url": master.as_ref().map(|(name, _)| format!("/api/media/episode/{episode_id}/{name}")),
            "master_audio_url": master_audio.map(|name| format!("/api/media/episode/{episode_id}/{name}")),
            "thumbnail_url": thumb.map(|name| format!("/api/media/episode/{episode_id}/{name}")),
            "backup_thumbnail_url": backup_thumb.map(|name| format!("/api/media/episode/{episode_id}/{name}")),
            "subtitles_url": subtitles_url,
            "qc_frames": qc_frames,
            "youtube": yt_meta.unwrap_or(Value::Null),
            "youtube_package": yt_pkg.unwrap_or(Value::Null),
            "scene_count": scene_count,
            "duration_seconds": duration_seconds,
            "size_mb": size_mb,
        })
    }

    /// Build the compact episode summary used by `GET /api/control`.
    pub fn episode_brief(&self, episode: &Value) -> Value {
        let ep_id = episode.get("id").and_then(Value::as_str).unwrap_or("");
        let jobs = self.repository.list_jobs(ep_id).unwrap_or_default();
        let open_jobs = jobs
            .iter()
            .filter(|j| {
                matches!(
                    j.get("status").and_then(Value::as_str),
                    Some("queued" | "running")
                )
            })
            .count();
        let newest = jobs.first();
        let status = episode.get("status").and_then(Value::as_str).unwrap_or("");
        let done_statuses = ["final_approved", "published", "awaiting_final_review"];
        let blocked_reason = if status == "failed" {
            "episode status is failed".to_string()
        } else if !done_statuses.contains(&status) {
            match newest {
                Some(j) if j.get("status").and_then(Value::as_str) == Some("failed") => {
                    let err = j.get("error").and_then(Value::as_str).unwrap_or("");
                    if !err.is_empty() {
                        err.to_string()
                    } else {
                        let kind = j.get("kind").and_then(Value::as_str).unwrap_or("job");
                        format!("{kind} job failed")
                    }
                }
                _ => String::new(),
            }
        } else {
            String::new()
        };
        let media = self.episode_media_summary(ep_id);
        let verdict = self.repository.get_latest_qc_verdict(ep_id).ok().flatten();
        let sb_count = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let media_scenes = media
            .get("scene_count")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let scene_count = if media_scenes > 0 {
            media_scenes
        } else {
            sb_count
        };
        let latest_job = newest.map(|j| {
            json!({
                "id": j.get("id").cloned().unwrap_or(Value::Null),
                "kind": j.get("kind").cloned().unwrap_or(Value::Null),
                "status": j.get("status").cloned().unwrap_or(Value::Null),
                "progress": j.get("progress").cloned().unwrap_or(json!(0)),
                "created_at": j.get("created_at").cloned().unwrap_or(Value::Null),
                "finished_at": j.get("finished_at").cloned().unwrap_or(Value::Null),
            })
        });
        json!({
            "id": ep_id,
            "project_id": episode.get("project_id").cloned().unwrap_or(Value::Null),
            "title": episode.get("title").cloned().unwrap_or(Value::Null),
            "status": status,
            "production_mode": episode.get("production_mode").cloned().unwrap_or(Value::Null),
            "updated_at": episode.get("updated_at").cloned().unwrap_or(Value::Null),
            "source_url": episode.get("source_url").and_then(Value::as_str).unwrap_or(""),
            "scene_count": scene_count,
            "cost_total": episode.get("cost_total").cloned().unwrap_or(json!(0)),
            "open_jobs": open_jobs,
            "latest_job": latest_job,
            "blocked_reason": blocked_reason,
            "thumbnail_url": media.get("thumbnail_url").cloned().unwrap_or(Value::Null),
            "master_video_url": media.get("master_video_url").cloned().unwrap_or(Value::Null),
            "duration_seconds": media.get("duration_seconds").cloned().unwrap_or(Value::Null),
            "size_mb": media.get("size_mb").cloned().unwrap_or(Value::Null),
            "youtube": media.get("youtube").cloned().unwrap_or(Value::Null),
            "qc_overall": verdict.as_ref().and_then(|v| v.get("overall")).cloned().unwrap_or(Value::Null),
        })
    }

    pub fn now_iso(&self) -> String {
        utc_now_py_iso()
    }
}

fn read_env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn read_json_file(path: &Path) -> Option<Value> {
    if !path.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(trimmed).ok()
}

/// Resolve the best non-empty master voiceover file inside an episode output directory.
pub fn resolve_master_audio_filename(out_dir: &Path) -> Option<&'static str> {
    [
        "full_voiceover.mp3",
        "celo-turbo-full-story.mp3",
        "master_synchronized_voiceover.wav",
        "master_story_voiceover.wav",
    ]
    .into_iter()
    .find(|name| {
        let p = out_dir.join(name);
        p.is_file() && p.metadata().map(|m| m.len() > 0).unwrap_or(false)
    })
}

fn read_alignment_stats(out_dir: &Path) -> (usize, Option<f64>) {
    if let Some(al) = read_json_file(&out_dir.join("story_alignment.json")) {
        if let Some(scenes) = al.get("scenes").and_then(Value::as_array) {
            if !scenes.is_empty() {
                let dur = scenes
                    .last()
                    .and_then(|s| s.get("end_time"))
                    .and_then(Value::as_f64)
                    .map(round2);
                return (scenes.len(), dur);
            }
        }
    }
    if let Some(Value::Array(scenes)) = read_json_file(&out_dir.join("timeline.json")) {
        if !scenes.is_empty() {
            let dur = scenes
                .last()
                .and_then(|s| s.get("end_time"))
                .and_then(Value::as_f64)
                .map(round2);
            return (scenes.len(), dur);
        }
    }
    if let Some(manifest) = read_json_file(&out_dir.join("audio_manifest.json")) {
        if let Some(clips) = manifest.get("clips").and_then(Value::as_array) {
            if !clips.is_empty() {
                let dur = manifest
                    .get("total_duration_seconds")
                    .and_then(Value::as_f64)
                    .map(round2);
                return (clips.len(), dur);
            }
        }
    }
    (0, None)
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
