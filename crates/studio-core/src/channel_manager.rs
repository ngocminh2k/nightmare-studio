//! Agent #8 Channel Manager: adversarial pre-publish packaging critic &
//! 12h/24h/48h YouTube performance diagnostic evaluator (D-96, D-125, D-127).
//!
//! Mirrors `app/channel_manager.py`. All thresholds and rules live in
//! `config/prompt/channel_manager.yaml`. Pure, immutable evaluation logic.

use crate::config_loader::{default_config_root, yaml_to_json, ConfigError};
use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use serde_yaml::Value as YamlValue;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub fn default_channel_manager_policy_path() -> PathBuf {
    default_config_root()
        .join("prompt")
        .join("channel_manager.yaml")
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round_ties_even() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round_ties_even() / 10000.0
}

fn as_i64(val: Option<&JsonValue>, default: i64) -> i64 {
    val.and_then(|v| {
        if v.is_boolean() {
            None
        } else {
            v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
        }
    })
    .unwrap_or(default)
}

fn as_f64_opt(val: Option<&JsonValue>) -> Option<f64> {
    val.and_then(|v| {
        if v.is_null() || v.is_boolean() {
            None
        } else {
            v.as_f64()
        }
    })
}

fn as_f64(val: Option<&JsonValue>, default: f64) -> f64 {
    as_f64_opt(val).unwrap_or(default)
}

fn str_list(val: Option<&JsonValue>) -> Vec<String> {
    val.and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn load_channel_manager_policy(path: Option<&Path>) -> Result<JsonValue, ConfigError> {
    let target = path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_channel_manager_policy_path);
    let text = fs::read_to_string(&target)
        .map_err(|e| ConfigError::new(format!("Cannot read {}: {e}", target.display())))?;
    let yaml: YamlValue = serde_yaml::from_str(&text)
        .map_err(|e| ConfigError::new(format!("Invalid YAML {}: {e}", target.display())))?;
    let json = yaml_to_json(&yaml);
    if !json.is_object() {
        return Err(ConfigError::new(format!(
            "Channel manager policy must be a YAML mapping: {}",
            target.display()
        )));
    }
    Ok(json)
}

fn add_violation(violations: &mut Vec<JsonValue>, code: &str, message: String) {
    violations.push(json!({"code": code, "message": message}));
}

fn validate_thumbnail(
    thumb: &JsonMap<String, JsonValue>,
    rules: &JsonValue,
    violations: &mut Vec<JsonValue>,
) {
    let layout = thumb
        .get("layout")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let aesthetic = thumb
        .get("aesthetic")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let text = thumb
        .get("text")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let word_count = text.split_whitespace().count();

    let required_layout = rules
        .get("required_layout")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if layout != required_layout {
        add_violation(
            violations,
            "invalid_thumbnail_layout",
            format!("Thumbnail layout must be '{required_layout}' (got '{layout}')."),
        );
    }

    let allowed = str_list(rules.get("allowed_aesthetics"));
    let forbidden = str_list(rules.get("forbidden_aesthetics"));
    if forbidden.iter().any(|f| f == aesthetic) {
        add_violation(
            violations,
            "forbidden_thumbnail_aesthetic",
            format!("Thumbnail aesthetic '{aesthetic}' is banned; use one of {allowed:?}."),
        );
    } else if !allowed.iter().any(|a| a == aesthetic) {
        add_violation(
            violations,
            "unapproved_thumbnail_aesthetic",
            format!("Thumbnail aesthetic '{aesthetic}' is not in allowed_aesthetics."),
        );
    }

    let max_words = as_i64(rules.get("max_words"), 4) as usize;
    if word_count > max_words {
        add_violation(
            violations,
            "thumbnail_too_many_words",
            format!(
                "Thumbnail text has {word_count} words (max {max_words} for mobile legibility)."
            ),
        );
    }

    let req_w = as_i64(rules.get("required_width"), 1280);
    let req_h = as_i64(rules.get("required_height"), 720);
    if as_i64(thumb.get("width"), 0) != req_w || as_i64(thumb.get("height"), 0) != req_h {
        add_violation(
            violations,
            "invalid_thumbnail_dimensions",
            "Thumbnail must be exactly 1280x720.".to_string(),
        );
    }

    let max_bytes = as_i64(rules.get("max_bytes"), 2_000_000);
    if as_i64(thumb.get("file_size_bytes"), 0) > max_bytes {
        add_violation(
            violations,
            "thumbnail_too_large",
            "Thumbnail exceeds YouTube 2 MB limit.".to_string(),
        );
    }
}

