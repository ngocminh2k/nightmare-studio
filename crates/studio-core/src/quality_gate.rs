//! Blind 5-dimension quality gate heuristic (AGENTS §4.6, D-96).
//!
//! Mirrors `app/quality_gate.py`.
//! Pass threshold comes from `config/rules/quality.yaml` (`QUALITY-001-pass-threshold`).
//! Vocabulary comes from `config/prompt/quality_rubric.yaml` and `beat_lighting.yaml`.
//! Repository-free: callers supply storyboard + asset records from DB.

use crate::config_loader::{ConfigError, StudioConfig};
use crate::domain::utc_now_py_iso;
use crate::nanobanana_prompt_rules::detect_beat;
use crate::rules::RuleSet;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

pub const PASS_THRESHOLD: f64 = 8.0;
pub const PASS_THRESHOLD_RULE_ID: &str = "QUALITY-001-pass-threshold";
pub const QUALITY_STAGE: &str = "quality";

fn ending_punch_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[!?]").unwrap_or_else(|e| panic!("invalid punctuation regex: {e}"))
    })
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round_ties_even() / 100.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalInputs {
    pub narrations: Vec<String>,
    pub story_beats: Vec<String>,
    pub lighting_detected: Vec<String>,
    pub palette_detected: Vec<String>,
    pub visual_descriptions: Vec<String>,
    pub scene_count: usize,
    pub scenes: Vec<JsonValue>,
}

/// Read the QC pass threshold from `config/rules/quality.yaml` (fallback 8.0 only if rule absent).
pub fn pass_threshold(config: &StudioConfig) -> Result<f64, ConfigError> {
    let rs = RuleSet::load(config, None, None)?;
    Ok(rs
        .threshold(PASS_THRESHOLD_RULE_ID, Some("numeric_lt"), Some("avg"))
        .unwrap_or(PASS_THRESHOLD))
}

pub fn score_storytelling(
    narrations: &[String],
    story_beats: &[String],
    config: &StudioConfig,
) -> (f64, String) {
    if narrations.is_empty() {
        return (1.0, "no narrations".to_string());
    }
    let rubric = &config.quality_rubric;
    let mut score = 5.0_f64;
    let mut notes = Vec::new();

    let n1 = narrations[0].trim();
    if rubric.strong_hook(n1) {
        score += 2.0;
        notes.push("strong scene-1 hook");
    } else if rubric.abstract_opener(n1) {
        score -= 2.0;
        notes.push("weak abstract opener scene 1");
    }

    let last = narrations.last().map(|s| s.trim()).unwrap_or("");
    let tail_chars: String = last
        .chars()
        .rev()
        .take(30)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if last.ends_with('!')
        || last.ends_with('?')
        || last.ends_with("...")
        || ending_punch_regex().is_match(&tail_chars)
    {
        score += 1.0;
        notes.push("ending punch detected");
    } else {
        notes.push("flat ending");
    }

    let middle_beats = if story_beats.len() > 2 {
        &story_beats[1..story_beats.len() - 1]
    } else {
        story_beats
    };
    if middle_beats
        .iter()
        .any(|b| rubric.tension_beats.iter().any(|tb| tb == b))
    {
        score += 1.0;
        notes.push("tension beat in middle");
    } else {
        notes.push("no tension build in middle");
    }

    (round2(score.clamp(1.0, 10.0)), notes.join("; "))
}

pub fn score_visual_variety(
    lighting_detected: &[String],
    palette_detected: &[String],
) -> (f64, String) {
    let total = lighting_detected.len();
    if total == 0 {
        return (1.0, "no lighting data".to_string());
    }
    let unique_lighting: BTreeSet<&str> = lighting_detected.iter().map(String::as_str).collect();
    let unique_palette: BTreeSet<&str> = palette_detected.iter().map(String::as_str).collect();

    let lighting_ratio = unique_lighting.len() as f64 / total as f64;
    let palette_ratio = unique_palette.len() as f64 / palette_detected.len().max(1) as f64;
    let avg_ratio = (lighting_ratio + palette_ratio) / 2.0;

    let score = round2((1.0 + avg_ratio * 9.0).clamp(1.0, 10.0));
    let note = format!(
        "lighting unique ratio={lighting_ratio:.2}, palette ratio={palette_ratio:.2}, unique lightings={}/{total}",
        unique_lighting.len()
    );
    (score, note)
}

