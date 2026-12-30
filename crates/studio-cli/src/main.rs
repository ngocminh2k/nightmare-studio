//! Unified Nightmare Studio Rust CLI (`nightmare-studio`).
//!
//! Combines all server entrypoints (`serve`, `web`, `mcp`, `mcp-stdio`) with every
//! operator command from `app/cli.py` and `export_csv.py`.

use anyhow::{bail, Context, Result};
use chrono::Utc;
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use studio_core::config_loader::load_config;
use studio_core::nanobanana_prompt_rules::detect_beat;
use studio_db::StudioRepository;
use studio_mcp::{run_mcp_stdio, serve_mcp_http, McpContext};
use studio_pipeline::{
    write_image_prompt_csv, EpisodeProductionService, JobExecutor, JobRunner, Scheduler,
    VideoShotMode, Worker,
};
use studio_providers::capabilities::StudioCapabilities;
use studio_providers::contracts::{SourceProvider, SourceStory, TtsRequest};
use studio_providers::discovery::{
    EgoBrowserSourceProvider, FallbackSourceProvider, FirecrawlSourceProvider,
    LocalFileSourceProvider, RedditSourceProvider,
};
use studio_providers::health::provider_health;
use studio_providers::registry::default_registry;
use studio_providers::tts::default_service as default_tts_service;
use studio_server::{serve_api, serve_web, AppState};

#[derive(Debug, Parser)]
#[command(
    name = "nightmare-studio",
    version,
    about = "Nightmare Studio — Rust backend, MCP server, WASM web server, and production CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP API server (default port 8000, all 67 routes + 2 SSE streams).
    Serve(ServeArgs),
    /// Run the Rust WASM Web UI server + /api/* reverse proxy (default port 3001).
    Web(WebArgs),
    /// Run the MCP Streamable HTTP server (default port 8200, 49 tools).
    Mcp(McpArgs),
    /// Run the MCP server over NDJSON stdio (49 tools).
    McpStdio(DbArgs),
    /// Discover and produce (or resume) an episode.
    Produce(ProduceArgs),
    /// Scrape a specific URL and queue an episode stub.
    Queue(QueueArgs),
    /// List episodes from the studio database (read-only).
    Status(StatusArgs),
    /// Blind scene-by-scene beat/lighting inspection (read-only).
    Rate { episode_id: String },
    /// Discover the next uncrawled story without producing.
    Find,
    /// Inspect starting_frames status and generate contact_sheet.html.
    SfStatus {
        #[arg(long)]
        episode_id: String,
    },
    /// Approve one starting frame.
    SfApprove {
        #[arg(long)]
        episode_id: String,
        #[arg(long)]
        scene_number: i64,
    },
    /// Reject/regenerate one starting frame (increments regeneration_count).
    SfReject {
        #[arg(long)]
        episode_id: String,
        #[arg(long)]
        scene_number: i64,
    },
    /// Generate starting frame contact sheet HTML and return raw HTML in JSON.
    SfContactSheet {
        #[arg(long)]
        episode_id: String,
    },
    /// Run the resource-aware lease-based queue worker (D-105).
    Worker(WorkerArgs),
    /// Verify declared providers in config/providers.yaml.
    Providers(ProvidersArgs),
    /// Verify declared TTS voices in config/tts.yaml.
    Tts(TtsArgs),
    /// Export an episode's storyboard image prompts to CSV (port of export_csv.py).
    ExportCsv(ExportCsvArgs),
    /// Manage YouTube Analytics Watchdog and channel learnings.
    Analytics(AnalyticsArgs),
    /// Remove only the visible bottom-right Google Flow 4-point sparkle logo (files or directories).
    CleanFlowLogo {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Re-compose a 1280x720 Left-Text/Right-Subject YouTube thumbnail from a raw PNG/JPG.
    RecomposeThumb {
        raw: PathBuf,
        out: PathBuf,
        line1: String,
        line2: String,
        #[arg(long, default_value_t = 1)]
        accent_index: usize,
    },
}