fn validate_title_and_metadata(
    package: &JsonValue,
    policy: &JsonValue,
    violations: &mut Vec<JsonValue>,
    warnings: &mut Vec<String>,
) {
    let empty = JsonValue::Object(JsonMap::new());
    let t_rules = policy.get("title_rules").unwrap_or(&empty);
    let p_rules = policy.get("packaging_rules").unwrap_or(&empty);

    let title = package
        .get("title")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let desc = package
        .get("description")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let tags = str_list(package.get("tags"));

    let min_chars = as_i64(t_rules.get("min_chars"), 22) as usize;
    let max_chars = as_i64(t_rules.get("max_chars"), 78) as usize;
    let title_len = title.chars().count();
    if !(min_chars..=max_chars).contains(&title_len) {
        add_violation(
            violations,
            "invalid_title_length",
            format!("Title length {title_len} outside [{min_chars}, {max_chars}]."),
        );
    }

    let upper_title = title.to_uppercase();
    for bad in str_list(t_rules.get("forbidden_substrings")) {
        if upper_title.contains(&bad.to_uppercase()) {
            add_violation(
                violations,
                "forbidden_title_clickbait",
                format!("Title contains banned phrase '{bad}'."),
            );
        }
    }

    let max_pipes = as_i64(t_rules.get("max_pipe_separators"), 1) as usize;
    if title.matches('|').count() > max_pipes {
        add_violation(
            violations,
            "excessive_title_pipes",
            "Title uses too many '|' separators.".to_string(),
        );
    }

    if p_rules
        .get("require_chapters_start_zero")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
        && !desc.contains("00:00")
    {
        add_violation(
            violations,
            "missing_chapters_zero",
            "Description must include chapters starting at 00:00.".to_string(),
        );
    }

    let min_tags = as_i64(p_rules.get("min_tags"), 8) as usize;
    if tags.len() < min_tags {
        add_violation(
            violations,
            "too_few_tags",
            format!("Provide at least {min_tags} relevant tags."),
        );
    }

    let max_tags_chars = as_i64(p_rules.get("max_tags_total_chars"), 500) as usize;
    let total_tag_chars: usize = tags.iter().map(|t| t.chars().count()).sum();
    if total_tag_chars > max_tags_chars {
        add_violation(
            violations,
            "tags_exceed_500_chars",
            "Combined tag characters exceed YouTube's 500-char limit.".to_string(),
        );
    }

    let audited = str_list(package.get("benchmark_channels_audited"));
    if p_rules
        .get("require_benchmark_audit")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
        && audited.is_empty()
    {
        add_violation(
            violations,
            "missing_benchmark_audit",
            "Channel Manager must audit benchmark channels before approval.".to_string(),
        );
    }

    let backup = package
        .get("backup_thumbnail_path")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    if p_rules
        .get("require_backup_thumbnail_for_ab")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
        && backup.is_empty()
    {
        warnings.push("No backup thumbnail attached for 12h/24h A/B CTR swap.".to_string());
    }
}

/// Adversarially validate a YouTube packaging bundle before upload.
pub fn validate_packaging_submission(
    package: &JsonValue,
    policy: Option<&JsonValue>,
) -> Result<JsonValue, ConfigError> {
    let owned;
    let pol = match policy {
        Some(p) => p,
        None => {
            owned = load_channel_manager_policy(None)?;
            &owned
        }
    };
    let mut violations = Vec::new();
    let mut warnings = Vec::new();

    match package.get("thumbnail").and_then(JsonValue::as_object) {
        None => add_violation(
            &mut violations,
            "missing_thumbnail",
            "Package must include a thumbnail metadata dict.".to_string(),
        ),
        Some(thumb) => {
            let empty = JsonValue::Object(JsonMap::new());
            let t_rules = pol.get("thumbnail_rules").unwrap_or(&empty);
            validate_thumbnail(thumb, t_rules, &mut violations);
        }
    }

    validate_title_and_metadata(package, pol, &mut violations, &mut warnings);

    let score = round2(10.0 - 1.5 * violations.len() as f64 - 0.3 * warnings.len() as f64).max(1.0);
    let verdict = if violations.is_empty() {
        "approve"
    } else {
        "reject"
    };
    let critique = package
        .get("critique_notes")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();

    Ok(json!({
        "verdict": verdict,
        "score": score,
        "violations": violations,
        "warnings": warnings,
        "critique_notes": critique,
    }))
}

