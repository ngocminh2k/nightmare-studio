//! Autonomous Channel Manager Watchdog (12h/24h/48h), live benchmarks & D-127 strategy memory.
//!
//! Mirrors `app/analytics_watchdog.py` and reuses `studio_core::channel_manager` and
//! `studio_db::StudioRepository`.

use crate::adapters::base::http_get_json;
use crate::contracts::{ProviderError, ProviderResult};
use crate::youtube::{load_env, refresh_access_token, DEFAULT_YOUTUBE_API_BASE};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{json, Value as JsonValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use studio_core::channel_manager::{
    analyze_retention_dropoffs, build_strategy_patch_from_retention, diagnose_checkpoint,
    load_channel_manager_policy,
};
use studio_db::StudioRepository;

pub const DEFAULT_ANALYTICS_API_BASE: &str = "https://youtubeanalytics.googleapis.com/v2";

/// Load scene timestamps for retention mapping (prefers `story_alignment.json`, else `timeline.json`).
pub fn load_episode_timeline_scenes(output_dir: &Path) -> Vec<JsonValue> {
    let align_file = output_dir.join("story_alignment.json");
    if align_file.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&align_file) {
            if let Ok(parsed) = serde_json::from_str::<JsonValue>(&raw) {
                let scenes = match parsed {
                    JsonValue::Object(map) => {
                        map.get("scenes").and_then(JsonValue::as_array).cloned()
                    }
                    JsonValue::Array(arr) => Some(arr),
                    _ => None,
                };
                if let Some(arr) = scenes {
                    let objs: Vec<JsonValue> = arr.into_iter().filter(|v| v.is_object()).collect();
                    if !objs.is_empty() {
                        return objs;
                    }
                }
            }
        }
    }
    let tl_file = output_dir.join("timeline.json");
    if tl_file.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&tl_file) {
            if let Ok(JsonValue::Array(arr)) = serde_json::from_str::<JsonValue>(&raw) {
                return arr.into_iter().filter(|v| v.is_object()).collect();
            }
        }
    }
    Vec::new()
}