#[derive(Debug, Args)]
struct AnalyticsArgs {
    #[command(subcommand)]
    command: AnalyticsCommand,
}

#[derive(Debug, Subcommand)]
enum AnalyticsCommand {
    /// Pull live YouTube metrics/analytics and optionally purge boilerplate monitoring spam.
    Sync {
        #[arg(long)]
        include_scheduled: bool,
        #[arg(long)]
        purge_junk: bool,
    },
    /// Run autonomous channel & niche outlier self-analysis and persist new actionable learnings.
    Analyze {
        #[arg(long, default_value = "")]
        project_id: String,
    },
}

#[derive(Debug, Args)]
struct DbArgs {
    #[arg(long, env = "NIGHTMARE_STUDIO_DB")]
    db: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct ServeArgs {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    #[arg(long, default_value_t = 8000)]
    port: u16,
    #[arg(long, env = "NIGHTMARE_STUDIO_DB")]
    db: Option<PathBuf>,
    #[arg(long)]
    repo_root: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct WebArgs {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    #[arg(long, default_value_t = 3001)]
    port: u16,
    #[arg(long, default_value = "crates/studio-web/dist")]
    dist: PathBuf,
    #[arg(
        long,
        env = "NIGHTMARE_API_BASE_URL",
        default_value = "http://127.0.0.1:8000"
    )]
    api_url: String,
}

#[derive(Debug, Args)]
struct McpArgs {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    #[arg(long, default_value_t = 8200)]
    port: u16,
    #[arg(long, env = "NIGHTMARE_STUDIO_DB")]
    db: Option<PathBuf>,
}

#[derive(Debug, Args, Default)]
struct ProduceArgs {
    #[arg(long)]
    episode_id: Option<String>,
    #[arg(long)]
    rebuild_package: bool,
    #[arg(long)]
    project_id: Option<String>,
    #[arg(long, default_value = "Night Shift")]
    project_name: String,
    #[arg(long)]
    approve_all: bool,
    /// Stop after completing the named stage (`rewrite`, `storyboard`, `assets`, `audio`, `video`, `assemble`).
    #[arg(long)]
    stop_after: Option<String>,
    /// Mode A video shot mode: `multishot` (default, groups contiguous scenes) or `oneshot`.
    #[arg(long)]
    shot_mode: Option<String>,
    /// Production mode for newly created episodes: `flow` (Mode A), `code` (Mode B), or `gemini` (Mode C).
    #[arg(long, default_value = "flow")]
    mode: String,
}

#[derive(Debug, Args)]
struct QueueArgs {
    url: String,
    #[arg(long)]
    project_id: Option<String>,
    #[arg(long, default_value = "Night Shift")]
    project_name: String,
    /// Production mode: `flow` (Mode A), `code` (Mode B), or `gemini` (Mode C).
    #[arg(long, default_value = "flow")]
    mode: String,
}

#[derive(Debug, Args)]
struct StatusArgs {
    #[arg(long, default_value_t = 0)]
    limit: usize,
}

#[derive(Debug, Args)]
struct WorkerArgs {
    #[arg(long)]
    once: bool,
    #[arg(long)]
    forever: bool,
    #[arg(long, default_value = "")]
    worker_id: String,
    #[arg(long, default_value_t = 5.0)]
    poll_interval: f64,
    #[arg(long)]
    status: bool,
}

#[derive(Debug, Args)]
struct ProvidersArgs {
    #[command(subcommand)]
    command: ProvidersCommand,
}

#[derive(Debug, Subcommand)]
enum ProvidersCommand {
    Verify {
        provider_id: String,
        #[arg(long, default_value = "The hallway is longer than it should be.")]
        text: String,
        #[arg(long, default_value = "mrkane")]
        voice: String,
        #[arg(long, default_value = "")]
        out: String,
        #[arg(long)]
        health: bool,
    },
}