/// Diagnose 12h / 24h / 48h YouTube performance and prescribe next action.
pub fn diagnose_checkpoint(
    checkpoint_hours: i64,
    metrics: &JsonValue,
    policy: Option<&JsonValue>,
) -> Result<JsonValue, ConfigError> {
    let owned;
    let pol = match policy {
        Some(p) => p,
        None => {
            owned = load_channel_manager_policy(None)?;
            &owned
        }
    };

    let schedule: Vec<i64> = pol
        .get("checkpoint_schedule_hours")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(JsonValue::as_i64).collect())
        .filter(|v: &Vec<i64>| !v.is_empty())
        .unwrap_or_else(|| vec![12, 24, 48]);
    if !schedule.contains(&checkpoint_hours) {
        return Err(ConfigError::new(format!(
            "checkpoint_hours must be one of {schedule:?}, got {checkpoint_hours}."
        )));
    }

    let empty = JsonValue::Object(JsonMap::new());
    let th = pol.get("diagnostic_thresholds").unwrap_or(&empty);
    let views = as_i64(metrics.get("views"), 0);
    let impressions = as_i64(metrics.get("impressions"), 0);
    let ctr_pct = as_f64_opt(metrics.get("ctr_pct"));
    let avg_view_pct = as_f64_opt(metrics.get("avg_view_pct"));
    let privacy = metrics
        .get("privacy")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let min_imp_ctr = as_i64(th.get("min_impressions_for_ctr_verdict"), 200);
    let min_ctr = as_f64(th.get("min_ctr_pct"), 4.0);
    let healthy_ctr = as_f64(th.get("healthy_ctr_pct"), 6.0);
    let min_views_ret = as_i64(th.get("min_views_for_retention_verdict"), 50);
    let min_ret = as_f64(th.get("min_avg_view_pct"), 35.0);
    let healthy_ret = as_f64(th.get("healthy_avg_view_pct"), 45.0);
    let min_dist = as_i64(th.get("min_12h_impressions_distribution"), 100);

    if impressions >= min_imp_ctr {
        if let Some(ctr) = ctr_pct {
            if ctr < min_ctr {
                return Ok(json!({
                    "checkpoint_hours": checkpoint_hours,
                    "health": "needs_packaging_swap",
                    "recommended_action": "swap_thumbnail_and_title",
                    "reasons": [format!("CTR {ctr:.2}% < {min_ctr:.1}% across {impressions} impressions.")],
                    "learning_summary": format!("At {checkpoint_hours}h, CTR underperformed ({ctr:.2}%) -> trigger Variant B thumbnail/title swap."),
                }));
            }
        }
    }

    if views >= min_views_ret {
        if let Some(avp) = avg_view_pct {
            if avp < min_ret {
                return Ok(json!({
                    "checkpoint_hours": checkpoint_hours,
                    "health": "needs_hook_fix",
                    "recommended_action": "audit_opening_hook_30s",
                    "reasons": [format!("Avg view percentage {avp:.1}% < {min_ret:.1}% across {views} views.")],
                    "learning_summary": format!("At {checkpoint_hours}h, retention dropped ({avp:.1}%) -> tighten first 30s hook & pacing in Narrator/Director."),
                }));
            }
        }
    }

    if views >= 5 {
        if let Some(avp) = avg_view_pct {
            if avp < 15.0 {
                return Ok(json!({
                    "checkpoint_hours": checkpoint_hours,
                    "health": "needs_hook_fix",
                    "recommended_action": "audit_opening_hook_30s",
                    "reasons": [format!("Severe early drop-off: AVP {avp:.1}% across {views} views.")],
                    "learning_summary": format!("At {checkpoint_hours}h, severe early drop-off (AVP {avp:.1}% across {views} views) -> tighten opening 15-30s hook & visual motion."),
                }));
            }
        }
    }

    if impressions > 0 && impressions < min_dist {
        return Ok(json!({
            "checkpoint_hours": checkpoint_hours,
            "health": "low_distribution",
            "recommended_action": "check_seo_tags_and_topic_demand",
            "reasons": [format!("Impressions ({impressions}) below distribution floor ({min_dist}).")],
            "learning_summary": format!("At {checkpoint_hours}h, impressions stalled ({impressions}) -> refresh tags/title topic keywords against benchmark channels."),
        }));
    }

    if privacy == "public" && checkpoint_hours >= 24 && views < 10 && impressions == 0 {
        return Ok(json!({
            "checkpoint_hours": checkpoint_hours,
            "health": "low_distribution",
            "recommended_action": "refresh_packaging_and_topic_seo",
            "reasons": [format!("Public video stalled at {views} views after {checkpoint_hours}h (0 tracked impressions).")],
            "learning_summary": format!("At {checkpoint_hours}h public, video stalled at {views} views (0 tracked impressions) -> rework thumbnail contrast, title hook & SEO keywords."),
        }));
    }

    if let (Some(ctr), Some(avp)) = (ctr_pct, avg_view_pct) {
        if ctr >= healthy_ctr && avp >= healthy_ret {
            return Ok(json!({
                "checkpoint_hours": checkpoint_hours,
                "health": "healthy",
                "recommended_action": "scale_winning_format",
                "reasons": [format!("Strong CTR ({ctr:.2}%) and retention ({avp:.1}%).")],
                "learning_summary": format!("At {checkpoint_hours}h, winning combo (CTR {ctr:.2}%, AVP {avp:.1}%) -> replicate packaging & topic pattern."),
            }));
        }
    }

    Ok(json!({
        "checkpoint_hours": checkpoint_hours,
        "health": "monitoring",
        "recommended_action": "continue_monitoring_next_checkpoint",
        "reasons": [format!("Checkpoint {checkpoint_hours}h captured ({views} views; waiting for full Analytics CTR/retention window).")],
        "learning_summary": "",
    }))
}