/// Fetch YouTube Analytics `audienceWatchRatio` by `elapsedVideoTimeRatio`.
pub async fn fetch_retention_curve(
    video_id: &str,
    access_token: &str,
    analytics_base: Option<&str>,
) -> Vec<(f64, f64)> {
    let base = analytics_base
        .unwrap_or(DEFAULT_ANALYTICS_API_BASE)
        .trim_end_matches('/');
    let end_date = Utc::now().format("%Y-%m-%d").to_string();
    let start_date = (Utc::now() - ChronoDuration::days(30))
        .format("%Y-%m-%d")
        .to_string();
    let filters = format!("video=={video_id}");
    let url = format!(
        "{base}/reports?ids={}&startDate={start_date}&endDate={end_date}&metrics=audienceWatchRatio&dimensions=elapsedVideoTimeRatio&filters={}&sort=elapsedVideoTimeRatio",
        urlencoding::encode("channel==MINE"),
        urlencoding::encode(&filters),
    );
    let mut hdr = BTreeMap::new();
    hdr.insert(
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    );
    let Ok(data) = http_get_json(&url, &hdr, 20.0, "youtube_analytics").await else {
        return Vec::new();
    };
    data.get("rows")
        .and_then(JsonValue::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    let arr = r.as_array()?;
                    if arr.len() < 2 {
                        return None;
                    }
                    Some((arr[0].as_f64()?, arr[1].as_f64()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Pull live YouTube Data API v3 stats + YouTube Analytics API v2 retention summary.
pub async fn fetch_youtube_checkpoint_metrics(
    video_id: &str,
    access_token: &str,
    api_base: Option<&str>,
    analytics_base: Option<&str>,
) -> ProviderResult<JsonValue> {
    let v_base = api_base
        .unwrap_or(DEFAULT_YOUTUBE_API_BASE)
        .trim_end_matches('/');
    let a_base = analytics_base
        .unwrap_or(DEFAULT_ANALYTICS_API_BASE)
        .trim_end_matches('/');
    let mut hdr = BTreeMap::new();
    hdr.insert(
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    );

    let v_data = http_get_json(
        &format!(
            "{v_base}/videos?part=statistics,snippet,status&id={}",
            urlencoding::encode(video_id)
        ),
        &hdr,
        20.0,
        "youtube",
    )
    .await?;
    let Some(first) = v_data
        .get("items")
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
    else {
        return Err(ProviderError::bad_output(
            "youtube",
            format!("Video not found on YouTube: {video_id}"),
        ));
    };

    let parse_u64 = |v: Option<&JsonValue>| -> u64 {
        match v {
            Some(JsonValue::Number(n)) => n.as_u64().unwrap_or(0),
            Some(JsonValue::String(s)) => s.parse().unwrap_or(0),
            _ => 0,
        }
    };
    let st = first.get("statistics");
    let sn = first.get("snippet");
    let status_block = first.get("status");

    let mut metrics = json!({
        "views": parse_u64(st.and_then(|s| s.get("viewCount"))),
        "likes": parse_u64(st.and_then(|s| s.get("likeCount"))),
        "comments": parse_u64(st.and_then(|s| s.get("commentCount"))),
        "privacy": status_block.and_then(|s| s.get("privacyStatus")).and_then(JsonValue::as_str).unwrap_or(""),
        "publish_at": status_block.and_then(|s| s.get("publishAt")).cloned().unwrap_or(JsonValue::Null),
        "published_at": sn.and_then(|s| s.get("publishedAt")).cloned().unwrap_or(JsonValue::Null),
        "title": sn.and_then(|s| s.get("title")).and_then(JsonValue::as_str).unwrap_or(""),
        "impressions": 0,
        "ctr_pct": JsonValue::Null,
        "avg_view_pct": JsonValue::Null,
        "avg_view_duration_s": JsonValue::Null,
    });

    let end_date = Utc::now().format("%Y-%m-%d").to_string();
    let start_date = (Utc::now() - ChronoDuration::days(30))
        .format("%Y-%m-%d")
        .to_string();
    let filters = format!("video=={video_id}");
    let a_url = format!(
        "{a_base}/reports?ids={}&startDate={start_date}&endDate={end_date}&metrics=views,estimatedMinutesWatched,averageViewDuration,averageViewPercentage&filters={}",
        urlencoding::encode("channel==MINE"),
        urlencoding::encode(&filters),
    );
    match http_get_json(&a_url, &hdr, 20.0, "youtube_analytics").await {
        Ok(a_data) => {
            if let Some(row) = a_data
                .get("rows")
                .and_then(JsonValue::as_array)
                .and_then(|r| r.first())
                .and_then(JsonValue::as_array)
            {
                if let Some(obj) = metrics.as_object_mut() {
                    if let Some(v) = row.first().and_then(JsonValue::as_u64) {
                        obj.insert("analytics_views".to_string(), json!(v));
                    }
                    if let Some(d) = row.get(2).and_then(JsonValue::as_f64) {
                        obj.insert("avg_view_duration_s".to_string(), json!(d));
                    }
                    if let Some(p) = row.get(3).and_then(JsonValue::as_f64) {
                        obj.insert("avg_view_pct".to_string(), json!(p));
                    }
                }
            }
        }
        Err(err) => {
            if let Some(obj) = metrics.as_object_mut() {
                obj.insert(
                    "analytics_note".to_string(),
                    json!(format!("Analytics unavailable: {err}")),
                );
            }
        }
    }
    Ok(metrics)
}

/// Resolve checkpoint window (`12`, `24`, or `48` hours).
pub fn resolve_checkpoint_hours(metrics: &JsonValue, explicit_hours: Option<i64>) -> i64 {
    if let Some(h @ (12 | 24 | 48)) = explicit_hours {
        return h;
    }
    if let Some(pub_raw) = metrics.get("published_at").and_then(JsonValue::as_str) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(pub_raw) {
            let age_hours = (Utc::now() - dt.with_timezone(&Utc)).num_seconds() as f64 / 3600.0;
            if age_hours >= 48.0 {
                return 48;
            }
            if age_hours >= 24.0 {
                return 24;
            }
        }
    }
    12
}

/// Execute one Channel Manager Watchdog cycle for an episode and apply D-127 feedback.
#[allow(clippy::too_many_arguments)]
pub async fn run_watchdog_for_episode(
    repo: &StudioRepository,
    outputs_root: &Path,
    episode_id: &str,
    video_id: &str,
    checkpoint_hours: Option<i64>,
    access_token: Option<&str>,
    impressions: Option<u64>,
    ctr_pct: Option<f64>,
    env_path: Option<&Path>,
    api_base: Option<&str>,
    analytics_base: Option<&str>,
) -> ProviderResult<JsonValue> {
    let token = match access_token {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => {
            let env_file = env_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".env"));
            refresh_access_token(&load_env(&env_file), None).await?
        }
    };
    let mut metrics =
        fetch_youtube_checkpoint_metrics(video_id, &token, api_base, analytics_base).await?;
    if let Some(obj) = metrics.as_object_mut() {
        if let Some(imp) = impressions {
            obj.insert("impressions".to_string(), json!(imp));
        }
        if let Some(ctr) = ctr_pct {
            obj.insert("ctr_pct".to_string(), json!(ctr));
        }
    }

    let resolved_hours = resolve_checkpoint_hours(&metrics, checkpoint_hours);
    let timeline = load_episode_timeline_scenes(&outputs_root.join(episode_id));
    let curve = fetch_retention_curve(video_id, &token, analytics_base).await;
    let mut retention_analysis = json!({
        "hook_30s_retention": JsonValue::Null,
        "cliff_drops": [],
        "content_directives": [],
    });
    if !curve.is_empty() && !timeline.is_empty() {
        retention_analysis = analyze_retention_dropoffs(&curve, &timeline, 0.08, 3);
        if let Some(obj) = metrics.as_object_mut() {
            obj.insert("retention_analysis".to_string(), retention_analysis.clone());
            obj.insert("retention_curve_points".to_string(), json!(curve.len()));
        }
    }

    let diagnosis = diagnose_checkpoint(resolved_hours, &metrics, None)?;
    let checkpoint = repo
        .record_video_checkpoint(
            episode_id,
            video_id,
            resolved_hours,
            &metrics,
            &diagnosis,
            "channel_manager",
        )
        .map_err(|e| {
            ProviderError::bad_output("watchdog", format!("DB checkpoint write failed: {e}"))
        })?;

    let mut strategy_updated = false;
    let has_directives = retention_analysis
        .get("content_directives")
        .and_then(JsonValue::as_array)
        .is_some_and(|a| !a.is_empty());
    if has_directives {
        if let Ok(Some(ep)) = repo.get_episode(episode_id) {
            if let Some(project_id) = ep.get("project_id").and_then(JsonValue::as_str) {
                let existing_row = repo.get_strategy(project_id).ok().flatten();
                let existing_dict = existing_row
                    .as_ref()
                    .and_then(|r| r.get("strategy").filter(|v| v.is_object()).or(Some(r)));
                let patched = build_strategy_patch_from_retention(
                    episode_id,
                    video_id,
                    &retention_analysis,
                    existing_dict,
                );
                let cliff_count = retention_analysis
                    .get("cliff_drops")
                    .and_then(JsonValue::as_array)
                    .map(|a| a.len())
                    .unwrap_or(0);
                let evidence = json!({
                    "video_id": video_id,
                    "checkpoint_hours": resolved_hours,
                    "hook_30s_retention": retention_analysis.get("hook_30s_retention").cloned().unwrap_or(JsonValue::Null),
                    "cliff_count": cliff_count,
                });
                let rationale = format!(
                    "Automated {resolved_hours}h retention drop-off feedback from {video_id}"
                );
                if repo
                    .update_strategy(project_id, &patched, &rationale, &evidence, "orchestrator")
                    .is_ok()
                {
                    strategy_updated = true;
                }
                if let Some(directives) = retention_analysis
                    .get("content_directives")
                    .and_then(JsonValue::as_array)
                {
                    let existing_lessons: std::collections::HashSet<String> = repo
                        .list_channel_learnings(Some(project_id), 200)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|l| {
                            l.get("episode_id").and_then(JsonValue::as_str) == Some(episode_id)
                        })
                        .filter_map(|l| {
                            l.get("lesson")
                                .and_then(JsonValue::as_str)
                                .map(str::to_string)
                        })
                        .collect();
                    for dir in directives {
                        let lesson = match dir {
                            JsonValue::String(s) => s.trim().to_string(),
                            JsonValue::Object(m) => m
                                .get("instruction")
                                .or_else(|| m.get("action"))
                                .or_else(|| m.get("directive"))
                                .or_else(|| m.get("reason"))
                                .and_then(JsonValue::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_string(),
                            _ => String::new(),
                        };
                        if !lesson.is_empty() && !existing_lessons.contains(&lesson) {
                            let _ = repo.add_channel_learning(
                                project_id,
                                "retention_dropoff",
                                &lesson,
                                Some(episode_id),
                                Some(&evidence),
                            );
                        }
                    }
                }
            }
        }
    }

    Ok(json!({
        "episode_id": episode_id,
        "video_id": video_id,
        "checkpoint_hours": resolved_hours,
        "checkpoint": checkpoint,
        "retention_analysis": retention_analysis,
        "strategy_updated": strategy_updated,
    }))
}

/// Scan all uploaded YouTube episodes (or a single episode) and record Watchdog checkpoints.
#[allow(clippy::too_many_arguments)]
pub async fn sync_all_video_checkpoints(
    repo: &StudioRepository,
    outputs_root: &Path,
    episode_id: Option<&str>,
    checkpoint_hours: Option<i64>,
    impressions: Option<u64>,
    ctr_pct: Option<f64>,
    include_scheduled: bool,
    access_token: Option<&str>,
    env_path: Option<&Path>,
    api_base: Option<&str>,
    analytics_base: Option<&str>,
) -> ProviderResult<JsonValue> {
    let token = match access_token {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => {
            let env_file = env_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".env"));
            refresh_access_token(&load_env(&env_file), None).await?
        }
    };

    let episodes: Vec<JsonValue> = match episode_id {
        Some(eid) => repo.get_episode(eid).ok().flatten().into_iter().collect(),
        None => repo.list_episodes(None).unwrap_or_default(),
    };

    let mut targets = Vec::new();
    for ep in episodes {
        let Some(eid) = ep.get("id").and_then(JsonValue::as_str) else {
            continue;
        };
        let pub_file = outputs_root.join(eid).join("youtube_publication.json");
        if !pub_file.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&pub_file) else {
            continue;
        };
        let Ok(pub_json) = serde_json::from_str::<JsonValue>(&raw) else {
            continue;
        };
        let vid = pub_json
            .get("youtube_video_id")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if vid.is_empty() {
            continue;
        }
        if !include_scheduled {
            if let Some(pa) = pub_json.get("publish_at").and_then(JsonValue::as_str) {
                if let Ok(dt) = DateTime::parse_from_rfc3339(pa) {
                    if dt.with_timezone(&Utc) > Utc::now() {
                        continue;
                    }
                }
            }
        }
        targets.push((eid.to_string(), vid));
    }

    let mut results = Vec::new();
    let mut errors = Vec::new();
    for (eid, vid) in targets {
        match run_watchdog_for_episode(
            repo,
            outputs_root,
            &eid,
            &vid,
            checkpoint_hours,
            Some(&token),
            if episode_id.is_some() {
                impressions
            } else {
                None
            },
            if episode_id.is_some() { ctr_pct } else { None },
            env_path,
            api_base,
            analytics_base,
        )
        .await
        {
            Ok(res) => results.push(res),
            Err(err) => {
                errors.push(json!({"episode_id": eid, "video_id": vid, "error": err.to_string()}))
            }
        }
    }

    let analysis = run_self_analysis_and_persist(
        repo,
        "",
        &outputs_root
            .parent()
            .unwrap_or_else(|| Path::new("data"))
            .join("youtube_seo_evidence.json"),
    )
    .ok();

    Ok(json!({
        "scanned_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "checked_count": results.len(),
        "error_count": errors.len(),
        "results": results,
        "errors": errors,
        "self_analysis": analysis,
    }))
}

