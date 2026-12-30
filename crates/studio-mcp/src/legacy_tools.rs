//! Legacy 6 MCP tools (`app/mcp_server.py`):
//! `find_story`, `queue_story`, `produce_episode`, `episode_status`,
//! `rate_episode`, `regenerate_scenes`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Map, Value};
use studio_core::config_loader::load_config;
use studio_core::quality_gate::evaluate_storyboard;
use studio_core::rules::load_rule_set;
use studio_core::validation::validate_image_prompt_with_rules;
use studio_pipeline::{EpisodeProductionService, JobRunner, VideoShotMode};
use studio_providers::adapters::base::{http_get, http_post_json_value};
use studio_providers::capabilities::StudioCapabilities;
use studio_providers::contracts::MediaProvider;
use studio_providers::discovery::{
    FirecrawlSourceProvider, RedditSourceProvider, FIRECRAWL_BASE, REDDIT_USER_AGENT,
};
use studio_providers::media::{CanvasCDPSettings, Muse2ApiMediaProvider};
use studio_providers::SourceProvider;

use crate::error::{McpError, McpResult};
use crate::registry::{
    opt_bool, opt_i64, opt_str, opt_str_or, req_str, value_as_i64, McpContext, ToolDescriptor,
};

pub const LEGACY_TOOL_NAMES: &[&str] = &[
    "find_story",
    "queue_story",
    "produce_episode",
    "episode_status",
    "rate_episode",
    "regenerate_scenes",
];

pub fn is_legacy_tool(name: &str) -> bool {
    LEGACY_TOOL_NAMES.contains(&name)
}

pub fn legacy_tool_descriptors() -> Vec<ToolDescriptor> {
    vec![
        ToolDescriptor::new(
            "find_story",
            "Discover the next uncrawled horror story from r/nosleep (Firecrawl if key set, else Reddit scrape). Returns title, url, text preview.",
            json!({"type": "object", "properties": {}, "required": []}),
        ),
        ToolDescriptor::new(
            "queue_story",
            "Add a specific Reddit story URL to the production queue without producing it yet.",
            json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "Reddit post URL"},
                    "title": {"type": "string", "description": "Optional title override"},
                    "production_mode": {
                        "type": "string",
                        "description": "Production mode: flow (Mode A, default), code (Mode B), or gemini (Mode C)",
                    },
                },
                "required": ["url"],
            }),
        ),
        ToolDescriptor::new(
            "produce_episode",
            "Run or resume the production pipeline with optional checkpoint stop_after and per-call image_model/profile/shot_mode overrides. Set background=true for long multi-minute stages.",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string", "description": "Resume existing episode by ID (optional)"},
                    "approve_all": {"type": "boolean", "description": "Auto-approve gates (default true)"},
                    "production_mode": {
                        "type": "string",
                        "description": "Production mode for newly created episodes: flow (Mode A, default), code (Mode B), or gemini (Mode C)",
                    },
                    "stop_after": {
                        "type": "string",
                        "description": "Optional stage checkpoint: rewrite, storyboard, assets, audio, video, assemble, seo, or package",
                    },
                    "image_model": {
                        "type": "string",
                        "description": "Optional per-call image model override (e.g. flow-image, muse-image, muse-image-2.0)",
                    },
                    "profile": {
                        "type": "string",
                        "description": "Optional per-call Google Flow profile override (e.g. auto)",
                    },
                    "shot_mode": {
                        "type": "string",
                        "description": "Optional Mode A video shot mode: multishot (default) or oneshot",
                    },
                    "background": {
                        "type": "boolean",
                        "description": "Run asynchronously in background and return immediately (default false)",
                    },
                },
                "required": [],
            }),
        ),
        ToolDescriptor::new(
            "episode_status",
            "List all episodes with status, scores, and output paths.",
            json!({
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "description": "Max episodes to return (default 10)"},
                },
                "required": [],
            }),
        ),
        ToolDescriptor::new(
            "rate_episode",
            "Blind quality rating of an episode. Returns scores 1-10 per dimension. Does NOT receive prior scores or improvement notes — evaluates output only.",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string", "description": "Episode ID to rate"},
                },
                "required": ["episode_id"],
            }),
        ),
        ToolDescriptor::new(
            "regenerate_scenes",
            "Regenerate image+video assets for specific scenes that scored low. Patches prompt code if issue is systemic.",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string", "description": "Episode ID"},
                    "scene_numbers": {
                        "type": "array",
                        "items": {"type": "integer"},
                        "description": "Scene numbers to regenerate",
                    },
                    "reason": {"type": "string", "description": "Why these scenes failed (used to patch prompts)"},
                },
                "required": ["episode_id", "scene_numbers"],
            }),
        ),
    ]
}