fn find_scene_at_time(timeline: &[JsonValue], ts_seconds: f64) -> Option<&JsonValue> {
    if timeline.is_empty() {
        return None;
    }
    for scene in timeline {
        let start = as_f64(scene.get("start_time"), 0.0);
        let end = as_f64_opt(scene.get("end_time"))
            .unwrap_or_else(|| start + as_f64(scene.get("clip_duration"), 0.0));
        if start <= ts_seconds && ts_seconds <= end {
            return Some(scene);
        }
    }
    timeline.last()
}

fn directives_for_drop(drop: &JsonValue) -> Vec<JsonValue> {
    let scene_num = as_i64(drop.get("scene_number"), 0);
    let drop_ts = as_f64_opt(drop.get("timestamp_seconds"))
        .unwrap_or_else(|| as_f64(drop.get("start_time"), 0.0));
    let tpl = drop
        .get("template")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let drop_pct = as_f64(drop.get("drop_pct"), 0.0);

    if drop_ts <= 35.0 {
        vec![
            json!({
                "target_role": "narrator",
                "priority": "high",
                "scene_ref": scene_num,
                "instruction": format!(
                    "Opening drop (-{drop_pct:.1}% at {drop_ts:.0}s, scene {scene_num}): cut background exposition; open Scene 1 immediately with an eerie sensory anomaly or ominous question within the first 10 seconds."
                ),
            }),
            json!({
                "target_role": "director",
                "priority": "high",
                "scene_ref": scene_num,
                "instruction": format!(
                    "Opening visual drop (scene {scene_num}, template={tpl}): place a strong visual angle cut or prop reveal inside the first 15 seconds rather than holding a static talking frame."
                ),
            }),
        ]
    } else if matches!(
        tpl,
        "talking_character_v1.html" | "comic_parallax_v1.html" | ""
    ) {
        vec![
            json!({
                "target_role": "narrator",
                "priority": "medium",
                "scene_ref": scene_num,
                "instruction": format!(
                    "Mid-episode pacing drop (-{drop_pct:.1}% at {drop_ts:.0}s, scene {scene_num}): tighten transitional narration and add a micro-cliffhanger or rising threat cue before moving to the next location."
                ),
            }),
            json!({
                "target_role": "acting_director",
                "priority": "medium",
                "scene_ref": scene_num,
                "instruction": format!(
                    "Viewer drop on static scene {scene_num} ({tpl}): inject a purposeful_prop_action or novel action template (pattern interrupt) whenever tension plateaus for >25 seconds."
                ),
            }),
        ]
    } else {
        vec![json!({
            "target_role": "acting_director",
            "priority": "medium",
            "scene_ref": scene_num,
            "instruction": format!(
                "Drop (-{drop_pct:.1}%) during action scene {scene_num} ({tpl}): inspect motion pacing and visual clarity so the action reads unmistakably within 2 seconds."
            ),
        })]
    }
}