#[derive(Debug, Args)]
struct TtsArgs {
    #[command(subcommand)]
    command: TtsCommand,
}

#[derive(Debug, Subcommand)]
enum TtsCommand {
    Verify {
        voice_id: String,
        #[arg(long, default_value = "The hallway is longer than it should be.")]
        text: String,
        #[arg(long)]
        long: bool,
        #[arg(long, default_value = "")]
        out: String,
    },
}

#[derive(Debug, Args)]
struct ExportCsvArgs {
    episode_id: String,
    #[arg(long, default_value = "data/studio.db")]
    database: PathBuf,
    #[arg(long)]
    output: Option<PathBuf>,
}

fn default_db_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Ok(env_val) = std::env::var("NIGHTMARE_STUDIO_DB") {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from("data").join("studio.db")
}

fn open_repo_rw(path: Option<&Path>) -> Result<StudioRepository> {
    let db = default_db_path(path);
    StudioRepository::open(&db).with_context(|| format!("Failed to open DB at {}", db.display()))
}

fn open_repo_ro_or_rw(path: Option<&Path>) -> Result<StudioRepository> {
    let db = default_db_path(path);
    if db.is_file() {
        StudioRepository::open_read_only(&db)
            .with_context(|| format!("Failed to open DB read-only at {}", db.display()))
    } else {
        StudioRepository::open(&db)
            .with_context(|| format!("Failed to open DB at {}", db.display()))
    }
}

fn ensure_project(
    repo: &StudioRepository,
    project_id: Option<&str>,
    project_name: &str,
) -> Result<String> {
    if let Some(pid) = project_id.filter(|s| !s.trim().is_empty()) {
        if repo.get_project(pid)?.is_none() {
            bail!("Project not found: {pid}");
        }
        return Ok(pid.to_string());
    }
    if let Some(existing) = repo.find_project_by_name(project_name)? {
        if let Some(id) = existing.get("id").and_then(Value::as_str) {
            return Ok(id.to_string());
        }
    }
    let created = repo.create_project(project_name, "Automated horror production", "")?;
    let id = created
        .get("id")
        .and_then(Value::as_str)
        .context("Created project missing id")?;
    Ok(id.to_string())
}

fn build_runner(repo: &StudioRepository) -> JobRunner {
    let db_dir = repo
        .database_path()
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("data"));
    let config_dir = std::env::var("NIGHTMARE_CONFIG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("config"));

    let caps = StudioCapabilities::from_environment(Some(&config_dir));
    JobRunner::new(repo.clone())
        .with_outputs_root(db_dir.join("outputs"))
        .with_config_dir(config_dir)
        .with_templates_dir(PathBuf::from("templates").join("mode_b"))
        .with_capabilities(caps)
}

fn build_source_provider() -> Arc<dyn SourceProvider> {
    let local_path = std::env::var("LOCAL_STORY_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data").join("scraped_reddit_story.json"));

    let mut chain: Vec<Arc<dyn SourceProvider>> = Vec::new();
    if local_path.is_file() {
        chain.push(Arc::new(LocalFileSourceProvider::new(local_path)));
    }
    chain.push(Arc::new(EgoBrowserSourceProvider::default()));
    if std::env::var("FIRECRAWL_API_KEY")
        .map(|k| !k.trim().is_empty())
        .unwrap_or(false)
    {
        chain.push(Arc::new(FirecrawlSourceProvider::from_environment()));
    }
    chain.push(Arc::new(RedditSourceProvider::new()));
    Arc::new(FallbackSourceProvider::new(chain))
}

async fn discover_story(repo: &StudioRepository) -> Result<SourceStory> {
    let existing = repo.source_urls()?;
    let provider = build_source_provider();
    provider
        .discover(&existing)
        .await
        .map_err(|e| anyhow::anyhow!("Story discovery failed: {e}"))
}