pub async fn dispatch_legacy_tool(
    ctx: &McpContext,
    name: &str,
    args: &Map<String, Value>,
) -> McpResult<Value> {
    match name {
        "find_story" => handle_find_story(ctx).await,
        "queue_story" => handle_queue_story(ctx, args).await,
        "produce_episode" => handle_produce_episode(ctx, args).await,
        "episode_status" => handle_episode_status(ctx, args),
        "rate_episode" => handle_rate_episode(ctx, args),
        "regenerate_scenes" => handle_regenerate_scenes(ctx, args).await,
        _ => Err(McpError::UnknownTool(format!(
            "Unknown legacy tool: {name}"
        ))),
    }
}

fn resolve_source_provider(ctx: &McpContext) -> Arc<dyn SourceProvider> {
    if let Some(ref provider) = ctx.source_provider {
        return Arc::clone(provider);
    }
    let firecrawl = FirecrawlSourceProvider::from_environment();
    if firecrawl.available() {
        return Arc::new(firecrawl);
    }
    Arc::new(RedditSourceProvider::new())
}

fn build_job_runner(ctx: &McpContext) -> JobRunner {
    if let Some(ref runner) = ctx.job_runner {
        return runner.clone();
    }
    JobRunner::new(ctx.repo.clone())
        .with_outputs_root(ctx.output_root.clone())
        .with_config_dir(ctx.config_dir.clone())
        .with_templates_dir(ctx.templates_dir.clone())
}

fn derive_title_from_url(url: &str) -> String {
    let parts: Vec<&str> = url.split('/').collect();
    if parts.len() >= 2 {
        let candidate = parts[parts.len() - 2].replace('_', " ");
        let titled = candidate
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        if !titled.is_empty() {
            return titled;
        }
    }
    "Queued Story".to_string()
}

fn ensure_default_project(ctx: &McpContext) -> McpResult<Value> {
    if let Some(existing) = ctx.repo.find_project_by_name("Night Shift")? {
        return Ok(existing);
    }
    Ok(ctx
        .repo
        .create_project("Night Shift", "Automated horror", "")?)
}

async fn scrape_story_text(url: &str) -> McpResult<String> {
    let firecrawl = FirecrawlSourceProvider::from_environment();
    if firecrawl.available() {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", firecrawl.api_key),
        );
        let endpoint = format!("{}/scrape", FIRECRAWL_BASE.trim_end_matches('/'));
        let body = json!({"url": url, "formats": ["markdown"]});
        let res = http_post_json_value(&endpoint, &body, &headers, 60.0, "firecrawl").await?;
        let md = res
            .get("data")
            .and_then(|d| d.get("markdown"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let filtered = md
            .lines()
            .filter(|ln| ln.chars().count() > 20)
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(filtered.chars().take(5000).collect());
    }

    let mut headers = BTreeMap::new();
    headers.insert("User-Agent".to_string(), REDDIT_USER_AGENT.to_string());
    let bytes = http_get(url, &headers, 30.0, "reddit").await?;
    let html = String::from_utf8_lossy(&bytes);
    Ok(RedditSourceProvider::extract_story_text(&html))
}

async fn handle_find_story(ctx: &McpContext) -> McpResult<Value> {
    let existing = ctx.repo.source_urls()?;
    let provider = resolve_source_provider(ctx);
    match provider.discover(&existing).await {
        Ok(story) => {
            let preview: String = story.text.chars().take(300).collect();
            Ok(json!({
                "title": story.title,
                "url": story.url,
                "preview": preview,
            }))
        }
        Err(err) => Ok(json!({"error": err.to_string()})),
    }
}

fn normalize_production_mode(raw: &str) -> McpResult<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "flow" => Ok("flow"),
        "code" => Ok("code"),
        "gemini" => Ok("gemini"),
        other => Err(McpError::InvalidInput(format!(
            "Invalid production_mode '{other}'; expected one of: flow, code, gemini"
        ))),
    }
}