/// Map YouTube audienceWatchRatio cliffs back to exact scenes & role directives (D-127).
pub fn analyze_retention_dropoffs(
    retention_curve: &[(f64, f64)],
    timeline: &[JsonValue],
    drop_threshold: f64,
    top_k: usize,
) -> JsonValue {
    if retention_curve.is_empty() || timeline.is_empty() {
        return json!({
            "hook_30s_retention": null,
            "cliff_drops": [],
            "content_directives": [],
        });
    }

    let mut ordered: Vec<(f64, f64)> = retention_curve.to_vec();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

    let total_dur = timeline
        .iter()
        .map(|s| as_f64(s.get("end_time"), 0.0))
        .fold(1.0_f64, f64::max);

    let target_30_ratio = (30.0 / total_dur).min(1.0);
    let hook_30 = ordered
        .iter()
        .min_by(|a, b| {
            (a.0 - target_30_ratio)
                .abs()
                .total_cmp(&(b.0 - target_30_ratio).abs())
        })
        .map(|pt| round4(pt.1))
        .unwrap_or(0.0);

    let mut raw_drops: Vec<(f64, JsonValue)> = Vec::new();
    for pair in ordered.windows(2) {
        let (_, w_prev) = pair[0];
        let (r_curr, w_curr) = pair[1];
        let delta = w_prev - w_curr;
        if delta >= drop_threshold {
            let ts_sec = round2(r_curr * total_dur);
            let Some(scene) = find_scene_at_time(timeline, ts_sec) else {
                continue;
            };
            let drop_pct = round2(delta * 100.0);
            let excerpt: String = scene
                .get("narration")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .chars()
                .take(140)
                .collect();
            raw_drops.push((
                drop_pct,
                json!({
                    "elapsed_ratio": round4(r_curr),
                    "timestamp_seconds": ts_sec,
                    "drop_pct": drop_pct,
                    "retention_before": round4(w_prev),
                    "retention_after": round4(w_curr),
                    "scene_number": as_i64(scene.get("scene_number"), 0),
                    "start_time": as_f64(scene.get("start_time"), 0.0),
                    "beat": scene.get("beat").and_then(JsonValue::as_str).unwrap_or(""),
                    "template": scene.get("template").and_then(JsonValue::as_str).unwrap_or(""),
                    "background": scene.get("background").and_then(JsonValue::as_str).unwrap_or(""),
                    "narration_excerpt": excerpt,
                }),
            ));
        }
    }

    raw_drops.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut seen = BTreeSet::new();
    let mut cliff_drops = Vec::new();
    for (_, item) in raw_drops {
        let sn = as_i64(item.get("scene_number"), 0);
        if !seen.insert(sn) {
            continue;
        }
        cliff_drops.push(item);
        if cliff_drops.len() >= top_k {
            break;
        }
    }

    let mut directives = Vec::new();
    for drop in &cliff_drops {
        directives.extend(directives_for_drop(drop));
    }

    json!({
        "hook_30s_retention": hook_30,
        "cliff_drops": cliff_drops,
        "content_directives": directives,
    })
}