pub fn score_prompt_quality(
    visual_descriptions: &[String],
    story_beats: &[String],
    config: &StudioConfig,
) -> (f64, String) {
    if visual_descriptions.is_empty() {
        return (1.0, "no visual descriptions".to_string());
    }
    let rubric = &config.quality_rubric;
    let beat_lighting = &config.beat_lighting.beats;
    let count = visual_descriptions.len();

    let avg_len = visual_descriptions
        .iter()
        .map(|v| v.chars().count())
        .sum::<usize>() as f64
        / count as f64;
    let has_style_lock = visual_descriptions
        .iter()
        .filter(|v| v.contains(&rubric.style_lock_marker))
        .count();
    let has_subject = visual_descriptions
        .iter()
        .filter(|v| {
            rubric
                .subject_markers
                .iter()
                .any(|m| v.contains(m.as_str()))
        })
        .count();
    let has_beat_lighting = visual_descriptions
        .iter()
        .zip(story_beats.iter())
        .filter(|(v, b)| {
            beat_lighting.get(b.as_str()).is_some_and(|(lit, _)| {
                let prefix: String = lit.chars().take(20).collect::<String>().to_lowercase();
                !prefix.is_empty() && v.to_lowercase().contains(&prefix)
            })
        })
        .count();

    let mut score = 3.0_f64;
    let mut notes = Vec::new();
    if avg_len > 300.0 {
        score += 2.5;
        notes.push(format!("avg_len={avg_len:.0} (good)"));
    } else if avg_len > 200.0 {
        score += 1.5;
        notes.push(format!("avg_len={avg_len:.0} (ok)"));
    } else {
        notes.push(format!("avg_len={avg_len:.0} (too short)"));
    }

    score += (has_style_lock as f64 / count as f64) * 2.0;
    notes.push(format!("STYLE LOCK in {has_style_lock}/{count}"));

    score += (has_subject as f64 / count as f64) * 1.5;
    notes.push(format!("subject clause in {has_subject}/{count}"));

    if has_beat_lighting > 0 {
        score += (has_beat_lighting as f64 / count as f64).min(1.0);
        notes.push(format!(
            "beat lighting matched in {has_beat_lighting} scenes"
        ));
    }

    (round2(score.clamp(1.0, 10.0)), notes.join("; "))
}

pub fn score_pacing(scenes: &[JsonValue], config: &StudioConfig) -> (f64, String) {
    if scenes.is_empty() {
        return (5.0, "no scenes".to_string());
    }
    let long_scene_beats = &config.quality_rubric.long_scene_beats;
    let mut durations = Vec::with_capacity(scenes.len());
    let mut violations = 0usize;

    for scene in scenes {
        let dur = scene
            .get("target_duration_seconds")
            .and_then(|v| {
                if v.is_null() || v.is_boolean() {
                    None
                } else {
                    v.as_f64()
                }
            })
            .filter(|&d| d != 0.0)
            .or_else(|| scene.get("duration").and_then(JsonValue::as_f64))
            .unwrap_or(4.0);
        let beat_src = format!(
            "{} {}",
            scene
                .get("story_beat")
                .and_then(JsonValue::as_str)
                .unwrap_or(""),
            scene
                .get("narration")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
        );
        let visual = scene
            .get("visual_description")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let beat = detect_beat(&beat_src, visual, config);
        if dur > 5.0 && !long_scene_beats.iter().any(|b| b == &beat) {
            violations += 1;
        }
        durations.push(dur);
    }

    let avg_dur = durations.iter().sum::<f64>() / durations.len() as f64;
    let mut score = 8.0 - violations as f64 * 1.5;
    if avg_dur > 6.0 {
        score -= 1.0;
    } else if avg_dur < 2.0 {
        score -= 0.5;
    }
    let note = format!(
        "avg_duration={avg_dur:.1}s, violations(>5s non-dread)={violations}/{}",
        scenes.len()
    );
    (round2(score.clamp(1.0, 10.0)), note)
}