fn normalize_stop_after(raw: Option<&str>) -> McpResult<Option<String>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "rewrite" | "storyboard" | "assets" | "audio" | "video" | "assemble" | "seo"
        | "package" => Ok(Some(lower)),
        other => Err(McpError::InvalidInput(format!(
            "Invalid stop_after '{other}'; expected one of: rewrite, storyboard, assets, audio, video, assemble, seo, package"
        ))),
    }
}

fn build_production_service_with_overrides(
    ctx: &McpContext,
    image_model: Option<&str>,
    profile: Option<&str>,
    shot_mode: Option<&str>,
) -> EpisodeProductionService {
    if image_model.is_none() && profile.is_none() && shot_mode.is_none() {
        if let Some(ref svc) = ctx.production_service {
            return svc.clone();
        }
    }
    let mut runner = build_job_runner(ctx);
    if let Some(sm) = shot_mode {
        runner = runner.with_video_shot_mode(Some(VideoShotMode::parse(sm)));
    }
    if image_model.is_some() || profile.is_some() {
        let mut media_settings = CanvasCDPSettings::from_environment();
        media_settings.media_mode = "muse2api".to_string();
        if let Some(m) = image_model {
            media_settings.muse2api_image_model = m.to_string();
        }
        if let Some(p) = profile {
            media_settings.muse2api_profile = p.to_string();
        }
        let eff_model = media_settings.muse2api_image_model.clone();
        let media: Arc<dyn MediaProvider> = Arc::new(Muse2ApiMediaProvider::new(media_settings));
        let caps = StudioCapabilities::from_environment(Some(&ctx.config_dir))
            .with_media(media)
            .with_image_model(eff_model);
        runner = runner.with_capabilities(caps);
    }
    EpisodeProductionService::new(ctx.repo.clone(), runner, None)
        .with_outputs_root(ctx.output_root.clone())
        .with_config_dir(ctx.config_dir.clone())
}

async fn handle_queue_story(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let url = req_str(args, "url")?;
    let production_mode = normalize_production_mode(opt_str_or(args, "production_mode", "flow"))?;
    let existing = ctx.repo.source_urls()?;
    if existing.contains(url) {
        return Ok(json!({"status": "already_queued", "url": url}));
    }

    let raw_title = opt_str_or(args, "title", "").trim();
    let title = if raw_title.is_empty() {
        derive_title_from_url(url)
    } else {
        raw_title.to_string()
    };

    let text = match scrape_story_text(url).await {
        Ok(t) => t,
        Err(err) => {
            return Ok(json!({
                "error": format!("Could not scrape story: {err}"),
                "url": url,
            }));
        }
    };

    let project = ensure_default_project(ctx)?;
    let project_id = project
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::Runtime("Project missing id".to_string()))?;
    let ep = ctx
        .repo
        .create_episode(project_id, &title, url, &text, production_mode)?;
    Ok(json!({
        "status": "queued",
        "episode_id": ep.get("id").cloned().unwrap_or(Value::Null),
        "title": title,
        "production_mode": production_mode,
    }))
}