/// Immutably merge retention-driven rewrite directives into project strategy JSON.
pub fn build_strategy_patch_from_retention(
    episode_id: &str,
    video_id: &str,
    retention_analysis: &JsonValue,
    existing_strategy: Option<&JsonValue>,
) -> JsonValue {
    let mut merged = existing_strategy
        .and_then(JsonValue::as_object)
        .cloned()
        .unwrap_or_else(JsonMap::new);
    merged.insert(
        "retention_feedback".to_string(),
        json!({
            "last_episode_id": episode_id,
            "last_video_id": video_id,
            "hook_30s_retention": retention_analysis.get("hook_30s_retention").cloned().unwrap_or(JsonValue::Null),
            "drop_scenes": retention_analysis.get("cliff_drops").cloned().unwrap_or_else(|| json!([])),
            "content_directives": retention_analysis.get("content_directives").cloned().unwrap_or_else(|| json!([])),
        }),
    );
    JsonValue::Object(merged)
}

// ── Production schedules (per-mode) ─────────────────────────────────────────

/// Production modes that can have their own daily production schedule.
pub const PRODUCTION_SCHEDULE_MODES: [&str; 3] = ["flow", "code", "gemini"];
pub const DEFAULT_SCHEDULE_TIMEZONE: &str = "Asia/Ho_Chi_Minh";
pub const DEFAULT_PRODUCTION_CRON: &str = "0 9 * * *";

/// One mode's daily production schedule entry from `production_schedules`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductionScheduleEntry {
    pub mode: String,
    pub enabled: bool,
    pub cron_local: String,
}

/// Parse a daily 5-field cron `M H * * *`. Returns `(minute, hour)`.
pub fn parse_daily_cron(cron: &str) -> Result<(u32, u32), ConfigError> {
    let parts: Vec<&str> = cron.split_whitespace().collect();
    if parts.len() != 5 || parts[2] != "*" || parts[3] != "*" || parts[4] != "*" {
        return Err(ConfigError::new(format!(
            "cron_local must be a daily 5-field cron 'M H * * *', got '{cron}'"
        )));
    }
    let minute: u32 = parts[0]
        .parse()
        .map_err(|_| ConfigError::new(format!("cron_local minute must be 0-59, got '{}'", parts[0])))?;
    let hour: u32 = parts[1]
        .parse()
        .map_err(|_| ConfigError::new(format!("cron_local hour must be 0-23, got '{}'", parts[1])))?;
    if minute > 59 || hour > 23 {
        return Err(ConfigError::new(format!(
            "cron_local out of range (minute 0-59, hour 0-23), got '{cron}'"
        )));
    }
    Ok((minute, hour))
}

fn default_schedule_offset() -> FixedOffset {
    FixedOffset::east_opt(7 * 3600).expect("UTC+7 offset is valid")
}

/// Resolve a configured timezone to a fixed UTC offset.
///
/// ponytail: only fixed offsets + a small IANA map (`Asia/Ho_Chi_Minh` is UTC+7,
/// no DST). Swap in `chrono-tz` if full IANA/DST support is required.
pub fn parse_schedule_timezone(tz: &str) -> Result<FixedOffset, ConfigError> {
    let raw = tz.trim();
    if raw.is_empty() {
        return Err(ConfigError::new("schedule timezone must not be empty"));
    }
    let lower = raw.to_ascii_lowercase();
    let hours = match lower.as_str() {
        "asia/ho_chi_minh" | "asia/saigon" | "asia/bangkok" | "asia/jakarta" => Some(7i32),
        "utc" | "gmt" | "etc/utc" | "z" => Some(0),
        "asia/tokyo" | "asia/seoul" => Some(9),
        "asia/singapore" | "asia/kuala_lumpur" | "asia/manila" | "asia/shanghai" => Some(8),
        "europe/london" => Some(0),
        "america/new_york" => Some(-5),
        "america/los_angeles" => Some(-8),
        _ => None,
    };
    if let Some(h) = hours {
        return FixedOffset::east_opt(h * 3600)
            .ok_or_else(|| ConfigError::new(format!("invalid timezone offset: {raw}")));
    }
    let stripped = lower
        .strip_prefix("utc")
        .or_else(|| lower.strip_prefix("gmt"))
        .unwrap_or(lower.as_str())
        .trim();
    let (sign, rest) = match stripped.chars().next() {
        Some('+') => (1i32, &stripped[1..]),
        Some('-') => (-1i32, &stripped[1..]),
        _ => {
            return Err(ConfigError::new(format!(
                "unsupported timezone '{raw}' (use Asia/Ho_Chi_Minh or an offset like +07:00)"
            )))
        }
    };
    let (h_str, m_str) = match rest.split_once(':') {
        Some((h, m)) => (h, m),
        None if rest.len() == 4 => (&rest[..2], &rest[2..]),
        None => (rest, "00"),
    };
    let h: i32 = h_str
        .parse()
        .map_err(|_| ConfigError::new(format!("invalid timezone offset: {raw}")))?;
    let m: i32 = m_str
        .parse()
        .map_err(|_| ConfigError::new(format!("invalid timezone offset: {raw}")))?;
    if !(0..=14).contains(&h) || !(0..=59).contains(&m) {
        return Err(ConfigError::new(format!(
            "timezone offset out of range: {raw}"
        )));
    }
    FixedOffset::east_opt(sign * (h * 3600 + m * 60))
        .ok_or_else(|| ConfigError::new(format!("invalid timezone offset: {raw}")))
}