/// Run the pure autonomous channel & niche strategist and persist only non-duplicate lessons
/// into `channel_learnings`.
pub fn run_self_analysis_and_persist(
    repo: &StudioRepository,
    project_id: &str,
    evidence_path: &Path,
) -> ProviderResult<JsonValue> {
    let db_err = |e: studio_db::DbError| ProviderError::unavailable("watchdog", e.to_string());
    let eff_pid = if !project_id.trim().is_empty() {
        project_id.trim().to_string()
    } else {
        repo.list_projects()
            .map_err(db_err)?
            .first()
            .and_then(|p| p.get("id").and_then(JsonValue::as_str))
            .unwrap_or("")
            .to_string()
    };
    let episodes = repo
        .list_episodes(if eff_pid.is_empty() {
            None
        } else {
            Some(eff_pid.as_str())
        })
        .map_err(db_err)?;
    let mut checkpoints = Vec::new();
    for ep in &episodes {
        if let Some(eid) = ep.get("id").and_then(JsonValue::as_str) {
            if let Ok(mut rows) = repo.list_video_checkpoints(eid) {
                checkpoints.append(&mut rows);
            }
        }
    }
    let seo_evidence: JsonValue = if evidence_path.is_file() {
        serde_json::from_str(&std::fs::read_to_string(evidence_path)?).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    let thresholds: JsonValue = Path::new("config/prompt/channel_manager.yaml")
        .is_file()
        .then(|| std::fs::read_to_string("config/prompt/channel_manager.yaml").ok())
        .flatten()
        .and_then(|raw| serde_yaml::from_str::<JsonValue>(&raw).ok())
        .and_then(|doc| doc.get("diagnostic_thresholds").cloned())
        .unwrap_or_else(|| json!({"min_ctr_pct": 4.0, "min_avg_view_pct": 35.0}));

    let mut report = studio_core::channel_strategist::analyze_channel_and_niche(
        &checkpoints,
        &episodes,
        &seo_evidence,
        &thresholds,
    );

    let existing_rows = repo
        .list_channel_learnings(
            if eff_pid.is_empty() {
                None
            } else {
                Some(eff_pid.as_str())
            },
            200,
        )
        .map_err(db_err)?;
    let mut existing_lessons: std::collections::HashSet<String> = existing_rows
        .iter()
        .filter_map(|r| r.get("lesson").and_then(JsonValue::as_str))
        .map(|s| s.trim().to_string())
        .collect();

    let mut persisted_count = 0usize;
    if !eff_pid.is_empty() {
        if let Some(items) = report
            .get("generated_learnings")
            .and_then(JsonValue::as_array)
        {
            for item in items {
                let lesson = item
                    .get("lesson")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim();
                let category = item
                    .get("category")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("packaging");
                if lesson.is_empty() || existing_lessons.contains(lesson) {
                    continue;
                }
                let ev = item.get("evidence");
                if repo
                    .add_channel_learning(&eff_pid, category, lesson, None, ev)
                    .is_ok()
                {
                    existing_lessons.insert(lesson.to_string());
                    persisted_count += 1;
                }
            }
        }
    }
    if let Some(obj) = report.as_object_mut() {
        obj.insert("project_id".to_string(), json!(eff_pid));
        obj.insert("persisted_new_learnings".to_string(), json!(persisted_count));
    }
    Ok(report)
}

/// Fetch live subscribers, total views & top recent viral videos for benchmark channels.
pub async fn fetch_live_benchmark_channels(
    benchmarks: Option<&[JsonValue]>,
    out_path: &Path,
    access_token: &str,
    api_base: Option<&str>,
) -> ProviderResult<JsonValue> {
    let base = api_base
        .unwrap_or(DEFAULT_YOUTUBE_API_BASE)
        .trim_end_matches('/');
    let mut hdr = BTreeMap::new();
    hdr.insert(
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    );

    let policy_owned: Vec<JsonValue> = match benchmarks {
        Some(slice) => slice.to_vec(),
        None => load_channel_manager_policy(None)
            .ok()
            .and_then(|p| {
                p.get("benchmark_channels")
                    .and_then(JsonValue::as_array)
                    .cloned()
            })
            .unwrap_or_default(),
    };

    let parse_u64 = |v: Option<&JsonValue>| -> u64 {
        match v {
            Some(JsonValue::Number(n)) => n.as_u64().unwrap_or(0),
            Some(JsonValue::String(s)) => s.parse().unwrap_or(0),
            _ => 0,
        }
    };

    let mut enriched = Vec::new();
    for entry in policy_owned {
        let handle = entry
            .get("handle")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        let focus = entry
            .get("focus")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        if handle.is_empty() {
            continue;
        }
        let mut row = json!({
            "handle": handle,
            "focus": focus,
            "channel_url": format!("https://www.youtube.com/{handle}"),
            "title": handle,
            "subscribers": 0,
            "total_views": 0,
            "video_count": 0,
            "top_videos": [],
        });
        let cand = if handle.starts_with('@') {
            handle.to_string()
        } else {
            format!("@{}", handle.replace(' ', ""))
        };
        let mut items = http_get_json(
            &format!(
                "{base}/channels?part=snippet,statistics,contentDetails&forHandle={}",
                urlencoding::encode(&cand)
            ),
            &hdr,
            20.0,
            "youtube",
        )
        .await
        .ok()
        .and_then(|d| d.get("items").and_then(JsonValue::as_array).cloned())
        .unwrap_or_default();

        if items.is_empty() {
            if let Ok(srch) = http_get_json(
                &format!(
                    "{base}/search?part=snippet&type=channel&maxResults=1&q={}",
                    urlencoding::encode(handle)
                ),
                &hdr,
                20.0,
                "youtube",
            )
            .await
            {
                if let Some(cid) = srch
                    .get("items")
                    .and_then(JsonValue::as_array)
                    .and_then(|a| a.first())
                    .and_then(|i| i.get("id"))
                    .and_then(|id| id.get("channelId"))
                    .and_then(JsonValue::as_str)
                {
                    if let Ok(ch_data) = http_get_json(
                        &format!(
                            "{base}/channels?part=snippet,statistics,contentDetails&id={}",
                            urlencoding::encode(cid)
                        ),
                        &hdr,
                        20.0,
                        "youtube",
                    )
                    .await
                    {
                        items = ch_data
                            .get("items")
                            .and_then(JsonValue::as_array)
                            .cloned()
                            .unwrap_or_default();
                        if let Some(obj) = row.as_object_mut() {
                            obj.insert(
                                "channel_url".to_string(),
                                json!(format!("https://www.youtube.com/channel/{cid}")),
                            );
                        }
                    }
                }
            }
        } else if let Some(obj) = row.as_object_mut() {
            obj.insert(
                "channel_url".to_string(),
                json!(format!("https://www.youtube.com/{cand}")),
            );
        }

        if let Some(ch) = items.first() {
            let sn = ch.get("snippet");
            let st = ch.get("statistics");
            if let Some(obj) = row.as_object_mut() {
                obj.insert(
                    "channel_id".to_string(),
                    json!(ch.get("id").and_then(JsonValue::as_str).unwrap_or("")),
                );
                obj.insert(
                    "title".to_string(),
                    json!(sn
                        .and_then(|s| s.get("title"))
                        .and_then(JsonValue::as_str)
                        .unwrap_or(handle)),
                );
                obj.insert(
                    "subscribers".to_string(),
                    json!(parse_u64(st.and_then(|s| s.get("subscriberCount")))),
                );
                obj.insert(
                    "total_views".to_string(),
                    json!(parse_u64(st.and_then(|s| s.get("viewCount")))),
                );
                obj.insert(
                    "video_count".to_string(),
                    json!(parse_u64(st.and_then(|s| s.get("videoCount")))),
                );
            }
            if let Some(uploads_id) = ch
                .get("contentDetails")
                .and_then(|c| c.get("relatedPlaylists"))
                .and_then(|r| r.get("uploads"))
                .and_then(JsonValue::as_str)
            {
                if let Ok(pl) = http_get_json(
                    &format!(
                        "{base}/playlistItems?part=snippet&playlistId={}&maxResults=10",
                        urlencoding::encode(uploads_id)
                    ),
                    &hdr,
                    20.0,
                    "youtube",
                )
                .await
                {
                    let vids: Vec<String> = pl
                        .get("items")
                        .and_then(JsonValue::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|it| {
                                    it.get("snippet")
                                        .and_then(|s| s.get("resourceId"))
                                        .and_then(|r| r.get("videoId"))
                                        .and_then(JsonValue::as_str)
                                        .map(str::to_string)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if !vids.is_empty() {
                        if let Ok(vdet) = http_get_json(
                            &format!(
                                "{base}/videos?part=snippet,statistics&id={}",
                                vids.join(",")
                            ),
                            &hdr,
                            20.0,
                            "youtube",
                        )
                        .await
                        {
                            let mut parsed: Vec<JsonValue> = vdet
                                .get("items")
                                .and_then(JsonValue::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .map(|vit| {
                                            let vsn = vit.get("snippet");
                                            let vst = vit.get("statistics");
                                            let thumb = vsn
                                                .and_then(|s| s.get("thumbnails"))
                                                .and_then(|t| t.get("medium").or_else(|| t.get("default")))
                                                .and_then(|m| m.get("url"))
                                                .and_then(JsonValue::as_str)
                                                .unwrap_or("");
                                            let vid = vit.get("id").and_then(JsonValue::as_str).unwrap_or("");
                                            json!({
                                                "video_id": vid,
                                                "title": vsn.and_then(|s| s.get("title")).and_then(JsonValue::as_str).unwrap_or(""),
                                                "views": parse_u64(vst.and_then(|s| s.get("viewCount"))),
                                                "published_at": vsn.and_then(|s| s.get("publishedAt")).cloned().unwrap_or(JsonValue::Null),
                                                "thumbnail_url": thumb,
                                                "watch_url": format!("https://www.youtube.com/watch?v={vid}"),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            parsed.sort_by_key(|v| {
                                std::cmp::Reverse(
                                    v.get("views").and_then(JsonValue::as_u64).unwrap_or(0),
                                )
                            });
                            parsed.truncate(3);
                            if let Some(obj) = row.as_object_mut() {
                                obj.insert("top_videos".to_string(), JsonValue::Array(parsed));
                            }
                        }
                    }
                }
            }
        }
        enriched.push(row);
    }

    let payload = json!({
        "generated_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "channels": enriched,
    });
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        out_path,
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()),
    )?;
    Ok(payload)
}

/// Format active D-127 retention directives + channel learnings for LLM script prompts.
pub fn format_strategy_memory_for_prompt(
    repo: &StudioRepository,
    project_id: &str,
    max_learnings: usize,
) -> String {
    if project_id.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();

    if let Ok(Some(strategy_row)) = repo.get_strategy(project_id) {
        let strategy_dict = strategy_row
            .get("strategy")
            .filter(|v| v.is_object())
            .unwrap_or(&strategy_row);
        if let Some(directives) = strategy_dict
            .get("retention_feedback")
            .and_then(|rf| rf.get("content_directives"))
            .and_then(JsonValue::as_array)
        {
            if !directives.is_empty() {
                lines.push("ACTIVE RETENTION DIRECTIVES (D-127 — apply strictly when writing this episode):".to_string());
                for d in directives.iter().take(6) {
                    if let Some(instr) = d.get("instruction").and_then(JsonValue::as_str) {
                        let role = d
                            .get("target_role")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("narrator")
                            .to_ascii_uppercase();
                        let prio = d
                            .get("priority")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("medium")
                            .to_ascii_uppercase();
                        lines.push(format!("- [{role} / {prio}] {instr}"));
                    }
                }
            }
        }
    }

    if let Ok(learnings) = repo.list_channel_learnings(Some(project_id), max_learnings) {
        if !learnings.is_empty() {
            lines.push("CHANNEL MEMORY & PROVEN LEARNINGS:".to_string());
            for item in learnings {
                let lesson = item
                    .get("lesson")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim();
                let cat = item
                    .get("category")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("general")
                    .trim();
                if !lesson.is_empty() {
                    lines.push(format!("- ({cat}) {lesson}"));
                }
            }
        }
    }

    lines.join("\n").trim().to_string()
}