async fn handle_produce_episode(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let approve_all = opt_bool(args, "approve_all", true);
    let background = opt_bool(args, "background", false);
    let production_mode = normalize_production_mode(opt_str_or(args, "production_mode", "flow"))?;
    let stop_after = normalize_stop_after(opt_str(args, "stop_after"))?;
    let image_model = opt_str(args, "image_model")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let profile = opt_str(args, "profile")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let shot_mode = opt_str(args, "shot_mode")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let service = build_production_service_with_overrides(
        ctx,
        image_model.as_deref(),
        profile.as_deref(),
        shot_mode,
    );

    let ep_id = if let Some(episode_id) = opt_str(args, "episode_id") {
        episode_id.to_string()
    } else {
        let project = ensure_default_project(ctx)?;
        let project_id = project
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| McpError::Runtime("Project missing id".to_string()))?;
        let existing = ctx.repo.source_urls()?;
        let provider = resolve_source_provider(ctx);
        let story = provider.discover(&existing).await?;
        let started = service.start(project_id, &story, production_mode)?;
        started
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| McpError::Runtime("Created episode missing id".to_string()))?
            .to_string()
    };

    if background {
        let bg_ep_id = ep_id.clone();
        let bg_stop = stop_after.clone();
        let bg_repo = ctx.repo.clone();
        tokio::spawn(async move {
            if let Err(err) = service
                .resume_until(&bg_ep_id, approve_all, bg_stop.as_deref())
                .await
            {
                tracing::error!(episode_id = %bg_ep_id, error = %err, "Background produce_episode failed");
                let _ = bg_repo.add_activity(
                    &bg_ep_id,
                    "error",
                    &format!("Background MCP produce_episode failed: {err}"),
                );
            }
        });
        return Ok(json!({
            "id": ep_id,
            "status": "running",
            "background": true,
            "stop_after": stop_after,
            "image_model": image_model,
            "profile": profile,
        }));
    }

    let ep = service
        .resume_until(&ep_id, approve_all, stop_after.as_deref())
        .await?;

    Ok(json!({
        "id": ep.get("id").cloned().unwrap_or(Value::Null),
        "title": ep.get("title").cloned().unwrap_or(Value::Null),
        "status": ep.get("status").cloned().unwrap_or(Value::Null),
        "production_mode": ep.get("production_mode").cloned().unwrap_or(Value::Null),
        "output_path": ep.get("output_path").cloned().unwrap_or(Value::Null),
        "blocked_reason": ep.get("blocked_reason").cloned().unwrap_or(Value::Null),
    }))
}

fn handle_episode_status(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let limit = opt_i64(args, "limit", 10).max(0) as usize;
    let mut all_eps = ctx.repo.list_episodes(None)?;
    all_eps.sort_by(|a, b| {
        let ca = a.get("created_at").and_then(Value::as_str).unwrap_or("");
        let cb = b.get("created_at").and_then(Value::as_str).unwrap_or("");
        cb.cmp(ca)
    });
    all_eps.truncate(limit);

    let mut episodes = Vec::with_capacity(all_eps.len());
    for ep in all_eps {
        let ep_id = ep.get("id").and_then(Value::as_str).unwrap_or("");
        let reviews = ctx.repo.list_reviews(ep_id)?;
        let score = reviews.iter().find_map(|rev| {
            let note = rev.get("note").and_then(Value::as_str)?;
            if note.to_ascii_lowercase().contains("score") {
                Some(Value::String(note.to_string()))
            } else {
                None
            }
        });
        episodes.push(json!({
            "id": ep.get("id").cloned().unwrap_or(Value::Null),
            "title": ep.get("title").cloned().unwrap_or(Value::Null),
            "status": ep.get("status").cloned().unwrap_or(Value::Null),
            "output_path": ep.get("output_path").cloned().unwrap_or(Value::Null),
            "created_at": ep.get("created_at").cloned().unwrap_or(Value::Null),
            "quality_score": score.unwrap_or(Value::Null),
        }));
    }

    let total = episodes.len();
    Ok(json!({"episodes": episodes, "total": total}))
}

fn clamp_score_1dp(v: f64) -> f64 {
    (v.clamp(1.0, 10.0) * 10.0).round() / 10.0
}

fn compute_asset_completeness(output_path: Option<&str>, scene_count: usize) -> f64 {
    let Some(out_str) = output_path.filter(|s| !s.trim().is_empty()) else {
        return 1.0;
    };
    let out_dir = PathBuf::from(out_str);
    if !out_dir.is_dir() || scene_count == 0 {
        return 1.0;
    }
    let Ok(entries) = std::fs::read_dir(&out_dir) else {
        return 1.0;
    };
    let mut images = 0usize;
    let mut videos = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with("scene_") {
            continue;
        }
        if name.ends_with(".png") || name.ends_with(".jpg") {
            images += 1;
        } else if name.ends_with(".mp4") || name.ends_with(".webm") {
            videos += 1;
        }
    }
    let img_ratio = images as f64 / scene_count as f64;
    let vid_ratio = videos as f64 / scene_count as f64;
    clamp_score_1dp(((img_ratio + vid_ratio) / 2.0) * 10.0)
}