fn write_evidence(name: &str, payload: &Value) -> Result<PathBuf> {
    let dir = PathBuf::from("docs").join("testing");
    std::fs::create_dir_all(&dir)?;
    let ts = Utc::now().format("%Y%m%d-%H%M%S");
    let path = dir.join(format!("{name}-{ts}.json"));
    let text = serde_json::to_string_pretty(payload)?;
    std::fs::write(&path, text)?;
    Ok(path)
}

fn print_json(value: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn html_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn build_contact_sheet_html(episode: &Value, frames: &[Value]) -> String {
    let title = episode
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Untitled");
    let mut cards = String::new();
    for frame in frames {
        let sn = frame
            .get("scene_number")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let status = frame
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending");
        let path = frame.get("path").and_then(Value::as_str).unwrap_or("");
        let regen = frame
            .get("regeneration_count")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        cards.push_str(&format!(
            "<article class=\"card\"><h3>Scene {sn:03}</h3><p>Status: {} · Regen: {regen}</p><p><code>{}</code></p></article>\n",
            html_escape(status),
            html_escape(path)
        ));
    }
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"/><title>Starting Frames — {}</title>\
         <style>body{{background:#0d0e11;color:#f1f3f7;font-family:sans-serif;padding:20px;}}\
         .grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(260px,1fr));gap:12px;}}\
         .card{{background:#14161b;border:1px solid #282d3a;border-radius:8px;padding:12px;}}</style></head>\
         <body><h1>Starting Frames: {}</h1><div class=\"grid\">{cards}</div></body></html>",
        html_escape(title),
        html_escape(title)
    )
}

fn normalize_production_mode(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "flow" => Ok("flow"),
        "code" => Ok("code"),
        "gemini" => Ok("gemini"),
        other => bail!("Invalid --mode '{other}'; expected one of: flow, code, gemini"),
    }
}

async fn cmd_produce(args: ProduceArgs) -> Result<()> {
    let mode = normalize_production_mode(&args.mode)?;
    let repo = open_repo_rw(None)?;
    let shot_mode = args.shot_mode.as_deref().map(VideoShotMode::parse);
    let runner = build_runner(&repo).with_video_shot_mode(shot_mode);
    let service = EpisodeProductionService::new(repo.clone(), runner, None);

    if args.rebuild_package {
        let Some(ep_id) = args.episode_id.as_deref() else {
            bail!("--rebuild-package requires --episode-id");
        };
        let result = service
            .rebuild_package(ep_id)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        return print_json(&result);
    }

    if let Some(ep_id) = args.episode_id.as_deref() {
        let result = service
            .resume_until(ep_id, args.approve_all, args.stop_after.as_deref())
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        return print_json(&result);
    }

    let project_id = ensure_project(&repo, args.project_id.as_deref(), &args.project_name)?;
    let story = discover_story(&repo).await?;
    let started = service
        .start(&project_id, &story, mode)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let ep_id = started
        .get("id")
        .and_then(Value::as_str)
        .context("Created episode missing id")?;
    let result = service
        .resume_until(ep_id, args.approve_all, args.stop_after.as_deref())
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    print_json(&result)
}

async fn cmd_queue(args: QueueArgs) -> Result<()> {
    let mode = normalize_production_mode(&args.mode)?;
    let repo = open_repo_rw(None)?;
    let project_id = ensure_project(&repo, args.project_id.as_deref(), &args.project_name)?;
    let story = if std::env::var("FIRECRAWL_API_KEY")
        .map(|k| !k.trim().is_empty())
        .unwrap_or(false)
    {
        let fc = FirecrawlSourceProvider::from_environment();
        match fc.scrape_url(&args.url).await {
            Ok(s) => s,
            Err(_) => RedditSourceProvider::new()
                .scrape_post(&args.url)
                .await
                .map_err(|e| anyhow::anyhow!("Failed to scrape URL: {e}"))?,
        }
    } else {
        RedditSourceProvider::new()
            .scrape_post(&args.url)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to scrape URL: {e}"))?
    };

    if let Some(existing) = repo.find_episode_by_source_url(&story.url)? {
        return print_json(&json!({
            "status": "already_queued",
            "episode_id": existing.get("id"),
            "title": existing.get("title"),
        }));
    }
    let episode = repo.create_episode(&project_id, &story.title, &story.url, &story.text, mode)?;
    print_json(&episode)
}