fn resolve_schedule_offset(tz: &str) -> FixedOffset {
    parse_schedule_timezone(tz).unwrap_or_else(|_| default_schedule_offset())
}

/// `YYYY-MM-DD` local date in the configured timezone.
pub fn local_date(now_utc: DateTime<Utc>, timezone: &str) -> String {
    now_utc
        .with_timezone(&resolve_schedule_offset(timezone))
        .format("%Y-%m-%d")
        .to_string()
}

/// True when `now` is at or past today's configured cron time in `timezone`.
pub fn is_schedule_due(
    cron: &str,
    timezone: &str,
    now_utc: DateTime<Utc>,
) -> Result<bool, ConfigError> {
    let (minute, hour) = parse_daily_cron(cron)?;
    let local = now_utc.with_timezone(&resolve_schedule_offset(timezone));
    let target = chrono::NaiveTime::from_hms_opt(hour, minute, 0)
        .ok_or_else(|| ConfigError::new(format!("invalid cron time '{cron}'")))?;
    Ok(local.time() >= target)
}

/// Next UTC instant at which `cron` fires in `timezone` (strictly after `now_utc`).
/// Returns `None` for an invalid cron.
pub fn next_run_at(
    cron: &str,
    timezone: &str,
    now_utc: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let (minute, hour) = parse_daily_cron(cron).ok()?;
    let offset = resolve_schedule_offset(timezone);
    let local_now = now_utc.with_timezone(&offset);
    let time = chrono::NaiveTime::from_hms_opt(hour, minute, 0)?;
    let mut date = local_now.date_naive();
    let mut target = offset.from_local_datetime(&date.and_time(time)).single()?;
    if target <= local_now {
        date = date.succ_opt()?;
        target = offset.from_local_datetime(&date.and_time(time)).single()?;
    }
    Some(target.with_timezone(&Utc))
}