fn handle_rate_episode(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let episode_id = req_str(args, "episode_id")?;
    let Some(ep) = ctx.repo.get_episode(episode_id)? else {
        return Ok(json!({"error": "Episode not found"}));
    };

    let title = ep.get("title").and_then(Value::as_str).unwrap_or("");
    let scenes = ep
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let assets = ctx.repo.list_assets(episode_id)?;
    let config = load_config(Some(&ctx.config_dir))?;
    let (eval, _inputs) = evaluate_storyboard(episode_id, title, &scenes, &assets, &config)?;

    let mut weak_scenes: BTreeSet<i64> = BTreeSet::new();
    if let Some(arr) = eval.get("failing_scenes").and_then(Value::as_array) {
        for num in arr.iter().filter_map(value_as_i64) {
            weak_scenes.insert(num);
        }
    }
    if let Ok(rs) = load_rule_set(Some(&ctx.config_dir)) {
        for scene in &scenes {
            let prompt = scene
                .get("image_prompt")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| scene.get("visual_description").and_then(Value::as_str))
                .unwrap_or("");
            if !validate_image_prompt_with_rules(prompt, &rs).is_empty() {
                let num = scene
                    .get("number")
                    .or_else(|| scene.get("scene_number"))
                    .and_then(value_as_i64)
                    .unwrap_or(0);
                weak_scenes.insert(num);
            }
        }
    }

    let output_path = ep.get("output_path").and_then(Value::as_str);
    let asset_completeness = compute_asset_completeness(output_path, scenes.len());
    let total = eval.get("avg").and_then(Value::as_f64).unwrap_or(1.0);
    let passed = eval.get("pass").and_then(Value::as_bool).unwrap_or(false);

    Ok(json!({
        "episode_id": episode_id,
        "title": title,
        "scene_count": scenes.len(),
        "scores": eval.get("scores").cloned().unwrap_or_else(|| json!({})),
        "total": total,
        "passed": passed,
        "asset_completeness": asset_completeness,
        "scenes_needing_regeneration": weak_scenes.into_iter().collect::<Vec<_>>(),
        "notes": eval.get("notes").cloned().unwrap_or_else(|| json!([])),
        "note": "Heuristic rating — no prior improvement history consulted.",
    }))
}

async fn handle_regenerate_scenes(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let episode_id = req_str(args, "episode_id")?;
    let raw_numbers = args
        .get("scene_numbers")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            McpError::InvalidInput("Missing required array argument: scene_numbers".to_string())
        })?;
    let targets: BTreeSet<i64> = raw_numbers.iter().filter_map(value_as_i64).collect();
    let reason = opt_str_or(args, "reason", "").to_string();

    let Some(ep) = ctx.repo.get_episode(episode_id)? else {
        return Ok(json!({"error": "Episode not found"}));
    };

    let mut scenes = ep
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut regenerated = Vec::new();
    for scene in &mut scenes {
        if let Some(obj) = scene.as_object_mut() {
            let num = obj
                .get("number")
                .or_else(|| obj.get("scene_number"))
                .and_then(value_as_i64);
            if let Some(n) = num.filter(|n| targets.contains(n)) {
                obj.insert(
                    "asset_status".to_string(),
                    Value::String("pending".to_string()),
                );
                obj.remove("image_url");
                obj.remove("motion_prompt_result");
                regenerated.push(n);
            }
        }
    }

    ctx.repo
        .update_episode_storyboard(episode_id, &Value::Array(scenes))?;
    let job = ctx
        .repo
        .create_job(episode_id, "assets", None, None, None)?;
    let job_id = job
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::Runtime("Created job missing id".to_string()))?
        .to_string();

    let runner = build_job_runner(ctx);
    runner.run(&job_id, false).await?;

    Ok(json!({
        "regenerated_scenes": regenerated,
        "reason": reason,
        "job_id": job_id,
    }))
}