fn cmd_status(args: StatusArgs) -> Result<()> {
    let repo = open_repo_ro_or_rw(None)?;
    let episodes = repo.list_episodes(None)?;
    let slice = if args.limit > 0 {
        &episodes[..episodes.len().min(args.limit)]
    } else {
        &episodes[..]
    };
    let rows: Vec<Value> = slice
        .iter()
        .map(|ep| {
            json!({
                "id": ep.get("id"),
                "title": ep.get("title"),
                "status": ep.get("status"),
                "updated_at": ep.get("updated_at"),
                "output_path": ep.get("output_path"),
            })
        })
        .collect();
    print_json(&Value::Array(rows))
}

fn cmd_rate(episode_id: &str) -> Result<()> {
    let repo = open_repo_ro_or_rw(None)?;
    let episode = repo
        .get_episode(episode_id)?
        .ok_or_else(|| anyhow::anyhow!("Episode not found: {episode_id}"))?;
    let config = load_config(None)?;
    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut scene_reviews = Vec::with_capacity(scenes.len());
    for (idx, scene) in scenes.iter().enumerate() {
        let narration = scene
            .get("narration")
            .or_else(|| scene.get("narration_text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let story_beat = scene
            .get("story_beat")
            .or_else(|| scene.get("beat"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let visual = scene
            .get("visual_description")
            .or_else(|| scene.get("image_prompt"))
            .and_then(Value::as_str)
            .unwrap_or("");

        let beat = detect_beat(&format!("{story_beat} {narration}"), visual, &config);
        let (lighting, palette) = config.beat_lighting.for_beat(&beat);
        let image_prompt = scene
            .get("image_prompt")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(visual);

        scene_reviews.push(json!({
            "scene_index": idx,
            "scene_id": scene.get("id").or_else(|| scene.get("scene_id")),
            "narration": narration,
            "story_beat": story_beat,
            "detected_beat": beat,
            "lighting": lighting,
            "palette": palette,
            "image_prompt": image_prompt,
        }));
    }

    print_json(&json!({
        "episode_id": episode_id,
        "title": episode.get("title"),
        "status": episode.get("status"),
        "scenes": scene_reviews,
    }))
}

async fn cmd_find() -> Result<()> {
    let repo = open_repo_ro_or_rw(None)?;
    let story = discover_story(&repo).await?;
    let preview: String = story.text.chars().take(300).collect();
    print_json(&json!({
        "title": story.title,
        "url": story.url,
        "text_preview": preview,
    }))
}

fn cmd_sf_status(episode_id: &str, return_raw_html: bool) -> Result<()> {
    let repo = open_repo_ro_or_rw(None)?;
    let episode = repo
        .get_episode(episode_id)?
        .ok_or_else(|| anyhow::anyhow!("Episode not found: {episode_id}"))?;
    let frames = repo.list_starting_frames(episode_id)?;
    let html = build_contact_sheet_html(&episode, &frames);
    let sheet_path = PathBuf::from("data")
        .join("outputs")
        .join(episode_id)
        .join("starting_frames")
        .join("contact_sheet.html");
    if let Some(parent) = sheet_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&sheet_path, &html)?;

    let sheet_val = if return_raw_html {
        Value::String(html)
    } else {
        Value::String(sheet_path.to_string_lossy().into_owned())
    };
    print_json(&json!({
        "episode_id": episode_id,
        "count": frames.len(),
        "frames": frames,
        "contact_sheet": sheet_val,
    }))
}

fn cmd_sf_approve(episode_id: &str, scene_number: i64) -> Result<()> {
    let repo = open_repo_rw(None)?;
    let frame = repo.approve_starting_frame(episode_id, scene_number)?;
    print_json(&frame)
}

fn cmd_sf_reject(episode_id: &str, scene_number: i64) -> Result<()> {
    let repo = open_repo_rw(None)?;
    let frame = repo.reject_starting_frame(episode_id, scene_number)?;
    print_json(&frame)
}

async fn cmd_worker(args: WorkerArgs) -> Result<()> {
    let config = load_config(None)?;
    if args.status {
        let repo = open_repo_ro_or_rw(None)?;
        let runner: Arc<dyn JobExecutor> = Arc::new(JobRunner::new(repo.clone()));
        let scheduler = Scheduler::new(repo.clone(), config, None, None);
        let worker = Worker::new("status-probe", repo, runner, scheduler);
        return print_json(&worker.status_snapshot());
    }

    let repo = open_repo_rw(None)?;
    let runner: Arc<dyn JobExecutor> = Arc::new(build_runner(&repo));
    let scheduler = Scheduler::new(repo.clone(), config, None, None);
    let worker_id = if args.worker_id.trim().is_empty() {
        format!("worker-{}", std::process::id())
    } else {
        args.worker_id.trim().to_string()
    };
    let worker =
        Worker::new(worker_id, repo, runner, scheduler).with_poll_interval(args.poll_interval);

    if args.forever {
        let w = worker.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            w.stop();
        });
        let count = worker.run_forever(None, None).await;
        return print_json(&json!({ "status": "stopped", "processed": count }));
    }

    let processed = worker.run_once().await;
    print_json(&json!({
        "status": "ok",
        "processed": processed.is_some(),
        "result": processed,
    }))
}

async fn cmd_providers_verify(
    provider_id: &str,
    text: &str,
    voice: &str,
    out: &str,
    health_only: bool,
) -> Result<()> {
    let registry = default_registry(None).map_err(|e| anyhow::anyhow!("{e}"))?;
    let spec = registry
        .provider(provider_id)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .clone();

    if health_only {
        let result = provider_health(&spec).await;
        let payload = serde_json::to_value(&result)?;
        let evidence = write_evidence(&format!("provider-{provider_id}"), &payload)?;
        return print_json(&json!({
            "provider_id": provider_id,
            "mode": "health",
            "result": payload,
            "evidence": evidence.to_string_lossy(),
        }));
    }

    let adapter = registry
        .adapter(provider_id)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let out_path = if out.trim().is_empty() {
        PathBuf::from("data")
            .join("provider-verify")
            .join(format!("{provider_id}.bin"))
    } else {
        PathBuf::from(out)
    };
    let mut ctx = std::collections::BTreeMap::new();
    ctx.insert("text".to_string(), Value::String(text.to_string()));
    ctx.insert("voice".to_string(), Value::String(voice.to_string()));
    ctx.insert(
        "out".to_string(),
        Value::String(out_path.to_string_lossy().into_owned()),
    );
    let saved = adapter
        .fetch_to_file(&ctx, &out_path)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let bytes = std::fs::metadata(&saved).map(|m| m.len()).unwrap_or(0);
    let payload = json!({
        "provider_id": provider_id,
        "mode": "verify",
        "output": saved.to_string_lossy(),
        "bytes": bytes,
    });
    let evidence = write_evidence(&format!("provider-{provider_id}"), &payload)?;
    print_json(&json!({ "result": payload, "evidence": evidence.to_string_lossy() }))
}

async fn cmd_tts_verify(voice_id: &str, text: &str, long: bool, out: &str) -> Result<()> {
    let service = default_tts_service(None).map_err(|e| anyhow::anyhow!("{e}"))?;
    let effective_text = if long {
        "The hallway stretched farther than the blueprint ever allowed. Every step echoed a half-second too late, as if something just behind the plaster waited for me to stop moving before it drew its own breath. I raised the flashlight, counted three doors where there should have been two, and heard my own voice whisper from inside the middle room."
    } else {
        text
    };
    let out_path = if out.trim().is_empty() {
        PathBuf::from("data")
            .join("tts-verify")
            .join(format!("{voice_id}.mp3"))
    } else {
        PathBuf::from(out)
    };
    let req = TtsRequest {
        voice_id: voice_id.to_string(),
        text: effective_text.to_string(),
        out_path,
        speed: 0.88,
        fmt: "mp3".to_string(),
        language: Some("en".to_string()),
    };
    let saved = service
        .synthesize(&req)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let bytes = std::fs::metadata(&saved).map(|m| m.len()).unwrap_or(0);
    let payload = json!({
        "voice_id": voice_id,
        "output": saved.to_string_lossy(),
        "bytes": bytes,
    });
    let evidence = write_evidence(&format!("tts-{voice_id}"), &payload)?;
    print_json(&json!({ "result": payload, "evidence": evidence.to_string_lossy() }))
}

fn cmd_export_csv(args: ExportCsvArgs) -> Result<()> {
    let repo = StudioRepository::open_read_only(&args.database)
        .with_context(|| format!("Failed to open DB at {}", args.database.display()))?;
    let episode = repo
        .get_episode(&args.episode_id)?
        .ok_or_else(|| anyhow::anyhow!("Episode not found: {}", args.episode_id))?;
    let output = args.output.unwrap_or_else(|| {
        args.database
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("data"))
            .join("outputs")
            .join(&args.episode_id)
            .join("image_prompts.csv")
    });
    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let written = write_image_prompt_csv(&output, &scenes)
        .map_err(|e| anyhow::anyhow!("CSV export failed: {e}"))?;
    println!("{}", written.display());
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("Shutdown signal received");
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let command = cli
        .command
        .unwrap_or(Command::Produce(ProduceArgs::default()));

    match command {
        Command::Serve(args) => {
            let state = AppState::from_env(args.db.as_deref(), args.repo_root.as_deref())
                .map_err(|e| anyhow::anyhow!("Failed to initialize API state: {e:?}"))?;
            serve_api(state, &args.host, args.port, shutdown_signal()).await?;
        }
        Command::Web(args) => {
            serve_web(
                args.dist,
                args.api_url,
                &args.host,
                args.port,
                shutdown_signal(),
            )
            .await?;
        }
        Command::Mcp(args) => {
            let repo = open_repo_rw(args.db.as_deref())?;
            let ctx = McpContext::new(repo);
            serve_mcp_http(ctx, &args.host, args.port)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        Command::McpStdio(args) => {
            let repo = open_repo_rw(args.db.as_deref())?;
            let ctx = McpContext::new(repo);
            run_mcp_stdio(ctx)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        Command::Produce(args) => cmd_produce(args).await?,
        Command::Queue(args) => cmd_queue(args).await?,
        Command::Status(args) => cmd_status(args)?,
        Command::Rate { episode_id } => cmd_rate(&episode_id)?,
        Command::Find => cmd_find().await?,
        Command::SfStatus { episode_id } => cmd_sf_status(&episode_id, false)?,
        Command::SfApprove {
            episode_id,
            scene_number,
        } => cmd_sf_approve(&episode_id, scene_number)?,
        Command::SfReject {
            episode_id,
            scene_number,
        } => cmd_sf_reject(&episode_id, scene_number)?,
        Command::SfContactSheet { episode_id } => cmd_sf_status(&episode_id, true)?,
        Command::Worker(args) => cmd_worker(args).await?,
        Command::Providers(ProvidersArgs {
            command:
                ProvidersCommand::Verify {
                    provider_id,
                    text,
                    voice,
                    out,
                    health,
                },
        }) => cmd_providers_verify(&provider_id, &text, &voice, &out, health).await?,
        Command::Tts(TtsArgs {
            command:
                TtsCommand::Verify {
                    voice_id,
                    text,
                    long,
                    out,
                },
        }) => cmd_tts_verify(&voice_id, &text, long, &out).await?,
        Command::ExportCsv(args) => cmd_export_csv(args)?,
        Command::Analytics(AnalyticsArgs {
            command:
                AnalyticsCommand::Sync {
                    include_scheduled,
                    purge_junk,
                },
        }) => {
            let repo = open_repo_rw(None)?;
            let purged = if purge_junk {
                repo.purge_monitoring_learnings()?
            } else {
                0
            };
            let db_dir = repo
                .database_path()
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("data"));
            let rep = studio_providers::watchdog::sync_all_video_checkpoints(
                &repo,
                &db_dir.join("outputs"),
                None,
                None,
                None,
                None,
                include_scheduled,
                None,
                Some(Path::new(".env")),
                None,
                None,
            )
            .await
            .map_err(|e| anyhow::anyhow!("Analytics sync failed: {e}"))?;
            print_json(&json!({
                "purged_monitoring_learnings": purged,
                "report": rep,
            }))?;
        }
        Command::Analytics(AnalyticsArgs {
            command: AnalyticsCommand::Analyze { project_id },
        }) => {
            let repo = open_repo_rw(None)?;
            let db_dir = repo
                .database_path()
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("data"));
            let ev_path = db_dir.join("youtube_seo_evidence.json");
            let report = studio_providers::watchdog::run_self_analysis_and_persist(
                &repo,
                &project_id,
                &ev_path,
            )
            .map_err(|e| anyhow::anyhow!("Self-analysis failed: {e}"))?;
            print_json(&report)?;
        }
        Command::CleanFlowLogo { paths } => {
            let mut cleaned = Vec::new();
            let mut skipped = Vec::new();
            let mut errors = Vec::new();
            let mut targets = Vec::new();
            for p in paths {
                if p.is_dir() {
                    for entry in std::fs::read_dir(&p)? {
                        let ep = entry?.path();
                        if ep.is_file()
                            && ep
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| {
                                    matches!(
                                        e.to_ascii_lowercase().as_str(),
                                        "png" | "jpg" | "jpeg" | "webp"
                                    )
                                })
                        {
                            targets.push(ep);
                        }
                    }
                } else {
                    targets.push(p);
                }
            }
            targets.sort();
            for path in targets {
                match studio_media::google_flow_logo::remove_google_flow_logo_file(&path) {
                    Ok(true) => cleaned.push(path.to_string_lossy().into_owned()),
                    Ok(false) => skipped.push(path.to_string_lossy().into_owned()),
                    Err(e) => errors.push(json!({
                        "path": path.to_string_lossy(),
                        "error": e.to_string(),
                    })),
                }
            }
            print_json(&json!({
                "cleaned_count": cleaned.len(),
                "skipped_count": skipped.len(),
                "error_count": errors.len(),
                "cleaned": cleaned,
                "skipped": skipped,
                "errors": errors,
            }))?;
            if !errors.is_empty() {
                bail!("One or more files failed Google Flow logo cleanup");
            }
        }
        Command::RecomposeThumb {
            raw,
            out,
            line1,
            line2,
            accent_index,
        } => {
            let lines = vec![line1, line2];
            let saved = studio_media::image_ops::compose_thumbnail_with_hook(
                &raw,
                &out,
                &lines,
                accent_index,
            )
            .map_err(|e| anyhow::anyhow!("compose_thumbnail_with_hook failed: {e}"))?;
            print_json(&json!({ "output": saved.to_string_lossy() }))?;
        }
    }
    Ok(())
}