/// Timezone string from `daily_publish_schedule.timezone` (default `Asia/Ho_Chi_Minh`).
pub fn schedule_timezone_from_policy(policy: &JsonValue) -> String {
    policy
        .get("daily_publish_schedule")
        .and_then(|c| c.get("timezone"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SCHEDULE_TIMEZONE)
        .to_string()
}

/// Resolve all three per-mode schedules, with backward compatibility: when
/// `production_schedules` is absent, `flow` inherits the legacy
/// `daily_publish_schedule.enabled` + `production_cron_local`, and `code`/`gemini`
/// are disabled.
pub fn production_schedules_from_policy(policy: &JsonValue) -> Vec<ProductionScheduleEntry> {
    let explicit = policy
        .get("production_schedules")
        .and_then(JsonValue::as_object);
    let legacy = policy.get("daily_publish_schedule");
    let legacy_enabled = legacy
        .and_then(|c| c.get("enabled"))
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let legacy_cron = legacy
        .and_then(|c| c.get("production_cron_local"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PRODUCTION_CRON)
        .to_string();
    PRODUCTION_SCHEDULE_MODES
        .iter()
        .map(|mode| match explicit {
            Some(map) => {
                let entry = map.get(*mode).and_then(JsonValue::as_object);
                ProductionScheduleEntry {
                    mode: (*mode).to_string(),
                    enabled: entry
                        .and_then(|e| e.get("enabled"))
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false),
                    cron_local: entry
                        .and_then(|e| e.get("cron_local"))
                        .and_then(JsonValue::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(DEFAULT_PRODUCTION_CRON)
                        .to_string(),
                }
            }
            None if *mode == "flow" => ProductionScheduleEntry {
                mode: "flow".to_string(),
                enabled: legacy_enabled,
                cron_local: legacy_cron.clone(),
            },
            None => ProductionScheduleEntry {
                mode: (*mode).to_string(),
                enabled: false,
                cron_local: DEFAULT_PRODUCTION_CRON.to_string(),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn real_policy() -> JsonValue {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../config/prompt/channel_manager.yaml");
        load_channel_manager_policy(Some(&p)).unwrap()
    }

    #[test]
    fn validates_packaging_bundle_approve_and_reject() {
        let policy = real_policy();
        let good = json!({
            "title": "The Night I Found My Father's Hidden Room",
            "description": "00:00 Intro\n03:00 The Basement",
            "tags": ["horror", "nosleep", "scary", "story", "creepy", "mystery", "dark", "thriller"],
            "benchmark_channels_audited": ["@mrnightmare"],
            "backup_thumbnail_path": "backup.png",
            "thumbnail": {
                "layout": "text_left_subject_right",
                "aesthetic": "photorealistic_dread",
                "text": "DO NOT LOOK",
                "width": 1280,
                "height": 720,
                "file_size_bytes": 500000
            }
        });
        let res = validate_packaging_submission(&good, Some(&policy)).unwrap();
        assert_eq!(res["verdict"], "approve");
        assert_eq!(res["score"], 10.0);

        let bad = json!({
            "title": "CLICK HERE | A | B | C",
            "description": "no chapters",
            "tags": ["short"],
            "thumbnail": {
                "layout": "centered",
                "aesthetic": "cartoon_screamer",
                "text": "one two three four five",
                "width": 1920,
                "height": 1080,
                "file_size_bytes": 3000000
            }
        });
        let res_bad = validate_packaging_submission(&bad, Some(&policy)).unwrap();
        assert_eq!(res_bad["verdict"], "reject");
        assert!(res_bad["violations"].as_array().unwrap().len() >= 8);
        assert_eq!(res_bad["score"], 1.0);
    }

    #[test]
    fn diagnoses_checkpoints_and_retention_dropoffs() {
        let policy = real_policy();
        let swap = diagnose_checkpoint(
            12,
            &json!({"impressions": 500, "ctr_pct": 2.1, "views": 10}),
            Some(&policy),
        )
        .unwrap();
        assert_eq!(swap["health"], "needs_packaging_swap");

        let healthy = diagnose_checkpoint(
            24,
            &json!({"impressions": 500, "ctr_pct": 7.5, "views": 100, "avg_view_pct": 50.0}),
            Some(&policy),
        )
        .unwrap();
        assert_eq!(healthy["health"], "healthy");

        let curve = vec![(0.0, 1.0), (0.05, 0.72), (0.5, 0.68), (0.55, 0.50)];
        let timeline = vec![
            json!({"scene_number": 1, "start_time": 0.0, "end_time": 20.0, "template": "talking_character_v1.html", "narration": "Intro"}),
            json!({"scene_number": 2, "start_time": 20.0, "end_time": 100.0, "template": "comic_parallax_v1.html", "narration": "Middle"}),
        ];
        let analysis = analyze_retention_dropoffs(&curve, &timeline, 0.08, 3);
        assert_eq!(analysis["cliff_drops"].as_array().unwrap().len(), 2);
        assert_eq!(analysis["cliff_drops"][0]["scene_number"], 1);
        assert!(!analysis["content_directives"]
            .as_array()
            .unwrap()
            .is_empty());

        let existing = json!({"keep": 1});
        let patched =
            build_strategy_patch_from_retention("ep-1", "vid-1", &analysis, Some(&existing));
        assert!(existing.get("retention_feedback").is_none());
        assert_eq!(patched["keep"], 1);
        assert_eq!(patched["retention_feedback"]["last_video_id"], "vid-1");
    }
}