pub fn score_youtube_retention(narrations: &[String], config: &StudioConfig) -> (f64, String) {
    if narrations.is_empty() {
        return (1.0, "no narrations".to_string());
    }
    let rubric = &config.quality_rubric;
    let n1 = narrations[0].trim();
    let excerpt: String = n1.chars().take(60).collect();
    if rubric.strong_hook(n1) {
        return (9.0, format!("concrete opener: '{excerpt}'"));
    }
    if rubric.abstract_opener(n1) {
        return (3.0, format!("abstract opener detected: '{excerpt}'"));
    }
    (6.0, format!("opener not classified: '{excerpt}'"))
}

pub fn extract_eval_inputs(
    storyboard: &[JsonValue],
    assets: &[JsonValue],
    config: &StudioConfig,
) -> EvalInputs {
    let mut narrations = Vec::with_capacity(storyboard.len());
    let mut story_beats = Vec::with_capacity(storyboard.len());
    let mut lighting_detected = Vec::with_capacity(storyboard.len());
    let mut palette_detected = Vec::with_capacity(storyboard.len());

    let mut asset_prompts: BTreeMap<usize, String> = BTreeMap::new();
    for a in assets {
        if a.get("kind").and_then(JsonValue::as_str) == Some("image") {
            if let (Some(sn), Some(prompt)) = (
                a.get("scene_number").and_then(JsonValue::as_u64),
                a.get("prompt").and_then(JsonValue::as_str),
            ) {
                if !prompt.is_empty() {
                    asset_prompts.insert(sn as usize, prompt.to_string());
                }
            }
        }
    }

    let mut visual_descriptions = Vec::with_capacity(storyboard.len());
    for (idx, scene) in storyboard.iter().enumerate() {
        let narr = scene
            .get("narration")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        let visual = scene
            .get("visual_description")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let beat_src = format!(
            "{} {narr}",
            scene
                .get("story_beat")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
        );
        let beat = detect_beat(&beat_src, visual, config);
        let (lit, pal) = config.beat_lighting.for_beat(&beat);

        narrations.push(narr);
        story_beats.push(beat);
        lighting_detected.push(lit.to_string());
        palette_detected.push(pal.to_string());
        visual_descriptions.push(
            asset_prompts
                .get(&(idx + 1))
                .cloned()
                .or_else(|| {
                    scene
                        .get("prompt")
                        .and_then(JsonValue::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| visual.to_string()),
        );
    }

    EvalInputs {
        narrations,
        story_beats,
        lighting_detected,
        palette_detected,
        visual_descriptions,
        scene_count: storyboard.len(),
        scenes: storyboard.to_vec(),
    }
}

/// Append one JSONL diagnostic record to `<db_dir>/quality_patches.jsonl`.
pub fn write_patch_note(
    db_dir: &Path,
    dimension: &str,
    score: f64,
    patch: &str,
    action: &str,
) -> std::io::Result<()> {
    let patches_path = db_dir.join("quality_patches.jsonl");
    let record = json!({
        "ts": utc_now_py_iso(),
        "dimension": dimension,
        "score": score,
        "patch": patch,
        "action": action,
    });
    let line = format!(
        "{}\n",
        serde_json::to_string(&record).unwrap_or_else(|_| "{}".to_string())
    );
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(patches_path)?;
    file.write_all(line.as_bytes())
}

pub fn patch_prompt_for_dimension(
    dimension: &str,
    score: f64,
    inputs: &EvalInputs,
    db_dir: &Path,
    config: &StudioConfig,
) -> std::io::Result<String> {
    let (patch, action) = match dimension {
        "visual_variety" => {
            let unique: BTreeSet<&str> = inputs
                .lighting_detected
                .iter()
                .map(String::as_str)
                .collect();
            (
                format!(
                    "Only {}/{} unique lighting values — beat detection may not be firing",
                    unique.len(),
                    inputs.lighting_detected.len()
                ),
                "check story_beat field populated; verify _detect_beat returns non-default for each scene",
            )
        }
        "prompt_quality" => {
            let marker = &config.quality_rubric.style_lock_marker;
            let count = inputs.visual_descriptions.len().max(1);
            let avg_len = inputs
                .visual_descriptions
                .iter()
                .map(|v| v.chars().count())
                .sum::<usize>() as f64
                / count as f64;
            let no_style = inputs
                .visual_descriptions
                .iter()
                .filter(|v| !v.contains(marker.as_str()))
                .count();
            (
                format!("avg prompt len={avg_len:.0}, {no_style} scenes missing STYLE LOCK"),
                "ensure build_nanobanana_image_prompt() called for all image assets; check visual_description field not empty",
            )
        }
        "storytelling" => {
            let n1: String = inputs
                .narrations
                .first()
                .map(|s| s.chars().take(80).collect())
                .unwrap_or_else(|| "(empty)".to_string());
            (
                format!("scene-1 opener may be abstract or flat: '{n1}'"),
                "revise script to open with action/sound; check storyboard LLM prompt emphasises hook",
            )
        }
        "pacing" => (
            format!("score={score:.1} — duration distribution issue"),
            "review target_duration_seconds per scene; ensure dread scenes have extended duration",
        ),
        "youtube_retention" => {
            let n1: String = inputs
                .narrations
                .first()
                .map(|s| s.chars().take(80).collect())
                .unwrap_or_else(|| "(empty)".to_string());
            (
                format!("scene-1 narration opens abstractly: '{n1}'"),
                "rewrite scene-1 narration to start with concrete verb/noun/sound",
            )
        }
        other => (
            format!("dimension={other} score={score:.1}"),
            "manual review required",
        ),
    };
    write_patch_note(db_dir, dimension, score, &patch, action)?;
    Ok(action.to_string())
}

pub fn evaluate_storyboard(
    episode_id: &str,
    title: &str,
    storyboard: &[JsonValue],
    assets: &[JsonValue],
    config: &StudioConfig,
) -> Result<(JsonValue, EvalInputs), ConfigError> {
    let inputs = extract_eval_inputs(storyboard, assets, config);

    let (st_score, st_note) = score_storytelling(&inputs.narrations, &inputs.story_beats, config);
    let (vv_score, vv_note) =
        score_visual_variety(&inputs.lighting_detected, &inputs.palette_detected);
    let (pq_score, pq_note) =
        score_prompt_quality(&inputs.visual_descriptions, &inputs.story_beats, config);
    let (pc_score, pc_note) = score_pacing(&inputs.scenes, config);
    let (yr_score, yr_note) = score_youtube_retention(&inputs.narrations, config);

    let scores = BTreeMap::from([
        ("storytelling".to_string(), st_score),
        ("visual_variety".to_string(), vv_score),
        ("prompt_quality".to_string(), pq_score),
        ("pacing".to_string(), pc_score),
        ("youtube_retention".to_string(), yr_score),
    ]);
    let avg = round2(scores.values().sum::<f64>() / scores.len() as f64);
    let threshold = pass_threshold(config)?;

    let failing_scenes: Vec<usize> = inputs
        .narrations
        .iter()
        .zip(inputs.visual_descriptions.iter())
        .enumerate()
        .filter(|(_, (n, v))| n.trim().is_empty() || v.chars().count() < 50)
        .map(|(i, _)| i + 1)
        .collect();

    let notes = vec![
        format!("storytelling: {st_note}"),
        format!("visual_variety: {vv_note}"),
        format!("prompt_quality: {pq_note}"),
        format!("pacing: {pc_note}"),
        format!("youtube_retention: {yr_note}"),
    ];

    let result = json!({
        "episode_id": episode_id,
        "title": if title.is_empty() { "Untitled" } else { title },
        "scores": scores,
        "avg": avg,
        "pass": avg >= threshold,
        "failing_scenes": failing_scenes,
        "notes": notes,
    });
    Ok((result, inputs))
}

/// Evaluate an episode storyboard & write `quality_patches.jsonl` entries when failing.
pub fn run_quality_gate_on_data(
    episode_id: &str,
    title: &str,
    storyboard: &[JsonValue],
    assets: &[JsonValue],
    db_dir: &Path,
    config: &StudioConfig,
) -> Result<JsonValue, ConfigError> {
    let (mut result, inputs) = evaluate_storyboard(episode_id, title, storyboard, assets, config)?;
    let threshold = pass_threshold(config)?;
    let passed = result
        .get("pass")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);

    let mut failing_dims = Vec::new();
    let mut patches_written = Vec::new();
    if let Some(scores_obj) = result.get("scores").and_then(JsonValue::as_object) {
        for (dim, val) in scores_obj {
            if let Some(sc) = val.as_f64() {
                if sc < threshold {
                    failing_dims.push(dim.clone());
                    if !passed {
                        if let Ok(action) =
                            patch_prompt_for_dimension(dim, sc, &inputs, db_dir, config)
                        {
                            patches_written.push(format!("{dim}: {action}"));
                        }
                    }
                }
            }
        }
    }

    if let Some(obj) = result.as_object_mut() {
        obj.insert("failing_dims".to_string(), json!(failing_dims));
        obj.insert("patches_written".to_string(), json!(patches_written));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_loader::load_config;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn real_config() -> StudioConfig {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config");
        load_config(Some(&dir)).unwrap()
    }

    #[test]
    fn scores_strong_episode_and_writes_patches_on_failure() {
        let cfg = real_config();
        assert_eq!(pass_threshold(&cfg).unwrap(), 8.0);

        let strong_storyboard = vec![
            json!({
                "narration": "The screaming started before anyone could see the door.",
                "story_beat": "horror",
                "visual_description": "16:9 full-bleed single continuous still frame. Camera framing: Low-angle medium shot. Subject: slender sharp-featured man, matching reference image identity. Action: backs against wall. Lighting: low-angle lantern casting long harsh shadows upward. STYLE LOCK: 2.5D dark comic-book illustration.",
                "target_duration_seconds": 4
            }),
            json!({
                "narration": "He found the letter drenched in blood.",
                "story_beat": "dread",
                "visual_description": "16:9 full-bleed frame. Subject: slender man, matching reference image identity. Lighting: diffuse moonlight through broken glass. STYLE LOCK: 2.5D dark comic-book illustration.",
                "target_duration_seconds": 5
            }),
            json!({
                "narration": "There was no way out. Was there?",
                "story_beat": "tension",
                "visual_description": "16:9 full-bleed frame. Subject: man, matching reference image identity. Single narrow practical beam in darkness. STYLE LOCK: 2.5D dark comic-book illustration.",
                "target_duration_seconds": 3
            }),
        ];

        let tmp = TempDir::new().unwrap();
        let res = run_quality_gate_on_data("e1", "Test", &strong_storyboard, &[], tmp.path(), &cfg)
            .unwrap();
        assert!(res["pass"].as_bool().unwrap(), "expected pass: {res}");
        assert!(res["avg"].as_f64().unwrap() >= 8.0);
        assert!(res["patches_written"].as_array().unwrap().is_empty());

        let weak_storyboard = vec![json!({
            "narration": "People say the house was old.",
            "story_beat": "default",
            "visual_description": "short",
            "target_duration_seconds": 7
        })];
        let weak_res =
            run_quality_gate_on_data("e2", "Weak", &weak_storyboard, &[], tmp.path(), &cfg)
                .unwrap();
        assert!(!weak_res["pass"].as_bool().unwrap());
        assert_eq!(weak_res["failing_scenes"], json!([1]));
        let patch_file = tmp.path().join("quality_patches.jsonl");
        assert!(patch_file.is_file());
        let lines = fs::read_to_string(patch_file).unwrap();
        assert!(!lines.trim().is_empty());
        assert!(lines.contains("youtube_retention"));
    }

    #[test]
    fn scores_scene_prompt_when_assets_table_is_empty() {
        let cfg = real_config();
        let storyboard = vec![json!({
            "narration": "The metal detector screamed before anyone stepped through.",
            "story_beat": "horror",
            "visual_description": "short",
            "prompt": "16:9 full-bleed single continuous still frame. Camera framing: Low-angle medium shot. Subject: slender sharp-featured man, matching reference image identity. Action: freezes at the checkpoint gate. Lighting: harsh fluorescent hum casting cold shadows. STYLE LOCK: 2.5D dark comic-book illustration.",
            "target_duration_seconds": 4
        })];

        let inputs = extract_eval_inputs(&storyboard, &[], &cfg);
        assert!(inputs.visual_descriptions[0].contains("STYLE LOCK:"));
        let (res, _) =
            evaluate_storyboard("ep-prompt", "Prompt Fallback", &storyboard, &[], &cfg).unwrap();
        let pq = res["scores"]["prompt_quality"].as_f64().unwrap();
        assert!(pq > 5.0, "expected scene.prompt to be scored, got {pq}");
        assert!(res["failing_scenes"].as_array().unwrap().is_empty());
    }
}
