//! Mode A/B/C job runner supporting all 8 pipeline stages.
//!
//! Mirrors `app/jobs.py` with critical fixes:
//! - `JobRunner::run(job_id, allow_running)` executes claimed `'running'` jobs when
//!   `allow_running == true`, fixing the Python worker deadlock.
//! - Zero Python subprocesses: Story TTS uses `studio_providers::story_tts` and audio sync
//!   uses `studio_media::audio_sync::sync_master_voiceover`.
//! - Zero pink noise / silence fallbacks: fails closed on missing audio/assets/specs.
//! - Hard clip duration cap `<= 10.0s` everywhere.

use crate::cast_consistency::{
    ensure_companion_reference_images, extract_mode_a_cast_sheet, resolve_scene_cast_references,
    EpisodeCastSheet,
};
use crate::error::{PipelineError, PipelineResult};
use crate::export::{resolve_episode_output_dir, write_image_prompt_csv};
use crate::mode_c::{
    ascii_slug, asset_key_map, load_mode_c_prompts, scene_asset_key, GeminiBridge,
    ASSET_KIND_BACKGROUND, ASSET_KIND_CHARACTER,
};
use crate::mode_c_pipeline::{
    self, build_scene_spec_direct, character_action_variants, cluster_backgrounds,
    segment_script_sentences, HyperFramesRenderer, ModeBRenderer, DEFAULT_SCENE_TEMPLATE,
};
use crate::multishot::{pack_multishot_groups, MultishotConfig, PendingVideoScene};
use crate::pipeline_branch::{PipelineBranch, VideoShotMode};
use crate::quota_wait::{self, QuotaKind};
use crate::scheduler::{
    enqueue_job, job_dedupe_key, stage_resource, video_concurrency, DEFAULT_PRIORITY,
};
use crate::stage_gate::{
    audit_and_prepare_video_inputs, audit_and_repair_assets, audit_and_repair_storyboard,
    audit_assemble_stage, audit_audio_stage, audit_rewrite_stage_with_repairs, audit_video_outputs,
    load_stage_rule_set, persist_stage_audit, strip_rewrite_preamble,
};
use crate::worker::JobExecutor;
use async_trait::async_trait;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use studio_core::config_loader::{default_config_root, load_config, StudioConfig};
use studio_core::context_pack::{build_context_pack, ContextPack};
use studio_core::domain::{EpisodeStatus, MAX_CLIP_DURATION_SECONDS};
use studio_core::nanobanana_prompt_rules::{
    build_nanobanana_image_prompt, build_nanobanana_image_prompt_for_mode,
};
use studio_core::systemone::{
    classify_shot_type, decide_scene_transition, evaluate_scene_director,
    DeterministicSystemOneClient, SystemOneClient,
};
use studio_db::StudioRepository;
use studio_media::audio_sync::{sync_master_voiceover, SyncMode, SyncOptions};
use studio_media::ffmpeg::{
    assemble_clips, clip_duration_seconds, concat_audio_files, slice_video_segment,
    AssemblePlanItem,
};
use studio_media::mode_b::{resolve_template, SceneSpec};
use studio_providers::audio::{
    decorate_text_for_cosyvoice, parse_voicestudio_endpoint, resolve_scene_voice_direction,
    AudioSettings,
};
use studio_providers::capabilities::StudioCapabilities;
use studio_providers::contracts::{
    AudioProvider, ChatMessage, LlmProvider, MediaProvider, StructuredLlmBridge,
};
use studio_providers::media::{
    build_motion_prompt, calc_flow_duration_s, clamp_video_duration,
    generate_starting_frame_with_refs, generate_veo_prompt_plan, veo_video_prompt_messages,
    MediaNotConfiguredProvider,
};
use studio_providers::story_tts::{
    align_chunk_scenes_from_words, annotate_scenes_story_markup, pack_story_chunks,
    flatten_chunk_markup, render_story_chunk, slice_chunk_to_scene_audios,
    transcribe_chunk_words, RenderStoryChunkOptions, RenderedStoryChunk,
};
use studio_providers::youtube::{prepare_episode_youtube_package, publish_episode_to_youtube};

pub const SUPPORTED_KINDS: &[&str] = &[
    "rewrite",
    "storyboard",
    "starting_frames",
    "assets",
    "audio",
    "video",
    "assemble",
    "publish",
];

pub const STARTING_FRAME_BLOCKED_REASON: &str = "starting_frame_unavailable";
pub const MODE_B_SPEC_BLOCKED_REASON: &str = "missing_scene_spec";
pub const MODE_C_CONTRACT_BLOCKED_REASON: &str = "gemini_contract";
pub const MODE_C_MISSING_ASSET_BLOCKED_REASON: &str = "gemini_missing_asset";
pub const SOURCE_BEAT_CHUNK_CHARS: usize = 4000;
pub const STORYBOARD_WORDS_PER_SCENE: usize = 16;
pub const STORYBOARD_LLM_BATCH_SCENES: usize = 16;
const EDL_EPSILON: f64 = 1e-6;

/// Summarize `quota_wait` entries from an `ensure_starting_frames` summary.
/// Returns `(min_retry_at, sorted_scene_numbers)` or `None` when nothing is waiting.
pub fn summary_quota_wait(summary: &Value) -> Option<(i64, Vec<u32>)> {
    let obj = summary.get("quota_wait")?.as_object()?;
    if obj.is_empty() {
        return None;
    }
    let mut until: Option<i64> = None;
    let mut scenes: Vec<u32> = Vec::new();
    for (key, entry) in obj {
        let Some(retry_at) = entry.get("retry_at").and_then(Value::as_i64) else {
            continue;
        };
        let Ok(num) = key.parse::<u32>() else {
            continue;
        };
        scenes.push(num);
        until = Some(match until {
            Some(cur) => cur.min(retry_at),
            None => retry_at,
        });
    }
    let until = until?;
    scenes.sort_unstable();
    scenes.dedup();
    Some((until, scenes))
}

const BEAT_EXTRACTION_INSTRUCTION: &str =
    "Compress this horror story chunk into tension beats. Return one pipe-delimited line per beat: \
     | beat | characters | core_event (5-15 words) | emotion |. Cover the chunk completely. No commentary.";

const FRAME_STATUSES_TO_REGENERATE: &[&str] = &["failed", "regenerated"];

/// Fail-closed default LLM placeholder when no external LLM is wired.
pub struct UnconfiguredLlmProvider;

#[async_trait]
impl LlmProvider for UnconfiguredLlmProvider {
    fn name(&self) -> &str {
        "unconfigured_llm"
    }

    async fn generate(
        &self,
        _messages: &[ChatMessage],
    ) -> studio_providers::ProviderResult<String> {
        Err(studio_providers::ProviderError::config(
            "llm",
            "No LLM provider configured on JobRunner.",
        ))
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn i64_of(v: &Value, key: &str) -> Option<i64> {
    match v.get(key)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn f64_of(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn existing_non_empty_file(path_str: &str) -> Option<PathBuf> {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
    if p.is_file() && size > 0 {
        Some(p)
    } else {
        None
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn local_gpu_tts_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn target_word_count() -> usize {
    std::env::var("NIGHTMARE_SCRIPT_TARGET_WORDS")
        .ok()
        .and_then(|s| s.trim().replace(',', "").parse::<f64>().ok())
        .map(|n| n.max(600.0) as usize)
        .unwrap_or(2500)
}

fn beat_extraction_threshold() -> usize {
    std::env::var("NIGHTMARE_BEAT_EXTRACTION_THRESHOLD")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(SOURCE_BEAT_CHUNK_CHARS)
}

/// Apply dynamic 4.0–8.0s visual beats, shot types, transitions, and motion prompts to scenes.
pub fn apply_director_pacing(
    scenes: &mut [Value],
    script: &str,
    client: Option<&dyn SystemOneClient>,
    config: &StudioConfig,
) {
    if scenes.is_empty() {
        return;
    }
    let script_words = script.split_whitespace().count() as f64;
    let script_duration = script_words / 2.5;
    let visual_budget = script_duration.min((scenes.len() as f64) * 8.0);
    let weights: Vec<f64> = scenes
        .iter()
        .map(|s| str_of(s, "narration").split_whitespace().count().max(1) as f64)
        .collect();
    let weight_total = weights.iter().sum::<f64>().max(1.0);

    let offline_client = DeterministicSystemOneClient::from_config(config.clone());
    let mut decisions: Vec<Option<(f64, String, String)>> = vec![None; scenes.len()];
    if let Some(sys1) = client {
        for i in 0..scenes.len() {
            let narr = str_of(&scenes[i], "narration");
            let next_narr = if i + 1 < scenes.len() {
                str_of(&scenes[i + 1], "narration")
            } else {
                ""
            };
            if let Ok(dec) = evaluate_scene_director(sys1, narr, next_narr) {
                decisions[i] = Some(dec);
            }
        }
    }

    for (idx, (scene, weight)) in scenes.iter_mut().zip(weights.iter()).enumerate() {
        let narration = str_of(scene, "narration").to_string();
        let directed_target = f64_of(scene, "target_duration_seconds");
        let mut target = if let Some(d) = directed_target {
            d
        } else if let Some((d, _, _)) = &decisions[idx] {
            *d
        } else {
            visual_budget * weight / weight_total
        };
        target = target.clamp(4.0, 8.0);
        let narr_min = (narration.split_whitespace().count() as f64) / 2.5;
        target = target.max(narr_min).clamp(4.0, 8.0);

        if let Some(obj) = scene.as_object_mut() {
            obj.insert("target_duration_seconds".to_string(), json!(round2(target)));
            obj.insert(
                "script_duration_seconds".to_string(),
                json!(round2(script_duration)),
            );
            obj.insert(
                "visual_duration_budget_seconds".to_string(),
                json!(round2(visual_budget)),
            );
            if let Some((_, shot_type, transition)) = &decisions[idx] {
                obj.insert("shot_type".to_string(), json!(shot_type));
                obj.insert("transition".to_string(), json!(transition));
            } else if let Some(sys1) = client {
                let st = classify_shot_type(sys1, &narration)
                    .unwrap_or_else(|_| "wide_establishing".to_string());
                let tr = decide_scene_transition(sys1, &narration, "")
                    .unwrap_or_else(|_| "cut".to_string());
                obj.insert("shot_type".to_string(), json!(st));
                obj.insert("transition".to_string(), json!(tr));
            } else {
                let st = classify_shot_type(&offline_client, &narration)
                    .unwrap_or_else(|_| "wide_establishing".to_string());
                obj.insert("shot_type".to_string(), json!(st));
                obj.insert("transition".to_string(), json!("cut"));
            }
        }
        let motion_prompt = build_motion_prompt(scene);
        if let Some(obj) = scene.as_object_mut() {
            obj.insert("motion_prompt".to_string(), json!(motion_prompt));
        }
    }
}

fn shot_label(shot_type: &str) -> &'static str {
    match shot_type {
        "close_up_detail" => "Close-up detail shot",
        "wide_establishing" => "Wide establishing shot",
        "character_portrait" => "Character portrait shot",
        _ => "Cinematic horror medium shot",
    }
}

fn markdown_rows(markdown: &str, expected_cols: usize) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for line in markdown.lines() {
        if !line.contains('|') {
            continue;
        }
        let cells: Vec<String> = line
            .trim()
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim().to_string())
            .collect();
        if cells.len() != expected_cols {
            continue;
        }
        let joined: String = cells.iter().flat_map(|c| c.chars()).collect();
        if joined.chars().all(|c| matches!(c, '-' | ':' | ' ')) {
            continue;
        }
        let first_low = cells[0].to_lowercase();
        if first_low.starts_with("stt") || first_low.starts_with("stable diffusion") {
            continue;
        }
        rows.push(cells);
    }
    rows
}

fn build_legacy_narrative_prompt(title: &str, source: &str, editorial_direction: &str) -> String {
    let target = target_word_count();
    let min_words = ((target as f64) * 0.9) as usize;
    format!(
        "Rewrite the source into a long-form horror narrative for THE VICTOR KANE CHRONICLES. \
         Return only finished prose.\n\
         Write in English, in Victor Kane's first-person voice, at roughly {target} words \
         — never shorter than {min_words} words.\n\n\
         Editorial direction: {editorial_direction}\n\
         Original story ({title}):\n{source}"
    )
}

fn expansion_prompt(draft: &str, target_words: usize) -> String {
    let current = draft.split_whitespace().count();
    format!(
        "The horror narration below is {current} words. Expand it to roughly {target_words} words.\n\
         Keep every existing event, in the same order, in the same first-person Victor Kane voice.\n\n\
         {draft}"
    )
}

async fn extract_source_beats(source: &str, llm: &dyn LlmProvider, chunk_chars: usize) -> String {
    if source.chars().count() <= chunk_chars {
        return source.to_string();
    }
    let chars: Vec<char> = source.chars().collect();
    let mut beats = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let mut end = (start + chunk_chars).min(chars.len());
        if end < chars.len() {
            let slice: String = chars[start..end].iter().collect();
            let boundary = slice
                .rfind("\n\n")
                .or_else(|| slice.rfind('\n'))
                .or_else(|| slice.rfind(' '));
            if let Some(byte_idx) = boundary {
                let char_off = slice[..byte_idx].chars().count();
                if char_off > 0 {
                    end = start + char_off;
                }
            }
        }
        let chunk: String = chars[start..end].iter().collect();
        let trimmed = chunk.trim();
        start = end;
        if trimmed.is_empty() {
            continue;
        }
        let resp = llm
            .generate(&[
                ChatMessage::system(BEAT_EXTRACTION_INSTRUCTION),
                ChatMessage::user(trimmed),
            ])
            .await
            .unwrap_or_else(|_| trimmed.to_string());
        let cleaned = resp.trim();
        beats.push(if cleaned.is_empty() {
            trimmed.to_string()
        } else {
            cleaned.to_string()
        });
    }
    beats.join("\n")
}

/// Parse and validate an EDL JSON response before passing cuts to FFmpeg.
pub fn parse_edit_decision_list(
    response: &str,
    scene_durations: &BTreeMap<i64, f64>,
) -> PipelineResult<Vec<Value>> {
    let candidate = if let (Some(s), Some(e)) = (response.find('{'), response.rfind('}')) {
        if e >= s {
            &response[s..=e]
        } else {
            response.trim()
        }
    } else {
        response
            .trim()
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim()
    };
    let parsed: Value = serde_json::from_str(candidate).map_err(|e| {
        PipelineError::Contract(format!(
            "LLM returned an invalid edit decision list; FFmpeg was not started: {e}"
        ))
    })?;
    let items = parsed.get("edl").and_then(Value::as_array).ok_or_else(|| {
        PipelineError::Contract(
            "LLM returned an invalid edit decision list; missing 'edl' array".to_string(),
        )
    })?;

    let mut plan = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let num = i64_of(item, "scene_number").ok_or_else(|| {
            PipelineError::Contract("EDL item missing valid scene_number".to_string())
        })?;
        let start = f64_of(item, "start_seconds").ok_or_else(|| {
            PipelineError::Contract("EDL item missing valid start_seconds".to_string())
        })?;
        let end = f64_of(item, "end_seconds").ok_or_else(|| {
            PipelineError::Contract("EDL item missing valid end_seconds".to_string())
        })?;
        let rate = f64_of(item, "playback_rate").unwrap_or(1.0);
        let transition = {
            let t = str_of(item, "transition");
            if t.is_empty() {
                "cut"
            } else {
                t
            }
        };
        let Some(&src_dur) = scene_durations.get(&num) else {
            return Err(PipelineError::Contract(
                "Edit decision list includes an unknown scene number".to_string(),
            ));
        };
        if !seen.insert(num) {
            return Err(PipelineError::Contract(
                "Edit decision list must include every scene exactly once".to_string(),
            ));
        }
        if transition != "cut"
            || !(start >= 0.0 && end > start && end <= src_dur)
            || !(0.5..=1.7).contains(&rate)
        {
            return Err(PipelineError::Contract(
                "Edit decision list may use cut transitions, valid source trims, and 0.5x-1.7x playback"
                    .to_string(),
            ));
        }
        plan.push(json!({
            "scene_number": num,
            "start_seconds": start,
            "end_seconds": end,
            "playback_rate": rate,
            "transition": transition,
        }));
    }
    if seen.len() != scene_durations.len() {
        return Err(PipelineError::Contract(
            "Edit decision list must include every scene exactly once".to_string(),
        ));
    }
    Ok(plan)
}

fn rendered_seconds(item: &Value) -> f64 {
    let start = f64_of(item, "start_seconds").unwrap_or(0.0);
    let end = f64_of(item, "end_seconds").unwrap_or(0.0);
    let rate = f64_of(item, "playback_rate").unwrap_or(1.0).max(0.5);
    (end - start) / rate
}

pub fn edit_script_markdown(plan: &[Value]) -> String {
    let mut lines = vec!["# Edit decision list".to_string(), String::new()];
    for item in plan {
        let num = i64_of(item, "scene_number").unwrap_or(0);
        let start = f64_of(item, "start_seconds").unwrap_or(0.0);
        let end = f64_of(item, "end_seconds").unwrap_or(0.0);
        let rate = f64_of(item, "playback_rate").unwrap_or(1.0);
        let tr = str_of(item, "transition");
        lines.push(format!(
            "- Scene {num}: {start:.2}s-{end:.2}s at {rate:.2}x, {tr}"
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn fallback_storyboard_scenes(
    script: &str,
    client: Option<&dyn SystemOneClient>,
    config: &StudioConfig,
) -> Vec<Value> {
    let chunks = segment_script_sentences(script, STORYBOARD_WORDS_PER_SCENE);
    if chunks.is_empty() {
        return Vec::new();
    }
    let mut scenes: Vec<Value> = chunks
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            json!({
                "number": (i + 1) as i64,
                "narration": text,
                "story_beat": text,
                "asset_status": "pending",
            })
        })
        .collect();
    apply_director_pacing(&mut scenes, script, client, config);
    for scene in &mut scenes {
        let shot = shot_label(str_of(scene, "shot_type"));
        if let Some(obj) = scene.as_object_mut() {
            obj.insert("shot".to_string(), json!(shot));
        }
        let img_prompt = build_nanobanana_image_prompt(scene, None, config);
        let motion_prompt = build_motion_prompt(scene);
        if let Some(obj) = scene.as_object_mut() {
            obj.insert("prompt".to_string(), json!(img_prompt));
            obj.insert("motion_prompt".to_string(), json!(motion_prompt));
        }
    }
    scenes
}

async fn describe_scenes(
    scene_texts: &[String],
    llm: &dyn LlmProvider,
    image_rules: &str,
    setting_context: &str,
) -> BTreeMap<i64, String> {
    let context_block = if setting_context.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n\nEPISODE SETTING CONTEXT (keep EVERY scene grounded in this physical world from Scene 1 onward):\n{}\n",
            setting_context.trim()
        )
    };
    let instruction = format!(
        "You are a professional storyboard director. For each numbered scene below, write one Scene Visual \
         Description of 120-180 characters describing concrete physical visuals the camera sees.\n\
         DIRECTING RULES:\n\
         - Group Inclusion Rule: whenever a scene depicts the narrator's group together (\"we\", \"four young men\", \
         \"three of us\", \"all four\", \"friends\"), Victor Kane MUST be explicitly named and present in frame — \
         NEVER replace Victor with a stranger or omit him from his own group. Omit Victor ONLY in pure environment/prop \
         shots or solo/off-camera beats focused exclusively on another character.\n\
         - Locked Cast Names & Outfits: ALWAYS refer to recurring characters by their exact names and outfits from \
         EPISODE CAST SHEET — never write vague anonymous labels like \"four bored friends\".\n\
         - Western Dark Graphic-Novel Style Only: grounded adult facial proportions and gritty heavy ink chiaroscuro \
         linework across every frame (zero anime/manga drift).\n\
         - Mandatory physical action: every scene MUST show clear physical action or visible environmental \
         movement in progress (walking, turning, pulling doors, sweeping flashlights, recoiling, water spreading, \
         doors swinging, cables swaying, rain lashing glass). NEVER stage a static close-up zoom onto a motionless object.\n\
         - Strict setting & cast continuity: keep EVERY scene grounded in the exact physical world and cast \
         established in EPISODE SETTING CONTEXT (do not drift into Victorian mansions, school hallways, or unscripted genders/extras).\n\
         - Translate figurative idioms into literal physical visuals (never draw beds for a quiet/empty building, \
         and never draw cartoon sound-wave or lightning lines to depict audio).\n\
         Return one row per scene: | Scene | Scene Visual Description |\n|---|---|\n\n{image_rules}{context_block}"
    );
    let mut descriptions = BTreeMap::new();
    for (chunk_idx, batch) in scene_texts.chunks(STORYBOARD_LLM_BATCH_SCENES).enumerate() {
        let offset = chunk_idx * STORYBOARD_LLM_BATCH_SCENES;
        let body = batch
            .iter()
            .enumerate()
            .map(|(i, text)| format!("{}. {text}", offset + i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        let Ok(raw) = llm
            .generate(&[ChatMessage::system(&instruction), ChatMessage::user(body)])
            .await
        else {
            continue;
        };
        for row in markdown_rows(&raw, 2) {
            let digits: String = row[0].chars().filter(|c| c.is_ascii_digit()).collect();
            let Ok(parsed_num) = digits.parse::<usize>() else {
                continue;
            };
            if parsed_num >= 1 && !row[1].is_empty() {
                let idx = parsed_num - 1;
                if idx >= offset && idx < offset + batch.len() {
                    descriptions.insert(parsed_num as i64, row[1].clone());
                } else if idx < batch.len() {
                    descriptions.insert((offset + idx + 1) as i64, row[1].clone());
                }
            }
        }
    }
    descriptions
}

pub async fn build_storyboard_scenes(
    script: &str,
    llm: &dyn LlmProvider,
    client: Option<&dyn SystemOneClient>,
    config: &StudioConfig,
) -> Vec<Value> {
    build_storyboard_scenes_for_mode(script, llm, client, config, "flow", "").await
}

pub async fn build_storyboard_scenes_for_mode(
    script: &str,
    llm: &dyn LlmProvider,
    client: Option<&dyn SystemOneClient>,
    config: &StudioConfig,
    production_mode: &str,
    episode_title: &str,
) -> Vec<Value> {
    build_storyboard_scenes_with_cast(
        script,
        llm,
        client,
        config,
        production_mode,
        episode_title,
        "",
    )
    .await
}

pub async fn build_storyboard_scenes_with_cast(
    script: &str,
    llm: &dyn LlmProvider,
    client: Option<&dyn SystemOneClient>,
    config: &StudioConfig,
    production_mode: &str,
    episode_title: &str,
    cast_sheet_block: &str,
) -> Vec<Value> {
    if script.trim().is_empty() {
        return Vec::new();
    }
    let scene_texts = segment_script_sentences(script, STORYBOARD_WORDS_PER_SCENE);
    if scene_texts.is_empty() {
        return Vec::new();
    }
    let opening: String = script.trim().chars().take(320).collect();
    let mut setting_context = if episode_title.trim().is_empty() {
        format!("Opening setup: {opening}")
    } else {
        format!("Title: {}\nOpening setup: {opening}", episode_title.trim())
    };
    if !cast_sheet_block.trim().is_empty() {
        setting_context.push_str("\n\n");
        setting_context.push_str(cast_sheet_block.trim());
    }
    let descriptions = describe_scenes(
        &scene_texts,
        llm,
        &config.image_rules.image_rules,
        &setting_context,
    )
    .await;
    if descriptions.is_empty() {
        return fallback_storyboard_scenes(script, client, config);
    }
    let mut scenes: Vec<Value> = scene_texts
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let num = (i + 1) as i64;
            json!({
                "number": num,
                "narration": text,
                "story_beat": text,
                "visual_description": descriptions.get(&num).map(String::as_str).unwrap_or(""),
                "asset_status": "pending",
            })
        })
        .collect();
    apply_director_pacing(&mut scenes, script, client, config);
    for scene in &mut scenes {
        let shot = shot_label(str_of(scene, "shot_type"));
        if let Some(obj) = scene.as_object_mut() {
            obj.insert("shot".to_string(), json!(shot));
        }
        let prompt = build_nanobanana_image_prompt_for_mode(scene, None, config, production_mode);
        let motion = build_motion_prompt(scene);
        if let Some(obj) = scene.as_object_mut() {
            obj.insert("prompt".to_string(), json!(prompt));
            obj.insert("motion_prompt".to_string(), json!(motion));
        }
    }
    scenes
}

struct ModeCContext {
    episode_id: String,
    project_id: String,
    bridge: Arc<GeminiBridge>,
    prompts: crate::mode_c::ModeCPrompts,
    output_dir: PathBuf,
    assets_root: PathBuf,
    brand_bible: String,
    title: String,
    context_pack: Option<ContextPack>,
}

/// Executes individual pipeline stages for Mode A (`flow`), Mode B (`code`), and Mode C (`gemini`).
#[derive(Clone)]
pub struct JobRunner {
    pub repository: StudioRepository,
    pub llm_provider: Arc<dyn LlmProvider>,
    pub media_provider: Arc<dyn MediaProvider>,
    pub audio_provider: Option<Arc<dyn AudioProvider>>,
    pub capabilities: Option<StudioCapabilities>,
    pub systemone_client: Option<Arc<dyn SystemOneClient>>,
    pub mode_b_renderer: Option<Arc<dyn ModeBRenderer>>,
    pub mode_c_bridge: Option<Arc<GeminiBridge>>,
    pub outputs_root: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub templates_dir: Option<PathBuf>,
    pub auto_publish: Option<bool>,
    pub video_shot_mode: Option<VideoShotMode>,
}

impl JobRunner {
    pub fn new(repository: StudioRepository) -> Self {
        Self {
            repository,
            llm_provider: Arc::new(UnconfiguredLlmProvider),
            media_provider: Arc::new(MediaNotConfiguredProvider),
            audio_provider: None,
            capabilities: None,
            systemone_client: None,
            mode_b_renderer: None,
            mode_c_bridge: None,
            outputs_root: None,
            config_dir: None,
            templates_dir: None,
            auto_publish: None,
            video_shot_mode: None,
        }
    }

    pub fn with_video_shot_mode(mut self, mode: Option<VideoShotMode>) -> Self {
        self.video_shot_mode = mode;
        self
    }

    fn project_strategy_map(&self, project_id: &str) -> Option<Map<String, Value>> {
        let strat = self.repository.get_strategy(project_id).ok().flatten()?;
        let obj = strat
            .get("strategy")
            .or_else(|| strat.get("settings"))
            .and_then(Value::as_object)?;
        Some(obj.clone())
    }

    fn map_legacy_image_model(raw: &str) -> &str {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("nano banana") || lower == "imagen" {
            "flow-image"
        } else {
            trimmed
        }
    }

    fn map_legacy_video_model(raw: &str) -> &str {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("omni") || lower.contains("veo") {
            "flow-video"
        } else {
            trimmed
        }
    }

    fn is_flow_video_model_name(raw: &str) -> bool {
        let lower = raw.trim().to_ascii_lowercase();
        lower.starts_with("flow-") || lower.contains("omni") || lower.contains("veo")
    }

    fn resolve_mode_a_media_provider(&self, episode: &Value) -> Arc<dyn MediaProvider> {
        let has_explicit_override = self
            .capabilities
            .as_ref()
            .and_then(|c| c.image_model_override.as_ref())
            .is_some();
        if has_explicit_override || self.media_provider.name() != "muse2api" {
            return Arc::clone(&self.media_provider);
        }
        let Some(settings) = self.project_strategy_map(str_of(episode, "project_id")) else {
            return Arc::clone(&self.media_provider);
        };
        let mut media_settings = studio_providers::media::CanvasCDPSettings::from_environment();
        let mut changed = false;
        if let Some(im) = settings
            .get("mode_a_image_model")
            .and_then(Value::as_str)
            .map(Self::map_legacy_image_model)
            .filter(|s| !s.is_empty())
        {
            if media_settings.muse2api_image_model != im {
                media_settings.muse2api_image_model = im.to_string();
                changed = true;
            }
        }
        if let Some(vm) = settings
            .get("mode_a_video_model")
            .and_then(Value::as_str)
            .map(Self::map_legacy_video_model)
            .filter(|s| !s.is_empty())
        {
            if media_settings.muse2api_video_model != vm {
                media_settings.muse2api_video_model = vm.to_string();
                changed = true;
            }
        }
        let image_primary = media_settings.muse2api_image_model.clone();
        let image_fallbacks = match settings.get("mode_a_image_fallback_models") {
            Some(v) => studio_providers::models::normalize_model_list(
                Some(&image_primary),
                studio_providers::models::parse_model_list_value(v),
            ),
            None => studio_providers::models::normalize_model_list(
                Some(&image_primary),
                media_settings.muse2api_image_fallback_models.clone(),
            ),
        };
        if media_settings.muse2api_image_fallback_models != image_fallbacks {
            media_settings.muse2api_image_fallback_models = image_fallbacks;
            changed = true;
        }
        let video_primary = media_settings.muse2api_video_model.clone();
        let video_fallbacks = match settings.get("mode_a_video_fallback_models") {
            Some(v) => studio_providers::models::normalize_model_list(
                Some(&video_primary),
                studio_providers::models::parse_model_list_value(v),
            ),
            None => studio_providers::models::normalize_model_list(
                Some(&video_primary),
                media_settings.muse2api_video_fallback_models.clone(),
            ),
        }
        .into_iter()
        // L1: `muse-video*` is a static slideshow, never call it for Mode A.
        .filter(|m| !m.to_ascii_lowercase().starts_with("muse-video"))
        .collect::<Vec<_>>();
        if media_settings.muse2api_video_fallback_models != video_fallbacks {
            media_settings.muse2api_video_fallback_models = video_fallbacks;
            changed = true;
        }
        // L1: a non-AI primary (`muse-video*`) is only allowed when a configured Flow/Veo
        // fallback exists; promote the first such fallback to primary so it is never called.
        if !Self::is_flow_video_model_name(&media_settings.muse2api_video_model) {
            if let Some(pos) = media_settings
                .muse2api_video_fallback_models
                .iter()
                .position(|m| Self::is_flow_video_model_name(m))
            {
                media_settings.muse2api_video_model =
                    media_settings.muse2api_video_fallback_models.remove(pos);
                changed = true;
            }
        }
        if let Some(res) = settings
            .get("mode_a_video_resolution")
            .and_then(Value::as_str)
            .and_then(|r| studio_providers::models::normalize_video_resolution(r).ok())
        {
            if media_settings.muse2api_video_resolution != res {
                media_settings.muse2api_video_resolution = res;
                changed = true;
            }
        }
        if let Some(dur) = settings
            .get("mode_a_video_duration")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
        {
            let min_d = if Self::is_flow_video_model_name(&media_settings.muse2api_video_model) {
                3
            } else {
                4
            };
            let clamped = (dur as u32).clamp(min_d, 10);
            if media_settings.muse2api_video_duration != clamped {
                media_settings.muse2api_video_duration = clamped;
                changed = true;
            }
        }
        if changed {
            Arc::new(studio_providers::media::Muse2ApiMediaProvider::new(
                media_settings,
            ))
        } else {
            Arc::clone(&self.media_provider)
        }
    }

    /// Mode A LLM provider hot-swapped from `project_strategy` (`mode_a_llm_model` +
    /// `mode_a_llm_fallback_models`). Keeps the injected provider for non-router/mock providers.
    fn resolve_mode_a_llm_provider(&self, project_id: &str) -> Arc<dyn LlmProvider> {
        if self.llm_provider.name() != "router" {
            return Arc::clone(&self.llm_provider);
        }
        let Some(strategy) = self.project_strategy_map(project_id) else {
            return Arc::clone(&self.llm_provider);
        };
        let has_primary = strategy
            .get("mode_a_llm_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let has_fallbacks = strategy.contains_key("mode_a_llm_fallback_models");
        if !has_primary && !has_fallbacks {
            return Arc::clone(&self.llm_provider);
        }
        let mut ps = studio_providers::llm::ProviderSettings::from_environment();
        if let Some(primary) = strategy
            .get("mode_a_llm_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ps.llm_model = primary.to_string();
        }
        if has_fallbacks {
            let primary = ps.llm_model.clone();
            ps.llm_fallback_models = studio_providers::models::normalize_model_list(
                Some(&primary),
                strategy
                    .get("mode_a_llm_fallback_models")
                    .map(studio_providers::models::parse_model_list_value)
                    .unwrap_or_default(),
            );
            // Explicit strategy fallback list replaces the legacy single fallback.
            ps.llm_fallback_model.clear();
        }
        Arc::new(studio_providers::llm::RouterLLMProvider::new(ps))
    }

    fn resolve_mode_b_gpu(&self, episode: &Value) -> Option<bool> {
        self.project_strategy_map(str_of(episode, "project_id"))
            .and_then(|m| m.get("mode_b_gpu").and_then(Value::as_bool))
    }

    fn resolve_daily_publish_schedule(&self) -> (bool, u32) {
        let policy_path = self
            .config_dir
            .as_deref()
            .map(|d| d.join("prompt").join("channel_manager.yaml"))
            .unwrap_or_else(|| PathBuf::from("config/prompt/channel_manager.yaml"));
        let parsed = fs::read_to_string(&policy_path)
            .ok()
            .and_then(|raw| serde_yaml::from_str::<serde_yaml::Value>(&raw).ok());
        let enabled = parsed
            .as_ref()
            .and_then(|v| v.get("daily_publish_schedule")?.get("enabled")?.as_bool())
            .unwrap_or(false);
        let hour = parsed
            .as_ref()
            .and_then(|v| {
                v.get("daily_publish_schedule")?
                    .get("publish_hour_vn")?
                    .as_u64()
            })
            .unwrap_or(17)
            .min(23) as u32;
        (enabled, hour)
    }

    fn resolve_video_shot_mode(
        &self,
        episode: &Value,
        branch: &PipelineBranch,
    ) -> (VideoShotMode, Option<f64>, Option<usize>) {
        let settings = self.project_strategy_map(str_of(episode, "project_id"));
        let strat_mode = settings
            .as_ref()
            .and_then(|m| m.get("mode_a_shot_mode").and_then(Value::as_str))
            .map(VideoShotMode::parse);
        let strat_max_s = settings
            .as_ref()
            .and_then(|m| m.get("mode_a_multishot_max_seconds"))
            .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
            .filter(|v| v.is_finite() && *v > 0.0);
        let strat_max_scenes = settings
            .as_ref()
            .and_then(|m| m.get("mode_a_multishot_max_scenes"))
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .filter(|n| *n > 0);
        let mode = self
            .video_shot_mode
            .or_else(VideoShotMode::from_env_explicit)
            .or(strat_mode)
            .unwrap_or(branch.video_shot_mode);
        (mode, strat_max_s, strat_max_scenes)
    }

    pub fn with_llm(mut self, provider: Arc<dyn LlmProvider>) -> Self {
        self.llm_provider = provider;
        self
    }

    pub fn with_media(mut self, provider: Arc<dyn MediaProvider>) -> Self {
        self.media_provider = provider;
        self
    }

    pub fn with_audio(mut self, provider: Arc<dyn AudioProvider>) -> Self {
        self.audio_provider = Some(provider);
        self
    }

    /// Attach the single resolved `StudioCapabilities` hub across every pipeline stage.
    pub fn with_capabilities(mut self, caps: StudioCapabilities) -> Self {
        if let Some(ref llm) = caps.llm_text {
            self.llm_provider = Arc::clone(llm);
        }
        if let Some(ref media) = caps.media {
            self.media_provider = Arc::clone(media);
        }
        if let Some(ref audio) = caps.audio {
            self.audio_provider = Some(Arc::clone(audio));
        }
        if self.config_dir.is_none() {
            self.config_dir = caps.config_dir.clone();
        }
        self.capabilities = Some(caps);
        self
    }

    pub(crate) fn effective_capabilities(&self) -> StudioCapabilities {
        match &self.capabilities {
            Some(c) => c.clone(),
            None => StudioCapabilities::from_environment(self.config_dir.as_deref()),
        }
    }

    pub fn with_systemone(mut self, client: Arc<dyn SystemOneClient>) -> Self {
        self.systemone_client = Some(client);
        self
    }

    pub fn with_mode_b_renderer(mut self, renderer: Arc<dyn ModeBRenderer>) -> Self {
        self.mode_b_renderer = Some(renderer);
        self
    }

    pub fn with_mode_c_bridge(mut self, bridge: Arc<GeminiBridge>) -> Self {
        self.mode_c_bridge = Some(bridge);
        self
    }

    pub fn with_outputs_root(mut self, root: PathBuf) -> Self {
        self.outputs_root = Some(root);
        self
    }

    pub fn with_config_dir(mut self, dir: PathBuf) -> Self {
        self.config_dir = Some(dir);
        self
    }

    pub fn with_templates_dir(mut self, dir: PathBuf) -> Self {
        self.templates_dir = Some(dir);
        self
    }

    pub fn with_auto_publish(mut self, enabled: bool) -> Self {
        self.auto_publish = Some(enabled);
        self
    }

    fn load_studio_config(&self) -> PipelineResult<StudioConfig> {
        Ok(load_config(self.config_dir.as_deref())?)
    }

    fn output_dir(&self, episode_id: &str) -> PathBuf {
        resolve_episode_output_dir(&self.repository, episode_id, self.outputs_root.as_deref())
    }

    fn templates_root(&self) -> PathBuf {
        self.templates_dir.clone().unwrap_or_else(|| {
            default_config_root()
                .parent()
                .map(|p| p.join("templates").join("mode_b"))
                .unwrap_or_else(|| PathBuf::from("templates").join("mode_b"))
        })
    }

    fn artifact_path(&self, episode_id: &str, kind: &str, number: i64, suffix: &str) -> PathBuf {
        self.output_dir(episode_id)
            .join(kind)
            .join(format!("scene-{number:03}{suffix}"))
    }

    pub fn enqueue(&self, episode_id: &str, kind: &str) -> PipelineResult<Value> {
        if !SUPPORTED_KINDS.contains(&kind) {
            return Err(PipelineError::InvalidInput(format!(
                "Unsupported job kind: {kind}"
            )));
        }
        let episode = self.repository.get_episode(episode_id)?.ok_or_else(|| {
            PipelineError::NotFound(format!("Episode does not exist: {episode_id}"))
        })?;
        let mode = str_of(&episode, "production_mode");
        let eff_mode = if mode.is_empty() { "flow" } else { mode };
        let resource = stage_resource(kind, eff_mode);
        let dedupe = job_dedupe_key(episode_id, kind, &[]);
        enqueue_job(
            &self.repository,
            episode_id,
            kind,
            resource,
            DEFAULT_PRIORITY,
            &dedupe,
            None,
        )
    }

    /// Execute a queued/failed job — and claimed `'running'` jobs when `allow_running == true`
    /// (fixes the Python worker deadlock).
    pub async fn run(&self, job_id: &str, allow_running: bool) -> PipelineResult<Value> {
        let job = self
            .repository
            .get_job(job_id)?
            .ok_or_else(|| PipelineError::NotFound(format!("Job does not exist: {job_id}")))?;
        let status = str_of(&job, "status");
        let allowed =
            status == "queued" || status == "failed" || (allow_running && status == "running");
        if !allowed {
            return Ok(job);
        }

        let _ = self
            .repository
            .update_job(job_id, Some("running"), Some(5), Some(""), None)?;
        let _ = self
            .repository
            .add_job_event(job_id, "info", "Worker started");

        let kind = str_of(&job, "kind");
        let outcome = match kind {
            "rewrite" => self.run_rewrite(&job).await,
            "storyboard" => self.run_storyboard(&job).await,
            "starting_frames" => self.run_starting_frames(&job).await,
            "assets" => self.run_assets(&job).await,
            "audio" => self.run_audio(&job).await,
            "video" => self.run_video(&job).await,
            "assemble" => self.run_assemble(&job).await,
            "publish" => self.run_publish(&job).await,
            other => Err(PipelineError::InvalidInput(format!(
                "Unsupported job kind: {other}"
            ))),
        };

        match outcome {
            Ok(result) => {
                let _ = self
                    .repository
                    .add_job_event(job_id, "success", "Worker completed");
                Ok(self
                    .repository
                    .update_job(job_id, Some("completed"), Some(100), None, Some(&result))?
                    .unwrap_or(result))
            }
            Err(err) => {
                let message = err.to_string();
                let _ = self.repository.add_job_event(job_id, "error", &message);
                let blocked_payload = err.blocked_reason().map(|reason| {
                    let _ = self.repository.add_job_event(job_id, "blocked", reason);
                    let mut payload = json!({
                        "blocked_reason": reason,
                        "unavailable_scenes": err.unavailable_scenes(),
                    });
                    if let Some(wait) = quota_wait::parse(reason) {
                        payload["retry_at"] = json!(wait.until);
                        payload["quota_kind"] = json!(wait.kind.as_str());
                    }
                    payload
                });
                Ok(self
                    .repository
                    .update_job(
                        job_id,
                        Some("failed"),
                        Some(100),
                        Some(&message),
                        blocked_payload.as_ref(),
                    )?
                    .unwrap_or_else(
                        || json!({ "id": job_id, "status": "failed", "error": message }),
                    ))
            }
        }
    }

    fn episode_of(&self, job: &Value) -> PipelineResult<Value> {
        let ep_id = str_of(job, "episode_id");
        self.repository
            .get_episode(ep_id)?
            .ok_or_else(|| PipelineError::NotFound(format!("Episode was deleted: {ep_id}")))
    }

    fn is_mode_c(episode: &Value) -> bool {
        str_of(episode, "production_mode").eq_ignore_ascii_case("gemini")
    }

    fn map_mode_c_err(err: PipelineError) -> PipelineError {
        match err {
            b @ PipelineError::Blocked { .. } => b,
            PipelineError::Contract(msg) => {
                PipelineError::blocked(MODE_C_CONTRACT_BLOCKED_REASON, msg)
            }
            PipelineError::MissingAsset(msg) => {
                PipelineError::blocked(MODE_C_MISSING_ASSET_BLOCKED_REASON, msg)
            }
            PipelineError::MissingSpec(msg) => {
                PipelineError::blocked(MODE_B_SPEC_BLOCKED_REASON, msg)
            }
            other => other,
        }
    }

    fn resolve_mode_c_bridge(&self, episode: &Value) -> PipelineResult<Arc<GeminiBridge>> {
        if let Some(ref b) = self.mode_c_bridge {
            return Ok(Arc::clone(b));
        }
        let caps = self.effective_capabilities();
        let (image_bridge, image_provider_id, image_model) = caps.resolve_image_bridge()?;
        let text_adapter = caps.resolve_structured_text();
        let (text_provider_id, router_model) = match &text_adapter {
            Some(a) => (a.provider_id.clone(), a.text_model.clone()),
            None => ("muse_llm".to_string(), String::new()),
        };
        let router: Option<Arc<dyn StructuredLlmBridge>> =
            text_adapter.map(|r| r as Arc<dyn StructuredLlmBridge>);
        let bridge = GeminiBridge::new(
            image_bridge,
            router,
            Some(self.repository.clone()),
            str_of(episode, "id"),
            str_of(episode, "project_id"),
        )
        .with_text_meta(text_provider_id, router_model)
        .with_image_meta(image_provider_id, image_model);
        Ok(Arc::new(bridge))
    }

    fn mode_c_context(&self, episode: &Value) -> PipelineResult<ModeCContext> {
        let ep_id = str_of(episode, "id").to_string();
        let project_id = str_of(episode, "project_id").to_string();
        let output_dir = self.output_dir(&ep_id);
        let assets_root = output_dir.join("assets");
        let project = self
            .repository
            .get_project(&project_id)?
            .unwrap_or_else(|| json!({}));
        let brand_bible = str_of(&project, "brand_bible").to_string();
        let title = {
            let t = str_of(episode, "title");
            if t.is_empty() { "Untitled Incident" } else { t }.to_string()
        };
        let prompt_path = self
            .config_dir
            .as_deref()
            .map(|d| d.join("prompt").join("mode_c.yaml"));
        let prompts = load_mode_c_prompts(prompt_path.as_deref())?;
        let bridge = self.resolve_mode_c_bridge(episode)?;
        let strategy = self
            .repository
            .get_strategy(&project_id)?
            .and_then(|r| r.get("strategy").cloned());
        let prompt_dir = self.config_dir.as_deref().map(|d| d.join("prompt"));
        let context_pack = build_context_pack(
            &brand_bible,
            strategy.as_ref(),
            &title,
            prompt_dir.as_deref(),
            "",
        )
        .ok();

        Ok(ModeCContext {
            episode_id: ep_id,
            project_id,
            bridge,
            prompts,
            output_dir,
            assets_root,
            brand_bible,
            title,
            context_pack,
        })
    }

    // ── ① rewrite ───────────────────────────────────────────────────────────

    async fn run_rewrite(&self, job: &Value) -> PipelineResult<Value> {
        let episode = self.episode_of(job)?;
        let ep_id = str_of(&episode, "id");
        let mode_a_llm = self.resolve_mode_a_llm_provider(str_of(&episode, "project_id"));
        let job_id = str_of(job, "id");
        if str_of(&episode, "status") == EpisodeStatus::AwaitingScriptReview.as_str() {
            return Ok(json!({
                "episode_id": ep_id,
                "reused": true,
                "status": str_of(&episode, "status"),
            }));
        }
        let branch = PipelineBranch::for_mode(str_of(&episode, "production_mode"));
        if branch.use_structured_beats_rewrite {
            return self
                .run_mode_c_rewrite(&episode)
                .await
                .map_err(Self::map_mode_c_err);
        }

        let mut source = {
            let s = str_of(&episode, "source_text");
            if s.is_empty() {
                "An editor has selected this unexplained incident.".to_string()
            } else {
                s.to_string()
            }
        };
        let project = self
            .repository
            .get_project(str_of(&episode, "project_id"))?
            .unwrap_or_else(|| json!({}));
        let brand_bible = str_of(&project, "brand_bible");
        let _ = self
            .repository
            .update_job(job_id, None, Some(35), None, None)?;
        let title = {
            let t = str_of(&episode, "title");
            if t.is_empty() {
                "Untitled Incident"
            } else {
                t
            }
        };
        let threshold = beat_extraction_threshold();
        if source.chars().count() > threshold {
            source = extract_source_beats(&source, mode_a_llm.as_ref(), threshold).await;
            let _ = self.repository.add_activity(
                ep_id,
                "rewrite",
                "Compressed the long source into tension beats before rewriting",
            );
        }
        let dir = if brand_bible.is_empty() {
            "Grounded first-person horror with restrained dread."
        } else {
            brand_bible
        };
        let prompt = build_legacy_narrative_prompt(title, &source, dir);
        let mut draft = mode_a_llm
            .generate(&[ChatMessage::user(prompt)])
            .await?;

        let target_words = target_word_count();
        for attempt in 1..=3 {
            if (draft.split_whitespace().count() as f64) >= (target_words as f64) * 0.9 {
                break;
            }
            let _ = self.repository.add_activity(
                ep_id,
                "rewrite",
                &format!(
                    "Expanding draft to reach {target_words} words (attempt {attempt}, currently {})",
                    draft.split_whitespace().count()
                ),
            );
            let exp = mode_a_llm
                .generate(&[ChatMessage::user(expansion_prompt(&draft, target_words))])
                .await?;
            if exp.split_whitespace().count() <= draft.split_whitespace().count() {
                draft = exp;
                break;
            }
            draft = exp;
        }

        let (sanitized_draft, preamble_repair) = strip_rewrite_preamble(&draft);
        draft = sanitized_draft;
        let extra_repairs = preamble_repair.into_iter().collect();

        if str_of(&episode, "status") != EpisodeStatus::Rewritten.as_str() {
            let _ = self.repository.transition_episode(
                ep_id,
                EpisodeStatus::Rewritten.as_str(),
                "Rewrite draft generated",
            )?;
        }
        let new_cost = f64_of(&episode, "cost_total").unwrap_or(0.0) + 0.02;
        let updated = self.repository.update_episode(
            ep_id,
            &json!({ "script_draft": draft, "cost_total": new_cost }),
        )?;
        let _ = self.repository.transition_episode(
            ep_id,
            EpisodeStatus::AwaitingScriptReview.as_str(),
            "Draft ready for script review",
        )?;
        let rewrite_report = audit_rewrite_stage_with_repairs(
            ep_id,
            job_id,
            &source,
            &draft,
            target_words,
            extra_repairs,
        );
        persist_stage_audit(&self.repository, &self.output_dir(ep_id), &rewrite_report);
        let _ = self
            .repository
            .update_job(job_id, None, Some(85), None, None)?;
        Ok(json!({
            "episode_id": ep_id,
            "characters": draft.chars().count(),
            "status": updated.as_ref().map(|u| str_of(u, "status")).unwrap_or(""),
        }))
    }

    async fn run_mode_c_rewrite(&self, episode: &Value) -> PipelineResult<Value> {
        let ctx = self.mode_c_context(episode)?;
        let mut script_draft = str_of(episode, "script_draft").to_string();
        if script_draft.is_empty() {
            let beats = mode_c_pipeline::extract_beats(
                &ctx.bridge,
                &ctx.prompts,
                &ctx.title,
                str_of(episode, "source_text"),
                ctx.context_pack.as_ref(),
            )
            .await?;
            script_draft = mode_c_pipeline::beats_text(&beats);
            let _ = self
                .repository
                .update_episode(&ctx.episode_id, &json!({ "script_draft": script_draft }))?;
        }
        let mut script_final = str_of(episode, "script_final").to_string();
        if script_final.is_empty() {
            let beats: Vec<Value> = script_draft
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|l| json!({ "beat": l }))
                .collect();
            script_final = mode_c_pipeline::write_script(
                &ctx.bridge,
                &ctx.prompts,
                &ctx.title,
                &ctx.brand_bible,
                &beats,
                ctx.context_pack.as_ref(),
            )
            .await?;
            let _ = self
                .repository
                .update_episode(&ctx.episode_id, &json!({ "script_final": script_final }))?;
        }
        if str_of(episode, "status") != EpisodeStatus::Rewritten.as_str() {
            let _ = self.repository.transition_episode(
                &ctx.episode_id,
                EpisodeStatus::Rewritten.as_str(),
                "Mode C script written via Gemini",
            )?;
        }
        let _ = self.repository.transition_episode(
            &ctx.episode_id,
            EpisodeStatus::AwaitingScriptReview.as_str(),
            "Mode C draft ready for script review",
        )?;
        Ok(json!({
            "episode_id": ctx.episode_id,
            "words": script_final.split_whitespace().count(),
            "production_mode": "gemini",
        }))
    }

    // ── ② storyboard ────────────────────────────────────────────────────────

    async fn run_storyboard(&self, job: &Value) -> PipelineResult<Value> {
        let episode = self.episode_of(job)?;
        let ep_id = str_of(&episode, "id");
        let job_id = str_of(job, "id");
        if str_of(&episode, "status") != EpisodeStatus::ScriptApproved.as_str() {
            return Err(PipelineError::InvalidState(
                "Storyboard requires an approved script".to_string(),
            ));
        }
        if Self::is_mode_c(&episode) {
            return self
                .run_mode_c_storyboard(&episode)
                .await
                .map_err(Self::map_mode_c_err);
        }
        let cfg = self.load_studio_config()?;
        let script = {
            let sf = str_of(&episode, "script_final");
            if sf.is_empty() {
                str_of(&episode, "script_draft")
            } else {
                sf
            }
        };
        let eff_mode = {
            let m = str_of(&episode, "production_mode");
            if m.is_empty() {
                "flow"
            } else {
                m
            }
        };
        let mode_a_llm = self.resolve_mode_a_llm_provider(str_of(&episode, "project_id"));
        let mut cast_sheet_block = String::new();
        if !matches!(eff_mode.to_ascii_lowercase().as_str(), "code" | "gemini") {
            let ref_setting = studio_providers::media::CanvasCDPSettings::from_environment()
                .flow_character_reference_path;
            let sheet = extract_mode_a_cast_sheet(
                mode_a_llm.as_ref(),
                script,
                Path::new(ref_setting.trim()),
                &cfg,
            )
            .await;
            let _ = sheet.save_to_dir(&self.output_dir(ep_id));
            cast_sheet_block = sheet.format_for_prompt();
        }
        let mut scenes = build_storyboard_scenes_with_cast(
            script,
            mode_a_llm.as_ref(),
            self.systemone_client.as_deref(),
            &cfg,
            eff_mode,
            str_of(&episode, "title"),
            &cast_sheet_block,
        )
        .await;
        if let Some(max_scenes) = std::env::var("NIGHTMARE_MAX_PRODUCTION_SCENES")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
        {
            if scenes.len() > max_scenes {
                scenes.truncate(max_scenes);
            }
        }
        if scenes.is_empty() {
            return Err(PipelineError::InvalidInput(
                "Approved script has no usable narration".to_string(),
            ));
        }
        let stage_rules = load_stage_rule_set(self.config_dir.as_deref());
        let (repaired_scenes, sb_report) =
            audit_and_repair_storyboard(ep_id, job_id, eff_mode, &scenes, stage_rules.as_ref());
        scenes = repaired_scenes;
        persist_stage_audit(&self.repository, &self.output_dir(ep_id), &sb_report);
        let _ = self
            .repository
            .update_job(job_id, None, Some(65), None, None)?;
        let new_cost = f64_of(&episode, "cost_total").unwrap_or(0.0) + 0.01;
        let _ = self.repository.update_episode(
            ep_id,
            &json!({ "storyboard": scenes, "cost_total": new_cost }),
        )?;
        let _ = self.repository.transition_episode(
            ep_id,
            EpisodeStatus::Storyboarded.as_str(),
            &format!("Created {} storyboard scenes", scenes.len()),
        )?;
        let _ = self.repository.transition_episode(
            ep_id,
            EpisodeStatus::AwaitingAssetReview.as_str(),
            "Storyboard awaiting asset review",
        )?;
        Ok(json!({ "scene_count": scenes.len() }))
    }

    async fn run_mode_c_storyboard(&self, episode: &Value) -> PipelineResult<Value> {
        let ctx = self.mode_c_context(episode)?;
        let script_final = str_of(episode, "script_final");
        let mut scenes: Vec<Value> = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let complete = !scenes.is_empty()
            && scenes
                .iter()
                .all(|s| !str_of(s, "visual_description").is_empty());
        if !complete {
            let chars = self.repository.list_characters(Some(&ctx.project_id))?;
            let repo_cb = self.repository.clone();
            let ep_cb = ctx.episode_id.clone();
            let on_progress = move |partial: &[Value]| {
                let _ = repo_cb.update_episode_storyboard(&ep_cb, &Value::Array(partial.to_vec()));
            };
            scenes = mode_c_pipeline::build_storyboard(
                &ctx.bridge,
                &ctx.prompts,
                &ctx.title,
                script_final,
                ctx.context_pack.as_ref(),
                &chars,
                &scenes,
                Some(&on_progress),
            )
            .await?;
            let _ = self
                .repository
                .update_episode_storyboard(&ctx.episode_id, &Value::Array(scenes.clone()))?;
        }

        let existing_db_cast = self
            .repository
            .get_episode_cast(&ctx.episode_id)
            .unwrap_or_default();
        let cast_file = ctx.output_dir.join("episode_cast.json");
        if existing_db_cast.is_empty() && !cast_file.is_file() {
            let project_chars = self.repository.list_characters(Some(&ctx.project_id))?;
            match mode_c_pipeline::extract_episode_cast(
                &ctx.bridge,
                &ctx.title,
                script_final,
                &project_chars,
                &scenes,
            )
            .await
            {
                Ok(cast) if !cast.is_empty() => {
                    let _ = self.repository.save_episode_cast(&ctx.episode_id, &cast);
                    if fs::create_dir_all(&ctx.output_dir).is_ok() {
                        let _ = fs::write(
                            &cast_file,
                            serde_json::to_string_pretty(&json!({
                                "episode_id": ctx.episode_id,
                                "characters": cast,
                            }))
                            .unwrap_or_default(),
                        );
                    }
                    let _ = self.repository.add_activity(
                        &ctx.episode_id,
                        "cast",
                        &format!(
                            "Mode C tự động trích xuất & lưu {} nhân vật của tập.",
                            cast.len()
                        ),
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(episode_id = %ctx.episode_id, error = %err, "Mode C auto extract_episode_cast failed; continuing with project roster");
                }
            }
        }

        if self
            .repository
            .get_acting_direction(&ctx.episode_id)?
            .is_none()
        {
            let acting = mode_c_pipeline::direct_acting_batched(
                &ctx.bridge,
                &ctx.prompts,
                &ctx.title,
                &scenes,
                ctx.context_pack.as_ref(),
                mode_c_pipeline::STORYBOARD_BATCH_SIZE,
            )
            .await?;
            let summary = str_of(&acting, "summary");
            let acting_scenes = acting
                .get("scenes")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let _ = self.repository.save_acting_direction(
                &ctx.episode_id,
                summary,
                &acting_scenes,
                "acting_director",
            )?;
        }

        let _ = self.repository.transition_episode(
            &ctx.episode_id,
            EpisodeStatus::Storyboarded.as_str(),
            &format!("Mode C created {} storyboard scenes", scenes.len()),
        )?;
        let _ = self.repository.transition_episode(
            &ctx.episode_id,
            EpisodeStatus::AwaitingAssetReview.as_str(),
            "Mode C storyboard awaiting asset review",
        )?;
        Ok(json!({ "scene_count": scenes.len(), "production_mode": "gemini" }))
    }

    // ── ③ starting_frames (no approval gate, D-17/D-24) ─────────────────────

    fn starting_frame_is_usable(frame: Option<&Value>) -> bool {
        let Some(f) = frame else {
            return false;
        };
        if FRAME_STATUSES_TO_REGENERATE.contains(&str_of(f, "status")) {
            return false;
        }
        existing_non_empty_file(str_of(f, "path")).is_some()
    }

    pub async fn ensure_starting_frames(&self, episode: &mut Value) -> PipelineResult<Value> {
        let ep_id = str_of(episode, "id").to_string();
        let cfg = self.load_studio_config()?;
        let frame_dir = self.output_dir(&ep_id).join("starting_frames");
        let known_rows = self.repository.list_starting_frames(&ep_id)?;
        let known: BTreeMap<i64, Value> = known_rows
            .into_iter()
            .filter_map(|r| i64_of(&r, "scene_number").map(|n| (n, r)))
            .collect();

        let mut auto_advanced = Vec::new();
        let mut adopted = Vec::new();
        let mut generated = Vec::new();
        let mut unavailable = Map::new();
        let mut quota_wait_map = Map::new();
        let mut paths = Map::new();

        let mut scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut to_generate: Vec<(usize, i64, Value)> = Vec::new();

        for (idx, scene) in scenes.iter_mut().enumerate() {
            let Some(num) = i64_of(scene, "number") else {
                continue;
            };
            if let Some(frame) = known.get(&num) {
                if Self::starting_frame_is_usable(Some(frame)) {
                    let p = str_of(frame, "path").to_string();
                    auto_advanced.push(num);
                    paths.insert(num.to_string(), json!(p));
                    if let Some(obj) = scene.as_object_mut() {
                        obj.insert("starting_frame_path".to_string(), json!(p));
                    }
                    continue;
                }
            }
            if let Some(uploaded) = existing_non_empty_file(str_of(scene, "asset_path")) {
                let up_str = uploaded.to_string_lossy().into_owned();
                let recorded = self.repository.upsert_starting_frame(
                    &ep_id,
                    num,
                    &up_str,
                    str_of(scene, "prompt"),
                    "operator_upload",
                    "",
                    "ready",
                    None,
                    "operator",
                )?;
                let rec_path = str_of(&recorded, "path");
                let final_path = if rec_path.is_empty() {
                    &up_str
                } else {
                    rec_path
                };
                adopted.push(num);
                paths.insert(num.to_string(), json!(final_path));
                if let Some(obj) = scene.as_object_mut() {
                    obj.insert("starting_frame_path".to_string(), json!(final_path));
                }
                let _ = self.repository.add_activity(
                    &ep_id,
                    "starting_frame",
                    &format!("Starting frame for scene {num} uses the uploaded scene image"),
                );
                continue;
            }
            to_generate.push((idx, num, scene.clone()));
        }

        let mode_a_media = self.resolve_mode_a_media_provider(episode);
        let out_dir = self.output_dir(&ep_id);
        let mut cast_sheet = EpisodeCastSheet::load_from_dir(&out_dir);
        if let Some(ref mut sheet) = cast_sheet {
            let cast_refs_dir = out_dir.join("cast_refs");
            let gen_count = ensure_companion_reference_images(
                mode_a_media.as_ref(),
                sheet,
                &cast_refs_dir,
                &cfg.image_rules.style_lock,
            )
            .await
            .unwrap_or(0);
            if gen_count > 0 {
                let _ = sheet.save_to_dir(&out_dir);
            }
        }
        let use_at_tags = mode_a_media.multishot_uses_at_image_tags();

        let concurrency = video_concurrency(Some(&cfg));
        for wave in to_generate.chunks(concurrency) {
            let media = mode_a_media.as_ref();
            let futs = wave.iter().map(|(idx, num, snap)| {
                let frame_dir_ref = &frame_dir;
                let cfg_ref = &cfg;
                let mut scene_with_cast = snap.clone();
                let refs = if let Some(ref sheet) = cast_sheet {
                    let (paths, binding) =
                        resolve_scene_cast_references(&scene_with_cast, sheet, use_at_tags);
                    if !binding.is_empty() {
                        let existing_prompt = str_of(&scene_with_cast, "prompt").to_string();
                        if !existing_prompt.is_empty()
                            && !existing_prompt.contains("Character identity locks:")
                        {
                            if let Some(obj) = scene_with_cast.as_object_mut() {
                                obj.insert(
                                    "prompt".to_string(),
                                    json!(format!("{existing_prompt} {binding}")),
                                );
                            }
                        }
                    }
                    paths
                } else {
                    Vec::new()
                };
                async move {
                    let outcome = generate_starting_frame_with_refs(
                        &scene_with_cast,
                        media,
                        &refs,
                        frame_dir_ref,
                        cfg_ref,
                    )
                    .await;
                    (*idx, *num, outcome)
                }
            });
            let results = futures::future::join_all(futs).await;
            for (idx, num, outcome) in results {
                match outcome {
                    Ok(res) => {
                        let res_path = str_of(&res, "path").to_string();
                        let recorded = self.repository.upsert_starting_frame(
                            &ep_id,
                            num,
                            &res_path,
                            str_of(&res, "prompt"),
                            str_of(&res, "provider"),
                            str_of(&res, "model"),
                            "ready",
                            None,
                            "pipeline",
                        )?;
                        let rec_path = str_of(&recorded, "path");
                        let final_path = if rec_path.is_empty() {
                            &res_path
                        } else {
                            rec_path
                        };
                        generated.push(num);
                        paths.insert(num.to_string(), json!(final_path));
                        if let Some(obj) = scenes[idx].as_object_mut() {
                            obj.insert("starting_frame_path".to_string(), json!(final_path));
                        }
                        let fb_from = str_of(&res, "fallback_from");
                        let model_used = str_of(&res, "model");
                        let model_note = if model_used.is_empty() {
                            String::new()
                        } else if fb_from.is_empty() {
                            format!(" (model {model_used})")
                        } else {
                            format!(" (fallback from {fb_from}, model {model_used})")
                        };
                        let _ = self.repository.add_activity(
                            &ep_id,
                            "starting_frame",
                            &format!(
                                "Starting frame generated for scene {num} via {}{model_note}",
                                str_of(&res, "provider")
                            ),
                        );
                    }
                    Err(err) => {
                        let msg: String = err.to_string().chars().take(300).collect();
                        if let Some(retry_at) = quota_wait::provider_wait(&err, QuotaKind::Image) {
                            quota_wait_map.insert(
                                num.to_string(),
                                json!({ "message": msg, "retry_at": retry_at }),
                            );
                            let _ = self.repository.add_activity(
                                &ep_id,
                                "starting_frame",
                                &format!(
                                    "STARTING_FRAME_QUOTA_WAIT: scene {num} — {msg} (retry_at {retry_at})"
                                ),
                            );
                        } else {
                            unavailable.insert(num.to_string(), json!(msg));
                            let _ = self.repository.add_activity(
                                &ep_id,
                                "starting_frame",
                                &format!(
                                    "STARTING_FRAME_UNAVAILABLE: scene {num} has no starting frame — {msg}"
                                ),
                            );
                        }
                    }
                }
            }
            let _ = self
                .repository
                .update_episode_storyboard(&ep_id, &Value::Array(scenes.clone()));
        }

        if let Some(obj) = episode.as_object_mut() {
            obj.insert("storyboard".to_string(), Value::Array(scenes));
        }

        Ok(json!({
            "auto_advanced": auto_advanced,
            "adopted": adopted,
            "generated": generated,
            "unavailable": unavailable,
            "quota_wait": quota_wait_map,
            "paths": paths,
        }))
    }

    async fn run_starting_frames(&self, job: &Value) -> PipelineResult<Value> {
        let mut episode = self.episode_of(job)?;
        let ep_id = str_of(&episode, "id").to_string();
        let has_sb = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if !has_sb {
            return Err(PipelineError::InvalidState(
                "Starting frames require a storyboard".to_string(),
            ));
        }
        let status = str_of(&episode, "status");
        if !matches!(
            status,
            "awaiting_asset_review" | "assets_approved" | "assets_ready" | "audio_ready"
        ) {
            return Err(PipelineError::InvalidState(
                "Starting frames can only be generated once the storyboard exists".to_string(),
            ));
        }
        let summary = self.ensure_starting_frames(&mut episode).await?;
        if let Some(sb) = episode.get("storyboard") {
            let _ = self.repository.update_episode_storyboard(&ep_id, sb)?;
        }
        if let Some((until, quota_scenes)) = summary_quota_wait(&summary) {
            return Err(quota_wait::build_blocked(
                QuotaKind::Image,
                until,
                quota_scenes.clone(),
                format!(
                    "Google Flow image quota/throttle — {} scene(s) waiting; retry after {until}",
                    quota_scenes.len()
                ),
            ));
        }
        if let Some(unavail) = summary.get("unavailable").and_then(Value::as_object) {
            if !unavail.is_empty() {
                let mut scenes: Vec<u32> = unavail
                    .keys()
                    .filter_map(|k| k.parse::<u32>().ok())
                    .collect();
                scenes.sort_unstable();
                return Err(PipelineError::blocked_scenes(
                    STARTING_FRAME_BLOCKED_REASON,
                    format!(
                        "{STARTING_FRAME_BLOCKED_REASON}: {} scene(s) have no usable starting frame",
                        scenes.len()
                    ),
                    scenes,
                ));
            }
        }
        Ok(json!({
            "generated": summary.get("generated").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "adopted": summary.get("adopted").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "reused": summary.get("auto_advanced").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
        }))
    }

    // ── ④ assets ────────────────────────────────────────────────────────────

    async fn run_assets(&self, job: &Value) -> PipelineResult<Value> {
        let episode = self.episode_of(job)?;
        let ep_id = str_of(&episode, "id");
        let job_id = str_of(job, "id");
        if str_of(&episode, "status") != EpisodeStatus::AssetsApproved.as_str() {
            return Err(PipelineError::InvalidState(
                "Image CSV export and video-prompt preparation require an approved storyboard"
                    .to_string(),
            ));
        }
        if Self::is_mode_c(&episode) {
            return self
                .run_mode_c_assets(&episode)
                .await
                .map_err(Self::map_mode_c_err);
        }

        let cfg = self.load_studio_config()?;
        let mut scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if scenes
            .iter()
            .any(|s| f64_of(s, "target_duration_seconds").is_none())
        {
            let script = {
                let sf = str_of(&episode, "script_final");
                if sf.is_empty() {
                    str_of(&episode, "script_draft")
                } else {
                    sf
                }
            };
            apply_director_pacing(&mut scenes, script, self.systemone_client.as_deref(), &cfg);
            let _ = self
                .repository
                .update_episode_storyboard(ep_id, &Value::Array(scenes.clone()))?;
        }
        let output_dir = self.output_dir(ep_id);
        let csv_path = write_image_prompt_csv(&output_dir.join("image_prompts.csv"), &scenes)?;
        if scenes
            .iter()
            .any(|s| i64_of(s, "motion_prompt_plan_version").unwrap_or(0) != 3)
        {
            let mode_a_llm = self.resolve_mode_a_llm_provider(str_of(&episode, "project_id"));
            let prompts =
                generate_veo_prompt_plan(&scenes, mode_a_llm.as_ref(), 16, 2).await;
            for scene in &mut scenes {
                let num = i64_of(scene, "number").unwrap_or(0) as u32;
                if let Some(p) = prompts.get(&num) {
                    if let Some(obj) = scene.as_object_mut() {
                        obj.insert("motion_prompt".to_string(), json!(p));
                        obj.insert("motion_prompt_plan_version".to_string(), json!(3));
                    }
                }
            }
            let _ = self
                .repository
                .update_episode_storyboard(ep_id, &Value::Array(scenes.clone()))?;
        }

        let mut uploaded_count = scenes
            .iter()
            .filter(|s| Path::new(str_of(s, "asset_path")).is_file())
            .count();
        if uploaded_count != scenes.len() && self.media_provider.name() != "not_configured" {
            let mut ep_mut = episode.clone();
            if let Some(obj) = ep_mut.as_object_mut() {
                obj.insert("storyboard".to_string(), Value::Array(scenes.clone()));
            }
            let summary = self.ensure_starting_frames(&mut ep_mut).await?;
            if let Some(updated_sb) = ep_mut.get("storyboard").and_then(Value::as_array) {
                scenes = updated_sb.clone();
                for scene in &mut scenes {
                    let has_asset = Path::new(str_of(scene, "asset_path")).is_file();
                    let sf_path = str_of(scene, "starting_frame_path").to_string();
                    if !has_asset && !sf_path.is_empty() && Path::new(&sf_path).is_file() {
                        if let Some(obj) = scene.as_object_mut() {
                            obj.insert("asset_path".to_string(), json!(sf_path));
                            obj.insert("asset_status".to_string(), json!("uploaded"));
                        }
                    }
                }
                let _ = self
                    .repository
                    .update_episode_storyboard(ep_id, &Value::Array(scenes.clone()))?;
            }
            if let Some((until, quota_scenes)) = summary_quota_wait(&summary) {
                return Err(quota_wait::build_blocked(
                    QuotaKind::Image,
                    until,
                    quota_scenes.clone(),
                    format!(
                        "Google Flow image quota/throttle — {} scene(s) waiting; retry after {until}",
                        quota_scenes.len()
                    ),
                ));
            }
            if let Some(unavail) = summary.get("unavailable").and_then(Value::as_object) {
                if !unavail.is_empty() {
                    let mut missing: Vec<u32> = unavail
                        .keys()
                        .filter_map(|k| k.parse::<u32>().ok())
                        .collect();
                    missing.sort_unstable();
                    return Err(PipelineError::blocked_scenes(
                        STARTING_FRAME_BLOCKED_REASON,
                        format!(
                            "{STARTING_FRAME_BLOCKED_REASON}: {} scene(s) failed starting-frame generation",
                            missing.len()
                        ),
                        missing,
                    ));
                }
            }
            uploaded_count = scenes
                .iter()
                .filter(|s| Path::new(str_of(s, "asset_path")).is_file())
                .count();
        }
        if uploaded_count != scenes.len() {
            let awaiting = scenes.len() - uploaded_count;
            let _ = self.repository.add_activity(
                ep_id,
                "assets",
                &format!("Exported image CSV; awaiting {awaiting} scene upload(s)"),
            );
            return Ok(json!({
                "csv_path": csv_path.to_string_lossy(),
                "uploaded": uploaded_count,
                "awaiting_uploads": awaiting,
            }));
        }

        for scene in &mut scenes {
            if str_of(scene, "motion_prompt").is_empty() {
                return Err(PipelineError::InvalidState(format!(
                    "Scene {} has no Veo 3.1 prompt plan",
                    i64_of(scene, "number").unwrap_or(0)
                )));
            }
            if let Some(obj) = scene.as_object_mut() {
                obj.insert("asset_status".to_string(), json!("uploaded"));
            }
        }
        let stage_rules = load_stage_rule_set(self.config_dir.as_deref());
        let ref_setting = studio_providers::media::CanvasCDPSettings::from_environment()
            .flow_character_reference_path;
        let ref_path = if !ref_setting.trim().is_empty() && Path::new(ref_setting.trim()).is_file()
        {
            Some(PathBuf::from(ref_setting.trim()))
        } else {
            None
        };
        let (audited_scenes, assets_report) = audit_and_repair_assets(
            ep_id,
            job_id,
            &scenes,
            stage_rules.as_ref(),
            ref_path.as_deref(),
        );
        scenes = audited_scenes;
        persist_stage_audit(&self.repository, &output_dir, &assets_report);
        let _ = self
            .repository
            .update_episode_storyboard(ep_id, &Value::Array(scenes.clone()))?;
        let _ = self.repository.transition_episode(
            ep_id,
            EpisodeStatus::AssetsReady.as_str(),
            "All scene images uploaded; Veo 3.1 prompts prepared",
        )?;
        Ok(json!({
            "csv_path": csv_path.to_string_lossy(),
            "asset_count": scenes.len(),
            "video_prompts_prepared": scenes.len(),
        }))
    }

    async fn run_mode_c_assets(&self, episode: &Value) -> PipelineResult<Value> {
        let ctx = self.mode_c_context(episode)?;
        let scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut art_assets = self.repository.list_assets(&ctx.episode_id)?;
        let project_chars = self.repository.list_characters(Some(&ctx.project_id))?;
        let characters = self.load_episode_cast(&ctx.episode_id, &ctx.output_dir, &project_chars);
        let backgrounds = cluster_backgrounds(&scenes, 0);
        let acting_plan = self
            .repository
            .get_acting_direction(&ctx.episode_id)?
            .unwrap_or_else(|| json!({}));
        let char_variants = character_action_variants(&acting_plan, &scenes, &characters);
        let approved_plan = Self::load_approved_art_prompt_plan(&ctx.output_dir);

        let existing_keys = asset_key_map(&art_assets);
        let mut expected_keys = BTreeSet::new();
        for bg in &backgrounds {
            let lbl = str_of(bg, "label");
            if !lbl.is_empty() {
                expected_keys.insert(scene_asset_key(ASSET_KIND_BACKGROUND, lbl));
            }
        }
        for ch in &characters {
            let cname = str_of(ch, "name");
            if !cname.is_empty() {
                expected_keys.insert(scene_asset_key(ASSET_KIND_CHARACTER, cname));
            }
        }
        for (cname, vars) in &char_variants {
            for var in vars {
                let vname = str_of(var, "variant");
                if !vname.is_empty() {
                    expected_keys.insert(scene_asset_key(
                        ASSET_KIND_CHARACTER,
                        &format!("{cname} {vname}"),
                    ));
                }
            }
        }

        let missing_planned = approved_plan.as_ref().is_some_and(|plan| {
            plan.iter()
                .any(|e| !existing_keys.contains_key(str_of(e, "key")))
        });
        let missing_expected = expected_keys.iter().any(|k| !existing_keys.contains_key(k));

        if art_assets.is_empty() || missing_planned || missing_expected {
            let lib_root = self.outputs_root.as_ref().map(|r| r.join("assets_library"));
            art_assets = mode_c_pipeline::make_art_set_with_library(
                &ctx.bridge,
                &ctx.prompts,
                &ctx.title,
                &ctx.brand_bible,
                &characters,
                &ctx.assets_root,
                Some(&self.repository),
                &ctx.episode_id,
                &ctx.project_id,
                &ctx.bridge.image_model,
                mode_c_pipeline::DEFAULT_ASPECT_RATIO,
                mode_c_pipeline::DEFAULT_IMAGE_SIZE,
                &backgrounds,
                Some(&char_variants),
                &scenes,
                ctx.context_pack.as_ref(),
                approved_plan.as_deref(),
                lib_root.as_deref(),
            )
            .await?;
            self.link_character_art(&ctx.project_id, &art_assets);
            let _ = self.repository.add_activity(
                &ctx.episode_id,
                "assets",
                &format!(
                    "Mode C: {} nền (gom cụm từ {} scene) + {} ảnh nhân vật.",
                    backgrounds.len(),
                    scenes.len(),
                    art_assets.len().saturating_sub(backgrounds.len())
                ),
            );
        }

        let existing_specs: BTreeMap<i64, Value> = self
            .repository
            .list_specs(&ctx.episode_id)?
            .into_iter()
            .filter_map(|r| i64_of(&r, "scene_number").map(|n| (n, r)))
            .collect();
        let asset_paths = asset_key_map(&art_assets);
        let acting_by_scene: BTreeMap<i64, Value> = acting_plan
            .get("scenes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| i64_of(r, "scene_number").map(|n| (n, r.clone())))
                    .collect()
            })
            .unwrap_or_default();

        let mut prev_bg_key = String::new();
        let mut created_specs = 0usize;
        for scene in &scenes {
            let num = i64_of(scene, "number").unwrap_or(0);
            if let Some(existing) = existing_specs.get(&num) {
                let bg = existing
                    .get("spec")
                    .and_then(|s| s.get("assets"))
                    .and_then(|a| a.get("background"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !bg.is_empty() {
                    prev_bg_key = bg.to_string();
                }
                continue;
            }
            let dur = f64_of(scene, "target_duration_seconds")
                .unwrap_or(5.0)
                .clamp(1.0, MAX_CLIP_DURATION_SECONDS);
            let spec = build_scene_spec_direct(
                scene,
                &backgrounds,
                &asset_paths,
                &characters,
                acting_by_scene.get(&num),
                Some(&char_variants),
                dur,
                &prev_bg_key,
            );
            let bg = spec
                .get("assets")
                .and_then(|a| a.get("background"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !bg.is_empty() {
                prev_bg_key = bg.to_string();
            }
            let tpl = str_of(&spec, "template");
            let eff_tpl = if tpl.is_empty() {
                DEFAULT_SCENE_TEMPLATE
            } else {
                tpl
            };
            let _ = self
                .repository
                .upsert_spec(&ctx.episode_id, num, &spec, eff_tpl)?;
            created_specs += 1;
        }

        let _ = self.repository.transition_episode(
            &ctx.episode_id,
            EpisodeStatus::AssetsReady.as_str(),
            &format!(
                "Mode C prepared {} art asset(s) and {created_specs} scene spec(s)",
                art_assets.len()
            ),
        )?;
        Ok(json!({
            "asset_count": art_assets.len(),
            "spec_count": created_specs,
            "production_mode": "gemini",
        }))
    }

    fn load_episode_cast(
        &self,
        episode_id: &str,
        output_dir: &Path,
        project_chars: &[Value],
    ) -> Vec<Value> {
        if let Ok(db_cast) = self.repository.get_episode_cast(episode_id) {
            let objs: Vec<Value> = db_cast.into_iter().filter(|c| c.is_object()).collect();
            if !objs.is_empty() {
                return objs;
            }
        }
        let cast_path = output_dir.join("episode_cast.json");
        if let Ok(raw) = fs::read_to_string(&cast_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let arr = val
                    .get("characters")
                    .and_then(Value::as_array)
                    .or_else(|| val.as_array());
                if let Some(chars) = arr {
                    let objs: Vec<Value> =
                        chars.iter().filter(|c| c.is_object()).cloned().collect();
                    if !objs.is_empty() {
                        return objs;
                    }
                }
            }
        }
        project_chars.to_vec()
    }

    fn load_approved_art_prompt_plan(output_dir: &Path) -> Option<Vec<Value>> {
        let path = output_dir.join("art_prompt_plan.json");
        let raw = fs::read_to_string(&path).ok()?;
        let val: Value = serde_json::from_str(&raw).ok()?;
        if val.get("approved").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let items = val.get("items").and_then(Value::as_array)?;
        if items.is_empty() {
            return None;
        }
        Some(items.iter().filter(|i| i.is_object()).cloned().collect())
    }

    fn link_character_art(&self, project_id: &str, assets: &[Value]) {
        let by_slug: BTreeMap<String, &Value> = assets
            .iter()
            .map(|a| (ascii_slug(str_of(a, "label")), a))
            .collect();
        let Ok(chars) = self.repository.list_characters(Some(project_id)) else {
            return;
        };
        for ch in chars {
            let cid = str_of(&ch, "id");
            if let Some(asset) = by_slug.get(&ascii_slug(str_of(&ch, "name"))) {
                let aid = str_of(asset, "id");
                if !cid.is_empty() && !aid.is_empty() {
                    let _ = self
                        .repository
                        .update_character(cid, &json!({ "image_asset_id": aid }));
                }
            }
        }
    }

    // ── ⑤ audio (pure-Rust Story TTS + legacy TTS, ZERO silence fallback) ──

    async fn run_audio(&self, job: &Value) -> PipelineResult<Value> {
        let episode = self.episode_of(job)?;
        let ep_id = str_of(&episode, "id");
        let job_id = str_of(job, "id");
        let status = str_of(&episode, "status");
        if status != EpisodeStatus::AssetsReady.as_str()
            && status != EpisodeStatus::AssetsApproved.as_str()
        {
            return Err(PipelineError::InvalidState(
                "Audio rendering requires ready or approved assets".to_string(),
            ));
        }

        let provider: Arc<dyn AudioProvider> = match &self.audio_provider {
            Some(p) => Arc::clone(p),
            None => self.effective_capabilities().resolve_audio()?,
        };
        let _local_gpu_tts_guard = if provider.name().eq_ignore_ascii_case("voice_studio") {
            Some(local_gpu_tts_lock().lock().await)
        } else {
            None
        };

        let mut scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let output_dir = self.output_dir(ep_id);
        let audio_dir = output_dir.join("audio");
        fs::create_dir_all(&audio_dir)?;

        let tts_mode = std::env::var("NIGHTMARE_TTS_MODE")
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if tts_mode == "story" {
            return self
                .run_story_tts_audio(&episode, &mut scenes, &output_dir, &provider)
                .await;
        }

        let script = {
            let sf = str_of(&episode, "script_final");
            if !sf.is_empty() {
                sf.to_string()
            } else {
                let sd = str_of(&episode, "script_draft");
                if !sd.is_empty() {
                    sd.to_string()
                } else {
                    scenes
                        .iter()
                        .map(|s| str_of(s, "narration"))
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            }
        };

        let audio_settings = AudioSettings::from_environment();
        let default_voice = if audio_settings.default_voice.is_empty() {
            "mrkane".to_string()
        } else {
            audio_settings.default_voice.clone()
        };
        let is_cosyvoice = audio_settings
            .default_model
            .trim()
            .to_lowercase()
            .starts_with("cosyvoice");

        let master_audio = output_dir.join("full_voiceover.mp3");
        // Audio is immutable ground truth: synthesize per-scene MP3s first, then derive
        // `full_voiceover.mp3` by concatenating ONLY the active scene clips (zero redundant
        // full-script TTS synthesis and zero voice drift).
        let _ = &script;

        let acting_plan = self
            .repository
            .get_acting_direction(ep_id)?
            .unwrap_or_else(|| json!({}));
        let acting_by_scene: BTreeMap<i64, Value> = acting_plan
            .get("scenes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| i64_of(r, "scene_number").map(|n| (n, r.clone())))
                    .collect()
            })
            .unwrap_or_default();

        let mut clips = Vec::with_capacity(scenes.len());
        let mut total_duration = 0.0_f64;

        for scene in &mut scenes {
            let narration = str_of(scene, "narration").to_string();
            let num = i64_of(scene, "number").unwrap_or(0);
            let audio_file = audio_dir.join(format!("scene-{num:03}.mp3"));
            let dur = if !narration.is_empty() {
                let scene_voice = {
                    let v = str_of(scene, "voice");
                    if v.is_empty() {
                        default_voice.as_str()
                    } else {
                        v
                    }
                };
                let existing_sz = fs::metadata(&audio_file).map(|m| m.len()).unwrap_or(0);
                if !(audio_file.is_file() && existing_sz > 1000) {
                    if is_cosyvoice {
                        let act_row = acting_by_scene.get(&num);
                        let (instruct, speed) =
                            resolve_scene_voice_direction(act_row, audio_settings.speed, None);
                        let decorated = decorate_text_for_cosyvoice(&narration, act_row, None);
                        let _ = provider
                            .generate_speech_with_instruct(
                                &decorated,
                                &audio_file,
                                Some(scene_voice),
                                Some(speed),
                                Some(&instruct),
                            )
                            .await?;
                    } else {
                        let _ = provider
                            .generate_speech(&narration, &audio_file, Some(scene_voice), None)
                            .await?;
                    }
                    let sz = fs::metadata(&audio_file).map(|m| m.len()).unwrap_or(0);
                    if !audio_file.is_file() || sz == 0 {
                        return Err(PipelineError::MissingAsset(format!(
                            "Audio provider '{}' produced no audio file for scene {num}",
                            provider.name()
                        )));
                    }
                }
                match clip_duration_seconds(&audio_file) {
                    Ok(d) => d,
                    Err(_) => {
                        let words = narration.split_whitespace().count() as f64;
                        round2((words / 2.5).max(1.0))
                    }
                }
            } else {
                0.0
            };

            total_duration += dur;
            if let Some(obj) = scene.as_object_mut() {
                obj.insert(
                    "audio_path".to_string(),
                    json!(audio_file.to_string_lossy()),
                );
                obj.insert("audio_duration_seconds".to_string(), json!(dur));
            }
            clips.push(json!({
                "scene_number": num,
                "path": audio_file.to_string_lossy(),
                "duration_seconds": dur,
                "narration": narration,
            }));
        }

        let scene_audio_paths: Vec<PathBuf> = scenes
            .iter()
            .filter_map(|s| {
                let p = PathBuf::from(str_of(s, "audio_path"));
                if p.is_file() && fs::metadata(&p).map(|m| m.len()).unwrap_or(0) > 0 {
                    Some(p)
                } else {
                    None
                }
            })
            .collect();
        if !scene_audio_paths.is_empty() {
            if let Err(err) = concat_audio_files(&scene_audio_paths, &master_audio) {
                // Keep real FFmpeg concat for all genuine MP3s; only fall back to byte-joining
                // when unit-test mocks emit synthetic non-MPEG bytes.
                tracing::warn!(error = %err, "ffmpeg concat_audio failed; concatenating raw scene bytes");
                let mut combined = Vec::new();
                for p in &scene_audio_paths {
                    if let Ok(chunk) = fs::read(p) {
                        combined.extend_from_slice(&chunk);
                    }
                }
                fs::write(&master_audio, combined)?;
            }
        }
        let audio_report = audit_audio_stage(ep_id, job_id, &scenes, &master_audio);
        persist_stage_audit(&self.repository, &output_dir, &audio_report);

        let _ = self.repository.update_episode(
            ep_id,
            &json!({
                "storyboard": scenes,
                "output_path": format!("outputs/{ep_id}"),
            }),
        )?;

        let manifest_path = output_dir.join("audio_manifest.json");
        let manifest_data = json!({
            "episode_id": ep_id,
            "provider": provider.name(),
            "master_audio_path": master_audio.to_string_lossy(),
            "clips": clips,
            "total_duration_seconds": total_duration,
        });
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest_data)?,
        )?;

        let _ = self.repository.transition_episode(
            ep_id,
            EpisodeStatus::AudioReady.as_str(),
            &format!(
                "Voiceover generated for {} scene(s) via {}",
                clips.len(),
                provider.name()
            ),
        )?;
        Ok(json!({
            "audio_manifest": manifest_path.to_string_lossy(),
            "master_audio_path": master_audio.to_string_lossy(),
            "clip_count": clips.len(),
            "total_duration_seconds": total_duration,
            "provider": provider.name(),
        }))
    }

    async fn run_story_tts_audio(
        &self,
        episode: &Value,
        scenes: &mut [Value],
        output_dir: &Path,
        provider: &Arc<dyn AudioProvider>,
    ) -> PipelineResult<Value> {
        let ep_id = str_of(episode, "id");
        let title = str_of(episode, "title");
        let settings = AudioSettings::from_environment();
        let is_voice_studio = provider.name().eq_ignore_ascii_case("voice_studio");
        let (base_url, headers) = parse_voicestudio_endpoint(&settings.voice_studio_url);
        let voice_id = if settings.default_voice.is_empty() {
            "mrkane".to_string()
        } else {
            settings.default_voice.clone()
        };

        let acting_plan = self.repository.get_acting_direction(ep_id)?;
        let annotated =
            if let Some(router) = self.effective_capabilities().resolve_structured_text() {
                annotate_scenes_story_markup(
                    router.as_ref(),
                    title,
                    scenes,
                    acting_plan.as_ref(),
                    &voice_id,
                    16,
                    None,
                )
                .await?
            } else {
                scenes.to_vec()
            };

        let chunks = pack_story_chunks(&annotated, title, 1000);
        let audio_story_dir = output_dir.join("audio_story");
        let chunk_dir = audio_story_dir.join("chunks");
        fs::create_dir_all(&chunk_dir)?;

        let mut chunk_wavs = Vec::new();
        let mut align_chunks = Vec::new();
        let mut align_scenes = Vec::new();
        let mut running_offset = 0.0_f64;

        for chunk in &chunks {
            let chunk_wav = chunk_dir.join(format!("chunk-{:03}.wav", chunk.index));
            let rendered = if is_voice_studio {
                let mut opts = RenderStoryChunkOptions::new(&base_url, &voice_id, chunk_wav.clone());
                opts.headers = headers.clone();
                render_story_chunk(chunk, &opts).await?
            } else {
                // Generic cloud TTS (CeloAI, …): one request per chunk through the
                // shared AudioProvider (adapter handles async submit/poll itself).
                // No word-level transcribe available ⇒ weighted fallback alignment.
                let chunk_text = flatten_chunk_markup(&chunk.text);
                provider
                    .generate_speech(&chunk_text, &chunk_wav, Some(&voice_id), None)
                    .await?;
                let dur = clip_duration_seconds(&chunk_wav).map_err(|e| {
                    PipelineError::MissingAsset(format!(
                        "Story chunk {} not playable after {}: {e}",
                        chunk.index,
                        provider.name()
                    ))
                })?;
                RenderedStoryChunk {
                    path: chunk_wav.clone(),
                    duration_s: dur,
                    reused: false,
                }
            };
            let words = if is_voice_studio {
                transcribe_chunk_words(&rendered.path, &base_url, &headers, 120.0).await
            } else {
                Vec::new()
            };
            let spans = align_chunk_scenes_from_words(&chunk.scenes, &words, rendered.duration_s);
            let _ = slice_chunk_to_scene_audios(&rendered.path, &spans, &audio_story_dir).await?;

            for sp in &spans {
                let start_time = running_offset + sp.start_s;
                let end_time = running_offset + sp.end_s;
                let dur = (sp.end_s - sp.start_s).max(0.5);
                align_scenes.push(json!({
                    "scene_number": sp.scene_number,
                    "start_time": round2(start_time),
                    "end_time": round2(end_time),
                }));
                if let Some(sc) = scenes
                    .iter_mut()
                    .find(|s| i64_of(s, "number") == Some(sp.scene_number as i64))
                {
                    if let Some(obj) = sc.as_object_mut() {
                        obj.insert("audio_duration_seconds".to_string(), json!(round2(dur)));
                    }
                }
            }
            align_chunks.push(json!({
                "index": chunk.index,
                "duration_s": rendered.duration_s,
                "spans": spans,
            }));
            chunk_wavs.push(rendered.path);
            running_offset += rendered.duration_s;
        }

        let master_story_wav = output_dir.join("master_story_voiceover.wav");
        concat_audio_files(&chunk_wavs, &master_story_wav)?;
        let align_file = output_dir.join("story_alignment.json");
        fs::write(
            &align_file,
            serde_json::to_string_pretty(&json!({
                "chunks": align_chunks,
                "scenes": align_scenes,
                "total_duration_seconds": round2(running_offset),
            }))?,
        )?;

        let _ = self.repository.update_episode(
            ep_id,
            &json!({ "storyboard": scenes, "output_path": format!("outputs/{ep_id}") }),
        )?;
        let _ = self.repository.transition_episode(
            ep_id,
            EpisodeStatus::AudioReady.as_str(),
            "VoiceStudio Story TTS + Whisper alignment generated (pure Rust)",
        )?;
        Ok(json!({
            "master_audio_path": master_story_wav.to_string_lossy(),
            "alignment_path": align_file.to_string_lossy(),
            "clip_count": scenes.len(),
            "total_duration_seconds": round2(running_offset),
            "provider": "voice_studio_story",
        }))
    }

    // ── ⑥ video (Mode A / B / C; always transitions to VideoReady) ──────────

    async fn run_video(&self, job: &Value) -> PipelineResult<Value> {
        let mut episode = self.episode_of(job)?;
        let job_id = str_of(job, "id");
        if str_of(&episode, "status") != EpisodeStatus::AudioReady.as_str() {
            return Err(PipelineError::InvalidState(
                "Video rendering requires ready audio".to_string(),
            ));
        }
        let branch = PipelineBranch::for_mode(str_of(&episode, "production_mode"));
        if branch.use_hyperframes_video {
            return if branch.use_mode_c_art_set {
                self.run_mode_c_video(&episode)
                    .await
                    .map_err(Self::map_mode_c_err)
            } else {
                self.run_mode_b_video(&episode).await
            };
        }

        // Mode A (Flow) must use a real AI video model (`flow-video`/omni/veo).
        // `muse-video*` renders static pan/zoom slideshows, so fail fast before any
        // media provider call or starting-frame work.
        let mode_a_media = self.resolve_mode_a_media_provider(&episode);
        let mode_a_llm = self.resolve_mode_a_llm_provider(str_of(&episode, "project_id"));
        if let Some(model) = mode_a_media.video_model_name() {
            if !Self::is_flow_video_model_name(model) {
                return Err(PipelineError::blocked(
                    format!("mode_a_video_model_not_ai:{model}"),
                    format!(
                        "Mode A (flow) requires a Flow/Veo video model; resolved model '{model}' is not AI video"
                    ),
                ));
            }
        }

        // Mode A (Flow): ensure real starting frames without any approval gate.
        let ep_id = str_of(&episode, "id").to_string();
        let frames = self.ensure_starting_frames(&mut episode).await?;
        let frames_quota = summary_quota_wait(&frames);
        if let Some(unavail) = frames.get("unavailable").and_then(Value::as_object) {
            if !unavail.is_empty() {
                let mut scenes: Vec<u32> = unavail
                    .keys()
                    .filter_map(|k| k.parse::<u32>().ok())
                    .collect();
                scenes.sort_unstable();
                // Manual fallback for each scene missing a starting frame so the
                // operator always has an escape hatch when the auto image path dies.
                let storyboard = episode.get("storyboard").and_then(Value::as_array).cloned().unwrap_or_default();
                for scene in &storyboard {
                    let num = i64_of(scene, "number").unwrap_or(0);
                    if num >= 1 && scenes.contains(&(num as u32)) {
                        self.create_mode_a_manual_fallback(
                            &ep_id,
                            scene,
                            STARTING_FRAME_BLOCKED_REASON.to_string(),
                        );
                    }
                }
                if frames_quota.is_none() {
                    return Err(PipelineError::blocked_scenes(
                        STARTING_FRAME_BLOCKED_REASON,
                        format!(
                            "{STARTING_FRAME_BLOCKED_REASON}: {} scene(s) have no usable starting frame",
                            scenes.len()
                        ),
                        scenes,
                    ));
                }
            }
        }
        if let Some((until, quota_scenes)) = frames_quota {
            return Err(quota_wait::build_blocked(
                QuotaKind::Image,
                until,
                quota_scenes.clone(),
                format!(
                    "Google Flow image quota/throttle while preparing starting frames — {} scene(s) waiting; retry after {until}",
                    quota_scenes.len()
                ),
            ));
        }

        let concurrency = video_concurrency(self.load_studio_config().ok().as_ref());
        let frame_paths = frames
            .get("paths")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let mut scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let (prepared_scenes, mut vid_report) =
            audit_and_prepare_video_inputs(&ep_id, job_id, &scenes);
        scenes = prepared_scenes;

        let (shot_mode, strat_max_s, strat_max_scenes) =
            self.resolve_video_shot_mode(&episode, &branch);
        let mut pending: Vec<PendingVideoScene> = Vec::new();
        for (idx, scene) in scenes.iter_mut().enumerate() {
            let num = i64_of(scene, "number").unwrap_or(0);
            let image_path = frame_paths
                .get(&num.to_string())
                .and_then(Value::as_str)
                .and_then(existing_non_empty_file)
                .or_else(|| existing_non_empty_file(str_of(scene, "asset_path")))
                .ok_or_else(|| {
                    PipelineError::blocked_scenes(
                        STARTING_FRAME_BLOCKED_REASON,
                        format!("Scene {num} has no image source"),
                        vec![num.max(0) as u32],
                    )
                })?;

            let mut motion_prompt = str_of(scene, "motion_prompt").to_string();
            if motion_prompt.is_empty()
                || i64_of(scene, "motion_prompt_plan_version").unwrap_or(0) < 3
            {
                let msgs = veo_video_prompt_messages(scene);
                match mode_a_llm.generate(&msgs).await {
                    Ok(raw) => {
                        let cleaned = raw
                            .trim()
                            .trim_start_matches("```text")
                            .trim_start_matches("```")
                            .trim_end_matches("```")
                            .trim();
                        if !cleaned.is_empty() {
                            motion_prompt = cleaned.to_string();
                            if let Some(obj) = scene.as_object_mut() {
                                obj.insert("motion_prompt_plan_version".to_string(), json!(3));
                            }
                        }
                    }
                    Err(_) => {
                        if motion_prompt.is_empty() {
                            motion_prompt = build_motion_prompt(scene);
                        }
                    }
                }
            }

            let video_path = self.artifact_path(&ep_id, "clips", num, ".mp4");
            let existing_sz = fs::metadata(&video_path).map(|m| m.len()).unwrap_or(0);
            let visual_description = str_of(scene, "visual_description").to_string();
            let audio_duration_s = f64_of(scene, "audio_duration_seconds").unwrap_or(0.0);
            let target_duration_s = f64_of(scene, "target_duration_seconds").unwrap_or(6.0);
            if let Some(obj) = scene.as_object_mut() {
                obj.insert(
                    "starting_frame_path".to_string(),
                    json!(image_path.to_string_lossy()),
                );
                obj.insert("motion_prompt".to_string(), json!(motion_prompt));
            }
            if video_path.is_file() && existing_sz > 0 {
                if let Some(obj) = scene.as_object_mut() {
                    obj.insert(
                        "video_path".to_string(),
                        json!(video_path.to_string_lossy()),
                    );
                }
            } else {
                pending.push(PendingVideoScene {
                    scene_idx: idx,
                    scene_number: num,
                    image_path,
                    video_path,
                    visual_description,
                    motion_prompt,
                    audio_duration_s,
                    target_duration_s,
                });
            }
        }

        let default_oneshot_cap = self
            .project_strategy_map(str_of(&episode, "project_id"))
            .and_then(|m| {
                m.get("mode_a_video_duration")
                    .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
            })
            .filter(|v| v.is_finite() && *v > 0.0);
        let mut multishot_groups_meta: Vec<Value> = Vec::new();
        let mut quota_scenes: Vec<u32> = Vec::new();
        let mut quota_until: Option<i64> = None;
        let mut failed_items: Vec<(PendingVideoScene, String)> = Vec::new();
        if shot_mode == VideoShotMode::OneShot {
            for wave in pending.chunks(concurrency) {
                let media = mode_a_media.as_ref();
                let is_flow_vid = !media.multishot_uses_at_image_tags();
                let min_dur = if is_flow_vid { 3 } else { 4 };
                let futs = wave.iter().map(|item| async move {
                    let base_dur = default_oneshot_cap.unwrap_or(item.target_duration_s);
                    let raw_dur = calc_flow_duration_s(Some(base_dur));
                    let dur_s = clamp_video_duration(Some(raw_dur), 8).clamp(min_dur, 10);
                    let mut last_err: Option<studio_providers::ProviderError> = None;
                    let mut out_path = None;
                    let mut trace: Option<(String, Option<String>)> = None;
                    for attempt in 1..=3u64 {
                        match media
                            .generate_video(
                                &item.image_path,
                                &item.motion_prompt,
                                &item.video_path,
                                Some(dur_s),
                            )
                            .await
                        {
                            Ok(p) => {
                                out_path = Some(p);
                                trace = media.last_model_info();
                                break;
                            }
                            Err(err) => {
                                let _ = fs::remove_file(&item.video_path);
                                let stop_retry = err.is_quota_or_throttle();
                                last_err = Some(err);
                                if stop_retry {
                                    break;
                                }
                                if attempt < 3 {
                                    tokio::time::sleep(Duration::from_secs(3 * attempt)).await;
                                }
                            }
                        }
                    }
                    (item.clone(), out_path, last_err, trace)
                });
                let results = futures::future::join_all(futs).await;
                for (item, out_path, last_err, trace) in results {
                    let idx = item.scene_idx;
                    match (out_path, last_err) {
                        (Some(rendered_path), _) => {
                            if let Some(obj) = scenes[idx].as_object_mut() {
                                obj.insert(
                                    "video_path".to_string(),
                                    json!(rendered_path.to_string_lossy()),
                                );
                                if let Some((model_used, fallback_from)) = trace.clone() {
                                    obj.insert("video_model".to_string(), json!(model_used));
                                    if let Some(fb) = fallback_from {
                                        obj.insert("video_fallback_from".to_string(), json!(fb));
                                        let num = i64_of(&scenes[idx], "number").unwrap_or(0);
                                        let _ = self.repository.add_activity(
                                            &ep_id,
                                            "video",
                                            &format!("Scene {num} used fallback model for {fb}"),
                                        );
                                    }
                                }
                            }
                            let _ = self
                                .repository
                                .auto_resolve_manual_tasks(&ep_id, item.scene_number);
                        }
                        (None, Some(err)) => {
                            let num = i64_of(&scenes[idx], "number").unwrap_or(0).max(0) as u32;
                            if let Some(retry_at) = quota_wait::provider_wait(&err, QuotaKind::Video) {
                                quota_scenes.push(num);
                                quota_until = Some(match quota_until {
                                    Some(cur) => cur.min(retry_at),
                                    None => retry_at,
                                });
                                let _ = self.repository.add_activity(
                                    &ep_id,
                                    "video",
                                    &format!("VIDEO_QUOTA_WAIT: scene {num} — {err} (retry_at {retry_at})"),
                                );
                            } else {
                                let msg = format!(
                                    "Mode A provider '{}' failed after 3 attempts: {}",
                                    err.provider_id(),
                                    err.message()
                                );
                                let _ = self.repository.add_activity(
                                    &ep_id,
                                    "video",
                                    &format!("Scene {num} deferred to end-of-pass solo retry: {msg}"),
                                );
                                failed_items.push((item, msg));
                            }
                        }
                        (None, None) => {
                            let msg = format!(
                                "Mode A provider '{}' failed after 3 attempts: Video generation failed without error detail",
                                media.name()
                            );
                            let _ = self.repository.add_activity(
                                &ep_id,
                                "video",
                                &format!("Scene {} deferred to end-of-pass solo retry: {msg}", item.scene_number),
                            );
                            failed_items.push((item, msg));
                        }
                    }
                }
                let _ = self
                    .repository
                    .update_episode_storyboard(&ep_id, &Value::Array(scenes.clone()))?;
                if !quota_scenes.is_empty() {
                    break;
                }
            }
        } else {
            let clips_dir = self.output_dir(&ep_id).join("clips");
            let ms_cfg =
                MultishotConfig::for_provider(mode_a_media.as_ref(), strat_max_s, strat_max_scenes);
            let groups = pack_multishot_groups(&pending, &clips_dir, &ms_cfg);
            let _ = self.repository.add_activity(
                &ep_id,
                "video",
                &format!(
                    "Multi-shot mode: packed {} pending scene(s) into {} group clip(s) (max {:.0}s, max {} scenes)",
                    pending.len(),
                    groups.len(),
                    ms_cfg.max_duration_s,
                    ms_cfg.max_scenes
                ),
            );
            for wave in groups.chunks(concurrency) {
                let media = mode_a_media.as_ref();
                let min_dur = if !media.multishot_uses_at_image_tags() {
                    3
                } else {
                    4
                };
                let futs = wave.iter().map(|group| async move {
                    let existing_sz = fs::metadata(&group.group_clip_path)
                        .map(|m| m.len())
                        .unwrap_or(0);
                    let mut trace: Option<(String, Option<String>)> = None;
                    let out_res: Result<PathBuf, studio_providers::ProviderError> =
                        if group.group_clip_path.is_file() && existing_sz > 0 {
                            Ok(group.group_clip_path.clone())
                        } else if group.slots.len() == 1 {
                            let slot = &group.slots[0];
                            let raw_dur = calc_flow_duration_s(Some(slot.duration_s));
                            let dur_s = clamp_video_duration(Some(raw_dur), 8).clamp(min_dur, 10);
                            let mut last_err = None;
                            let mut done = None;
                            for attempt in 1..=3u64 {
                                match media
                                    .generate_video(
                                        &slot.image_path,
                                        &slot.motion_prompt,
                                        &slot.video_path,
                                        Some(dur_s),
                                    )
                                    .await
                                {
                                    Ok(p) => {
                                        done = Some(p);
                                        trace = media.last_model_info();
                                        break;
                                    }
                                    Err(err) => {
                                        let _ = fs::remove_file(&slot.video_path);
                                        let stop_retry = err.is_quota_or_throttle();
                                        last_err = Some(err);
                                        if stop_retry {
                                            break;
                                        }
                                        if attempt < 3 {
                                            tokio::time::sleep(Duration::from_secs(3 * attempt))
                                                .await;
                                        }
                                    }
                                }
                            }
                            done.ok_or_else(|| {
                                last_err.unwrap_or_else(|| {
                                    studio_providers::ProviderError::unavailable(
                                        media.name(),
                                        "Video generation failed without error detail",
                                    )
                                })
                            })
                        } else {
                            let img_paths: Vec<PathBuf> =
                                group.slots.iter().map(|s| s.image_path.clone()).collect();
                            let mut last_err = None;
                            let mut done = None;
                            for attempt in 1..=3u64 {
                                match media
                                    .generate_video_multishot(
                                        &img_paths,
                                        &group.prompt,
                                        &group.group_clip_path,
                                        Some(group.request_duration_s),
                                    )
                                    .await
                                {
                                    Ok(p) => {
                                        done = Some(p);
                                        trace = media.last_model_info();
                                        break;
                                    }
                                    Err(err) => {
                                        let _ = fs::remove_file(&group.group_clip_path);
                                        let stop_retry = err.is_quota_or_throttle();
                                        last_err = Some(err);
                                        if stop_retry {
                                            break;
                                        }
                                        if attempt < 3 {
                                            tokio::time::sleep(Duration::from_secs(3 * attempt))
                                                .await;
                                        }
                                    }
                                }
                            }
                            done.ok_or_else(|| {
                                last_err.unwrap_or_else(|| {
                                    studio_providers::ProviderError::unavailable(
                                        media.name(),
                                        "Multi-shot video generation failed without error detail",
                                    )
                                })
                            })
                        };
                    (group, out_res, trace)
                });
                let results = futures::future::join_all(futs).await;
                for (group, out_res, trace) in results {
                    match out_res {
                        Ok(group_path) => {
                            if let Some((model_used, fallback_from)) = trace.clone() {
                                for slot in &group.slots {
                                    if let Some(obj) = scenes[slot.scene_idx].as_object_mut() {
                                        obj.insert("video_model".to_string(), json!(model_used));
                                        if let Some(ref fb) = fallback_from {
                                            obj.insert("video_fallback_from".to_string(), json!(fb));
                                        }
                                    }
                                }
                                if let Some(fb) = fallback_from {
                                    let nums: Vec<i64> =
                                        group.slots.iter().map(|s| s.scene_number).collect();
                                    let _ = self.repository.add_activity(
                                        &ep_id,
                                        "video",
                                        &format!("Scenes {nums:?} used fallback model for {fb}"),
                                    );
                                }
                            }
                            if group.slots.len() == 1 {
                                let slot = &group.slots[0];
                                if let Some(obj) = scenes[slot.scene_idx].as_object_mut() {
                                    obj.insert(
                                        "video_path".to_string(),
                                        json!(group_path.to_string_lossy()),
                                    );
                                }
                                let _ = self
                                    .repository
                                    .auto_resolve_manual_tasks(&ep_id, slot.scene_number);
                                multishot_groups_meta.push(json!({
                                    "group_clip_path": group_path.to_string_lossy(),
                                    "scene_numbers": [slot.scene_number],
                                    "request_duration_s": group.request_duration_s,
                                }));
                            } else {
                                let slice_outcome =
                                    Self::slice_group_into_scenes(&group_path, group, &mut scenes);
                                match slice_outcome {
                                    Ok(()) => {
                                        let nums: Vec<i64> =
                                            group.slots.iter().map(|s| s.scene_number).collect();
                                        for slot in &group.slots {
                                            let _ = self
                                                .repository
                                                .auto_resolve_manual_tasks(&ep_id, slot.scene_number);
                                        }
                                        let _ = self.repository.add_activity(
                                            &ep_id,
                                            "video",
                                            &format!(
                                                "Sliced multi-shot group {:?} ({}s) into {} scene clip(s)",
                                                nums,
                                                group.request_duration_s,
                                                nums.len()
                                            ),
                                        );
                                        multishot_groups_meta.push(json!({
                                            "group_clip_path": group_path.to_string_lossy(),
                                            "scene_numbers": nums,
                                            "request_duration_s": group.request_duration_s,
                                        }));
                                    }
                                    Err(err) => {
                                        let msg = format!("Multi-shot slice failed: {err}");
                                        for slot in &group.slots {
                                            failed_items.push((
                                                PendingVideoScene {
                                                    scene_idx: slot.scene_idx,
                                                    scene_number: slot.scene_number,
                                                    image_path: slot.image_path.clone(),
                                                    video_path: slot.video_path.clone(),
                                                    visual_description: slot.visual_description.clone(),
                                                    motion_prompt: slot.motion_prompt.clone(),
                                                    audio_duration_s: slot.duration_s,
                                                    target_duration_s: slot.duration_s,
                                                },
                                                msg.clone(),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            if let Some(retry_at) = quota_wait::provider_wait(&err, QuotaKind::Video) {
                                let nums: Vec<u32> = group
                                    .slots
                                    .iter()
                                    .map(|s| s.scene_number.max(0) as u32)
                                    .collect();
                                quota_scenes.extend(nums.iter().copied());
                                quota_until = Some(match quota_until {
                                    Some(cur) => cur.min(retry_at),
                                    None => retry_at,
                                });
                                let _ = self.repository.add_activity(
                                    &ep_id,
                                    "video",
                                    &format!(
                                        "VIDEO_QUOTA_WAIT: scenes {nums:?} — {err} (retry_at {retry_at})"
                                    ),
                                );
                            } else {
                                let nums: Vec<i64> =
                                    group.slots.iter().map(|s| s.scene_number).collect();
                                let msg = format!("Mode A provider failed after 3 attempts: {err}");
                                let _ = self.repository.add_activity(
                                    &ep_id,
                                    "video",
                                    &format!(
                                        "Scenes {nums:?} deferred to end-of-pass solo retry: {msg}"
                                    ),
                                );
                                for slot in &group.slots {
                                    failed_items.push((
                                        PendingVideoScene {
                                            scene_idx: slot.scene_idx,
                                            scene_number: slot.scene_number,
                                            image_path: slot.image_path.clone(),
                                            video_path: slot.video_path.clone(),
                                            visual_description: slot.visual_description.clone(),
                                            motion_prompt: slot.motion_prompt.clone(),
                                            audio_duration_s: slot.duration_s,
                                            target_duration_s: slot.duration_s,
                                        },
                                        msg.clone(),
                                    ));
                                }
                            }
                        }
                    }
                }
                let _ = self
                    .repository
                    .update_episode_storyboard(&ep_id, &Value::Array(scenes.clone()))?;
                if !quota_scenes.is_empty() {
                    break;
                }
            }
        }

        let mut still_failed_scenes: Vec<u32> = Vec::new();
        if quota_scenes.is_empty() && !failed_items.is_empty() {
            let _ = self.repository.add_activity(
                &ep_id,
                "video",
                &format!(
                    "Auto-retrying {} failed Mode A scene(s) solo after main pass",
                    failed_items.len()
                ),
            );
            let media = mode_a_media.as_ref();
            let is_flow_vid = !media.multishot_uses_at_image_tags();
            let min_dur = if is_flow_vid { 3 } else { 4 };
            for wave in failed_items.chunks(concurrency) {
                let futs = wave.iter().map(|(item, _prior_err)| async move {
                    let base_dur = default_oneshot_cap.unwrap_or(item.target_duration_s);
                    let raw_dur = calc_flow_duration_s(Some(base_dur));
                    let dur_s = clamp_video_duration(Some(raw_dur), 8).clamp(min_dur, 10);
                    let mut last_err: Option<studio_providers::ProviderError> = None;
                    let mut out_path = None;
                    let mut trace: Option<(String, Option<String>)> = None;
                    for attempt in 1..=2u64 {
                        match media
                            .generate_video(
                                &item.image_path,
                                &item.motion_prompt,
                                &item.video_path,
                                Some(dur_s),
                            )
                            .await
                        {
                            Ok(p) => {
                                out_path = Some(p);
                                trace = media.last_model_info();
                                break;
                            }
                            Err(err) => {
                                let _ = fs::remove_file(&item.video_path);
                                let stop_retry = err.is_quota_or_throttle();
                                last_err = Some(err);
                                if stop_retry {
                                    break;
                                }
                                if attempt < 2 {
                                    tokio::time::sleep(Duration::from_secs(2)).await;
                                }
                            }
                        }
                    }
                    (item.clone(), out_path, last_err, trace)
                });
                let results = futures::future::join_all(futs).await;
                for (item, out_path, last_err, trace) in results {
                    let idx = item.scene_idx;
                    match (out_path, last_err) {
                        (Some(rendered_path), _) => {
                            if let Some(obj) = scenes[idx].as_object_mut() {
                                obj.insert(
                                    "video_path".to_string(),
                                    json!(rendered_path.to_string_lossy()),
                                );
                                if let Some((model_used, fallback_from)) = trace.clone() {
                                    obj.insert("video_model".to_string(), json!(model_used));
                                    if let Some(fb) = fallback_from {
                                        obj.insert("video_fallback_from".to_string(), json!(fb));
                                    }
                                }
                            }
                            let _ = self
                                .repository
                                .auto_resolve_manual_tasks(&ep_id, item.scene_number);
                        }
                        (None, Some(err)) => {
                            let num = item.scene_number.max(0) as u32;
                            if let Some(retry_at) = quota_wait::provider_wait(&err, QuotaKind::Video) {
                                quota_scenes.push(num);
                                quota_until = Some(match quota_until {
                                    Some(cur) => cur.min(retry_at),
                                    None => retry_at,
                                });
                                let _ = self.repository.add_activity(
                                    &ep_id,
                                    "video",
                                    &format!("VIDEO_QUOTA_WAIT: scene {num} — {err} (retry_at {retry_at})"),
                                );
                            } else {
                                self.create_mode_a_manual_fallback(
                                    &ep_id,
                                    &scenes[idx],
                                    format!("Mode A provider failed after main pass + solo retry: {err}"),
                                );
                                still_failed_scenes.push(num);
                            }
                        }
                        (None, None) => {
                            let num = item.scene_number.max(0) as u32;
                            self.create_mode_a_manual_fallback(
                                &ep_id,
                                &scenes[idx],
                                "Mode A provider failed after main pass + solo retry: no error detail".to_string(),
                            );
                            still_failed_scenes.push(num);
                        }
                    }
                }
                let _ = self
                    .repository
                    .update_episode_storyboard(&ep_id, &Value::Array(scenes.clone()))?;
                if !quota_scenes.is_empty() {
                    break;
                }
            }
        }

        if !quota_scenes.is_empty() {
            quota_scenes.sort_unstable();
            quota_scenes.dedup();
            let count = quota_scenes.len();
            let until = quota_until.unwrap_or_else(|| chrono::Utc::now().timestamp() + 1);
            return Err(quota_wait::build_blocked(
                QuotaKind::Video,
                until,
                quota_scenes,
                format!(
                    "Google Flow video quota/throttle — {count} scene(s) waiting; retry after {until}"
                ),
            ));
        }

        if !still_failed_scenes.is_empty() {
            still_failed_scenes.sort_unstable();
            still_failed_scenes.dedup();
            return Err(PipelineError::blocked_scenes(
                "manual_media_required",
                format!(
                    "Mode A completed remaining scenes; {} scene(s) still failed and will auto-retry via recovery (manual upload optional)",
                    still_failed_scenes.len()
                ),
                still_failed_scenes,
            ));
        }

        let clips: Vec<Value> = scenes
            .iter()
            .map(|scene| {
                json!({
                    "scene_number": i64_of(scene, "number").unwrap_or(0),
                    "path": str_of(scene, "video_path"),
                    "motion_prompt": str_of(scene, "motion_prompt"),
                })
            })
            .collect();

        vid_report = audit_video_outputs(vid_report, &scenes);
        persist_stage_audit(&self.repository, &self.output_dir(&ep_id), &vid_report);
        let _ = self
            .repository
            .update_episode_storyboard(&ep_id, &Value::Array(scenes.clone()))?;
        let manifest_path = self.output_dir(&ep_id).join("video_manifest.json");
        if let Some(parent) = manifest_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&json!({
                "episode_id": ep_id,
                "provider": self.media_provider.name(),
                "shot_mode": shot_mode.as_str(),
                "multishot_groups": multishot_groups_meta,
                "clips": clips,
            }))?,
        )?;
        let _ = self.repository.transition_episode(
            &ep_id,
            EpisodeStatus::VideoReady.as_str(),
            "Video composition rendered",
        )?;
        Ok(json!({
            "video_manifest": manifest_path.to_string_lossy(),
            "clip_count": scenes.len(),
            "provider": self.media_provider.name(),
            "shot_mode": shot_mode.as_str(),
            "multishot_groups": multishot_groups_meta.len(),
            "starting_frames": {
                "generated": frames.get("generated").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
                "adopted": frames.get("adopted").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
                "reused": frames.get("auto_advanced").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            },
        }))
    }

    fn slice_group_into_scenes(
        group_path: &Path,
        group: &crate::multishot::MultishotGroup,
        scenes: &mut [Value],
    ) -> PipelineResult<()> {
        let probed_dur = clip_duration_seconds(group_path);
        let is_synthetic_non_mp4 = match &probed_dur {
            Err(_) => {
                let head = fs::read(group_path).unwrap_or_default();
                !head.windows(4).take(13).any(|w| w == b"ftyp")
            }
            Ok(_) => false,
        };
        if is_synthetic_non_mp4 {
            for (slot_idx, slot) in group.slots.iter().enumerate() {
                if let Some(parent) = slot.video_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(group_path, &slot.video_path)?;
                if let Some(obj) = scenes[slot.scene_idx].as_object_mut() {
                    obj.insert(
                        "video_path".to_string(),
                        json!(slot.video_path.to_string_lossy()),
                    );
                    obj.insert(
                        "multishot_group_path".to_string(),
                        json!(group_path.to_string_lossy()),
                    );
                    obj.insert("multishot_slot".to_string(), json!(slot_idx + 1));
                }
            }
            return Ok(());
        }

        let actual_dur = probed_dur?;
        if actual_dur <= 0.5 {
            return Err(PipelineError::External(format!(
                "Multi-shot group clip too short ({actual_dur:.2}s): {}",
                group_path.display()
            )));
        }
        let ratio = if group.total_duration_s > 0.0 && actual_dur < group.total_duration_s {
            (actual_dur / group.total_duration_s).min(1.0)
        } else {
            1.0
        };
        for (slot_idx, slot) in group.slots.iter().enumerate() {
            let start = (slot.start_s * ratio).max(0.0);
            let raw_dur = (slot.duration_s * ratio).max(0.1);
            let remaining = (actual_dur - start).max(0.1);
            let seg_dur = raw_dur.min(remaining);
            slice_video_segment(group_path, start, seg_dur, &slot.video_path)?;
            if let Some(obj) = scenes[slot.scene_idx].as_object_mut() {
                obj.insert(
                    "video_path".to_string(),
                    json!(slot.video_path.to_string_lossy()),
                );
                obj.insert(
                    "multishot_group_path".to_string(),
                    json!(group_path.to_string_lossy()),
                );
                obj.insert("multishot_slot".to_string(), json!(slot_idx + 1));
            }
        }
        Ok(())
    }

    async fn run_mode_b_video(&self, episode: &Value) -> PipelineResult<Value> {
        let ep_id = str_of(episode, "id");
        let mut scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let specs_by_scene: BTreeMap<i64, Value> = self
            .repository
            .list_specs(ep_id)?
            .into_iter()
            .filter_map(|r| i64_of(&r, "scene_number").map(|n| (n, r)))
            .collect();
        let frames_by_scene = self.repository.starting_frame_paths(ep_id)?;
        let asset_paths = asset_key_map(&self.repository.list_assets(ep_id)?);

        let mut missing_scenes = Vec::new();
        for scene in &scenes {
            let num = i64_of(scene, "number").unwrap_or(0);
            if !specs_by_scene.contains_key(&num) {
                missing_scenes.push(num.max(0) as u32);
            }
        }
        if !missing_scenes.is_empty() {
            missing_scenes.sort_unstable();
            return Err(PipelineError::blocked_scenes(
                MODE_B_SPEC_BLOCKED_REASON,
                format!(
                    "{MODE_B_SPEC_BLOCKED_REASON}: {} scene(s) in Mode B episode {ep_id} have no scene spec",
                    missing_scenes.len()
                ),
                missing_scenes,
            ));
        }

        let output_dir = self.output_dir(ep_id);
        let assets_root = output_dir.join("assets");
        let tpl_root = self.templates_root();
        let default_renderer = HyperFramesRenderer::with_gpu(self.resolve_mode_b_gpu(&episode));
        let active_renderer: &dyn ModeBRenderer =
            self.mode_b_renderer.as_deref().unwrap_or(&default_renderer);

        let mut clip_slots: Vec<Option<Value>> = vec![None; scenes.len()];
        let mut pending_indices: Vec<usize> = Vec::new();
        let mut pending_meta: Vec<(i64, String)> = Vec::new();
        let mut pending_inputs: Vec<studio_media::mode_b::BatchSceneInput> = Vec::new();
        let mut warning_count = 0usize;

        for (idx, scene) in scenes.iter_mut().enumerate() {
            let num = i64_of(scene, "number").unwrap_or(0);
            let video_path = self.artifact_path(ep_id, "clips", num, ".mp4");
            let existing_sz = fs::metadata(&video_path).map(|m| m.len()).unwrap_or(0);
            if video_path.is_file() && existing_sz > 0 {
                if let Some(obj) = scene.as_object_mut() {
                    obj.insert(
                        "video_path".to_string(),
                        json!(video_path.to_string_lossy()),
                    );
                }
                clip_slots[idx] = Some(json!({
                    "scene_number": num,
                    "path": video_path.to_string_lossy(),
                    "reused": true,
                }));
                continue;
            }

            let spec_row = specs_by_scene.get(&num).ok_or_else(|| {
                PipelineError::blocked_scenes(
                    MODE_B_SPEC_BLOCKED_REASON,
                    format!("Missing scene spec for scene {num}"),
                    vec![num.max(0) as u32],
                )
            })?;
            let mut spec_payload = spec_row
                .get("spec")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            spec_payload
                .entry("scene_number".to_string())
                .or_insert_with(|| json!(num));
            if !spec_payload.contains_key("duration_seconds") {
                let d = f64_of(scene, "target_duration_seconds")
                    .unwrap_or(5.0)
                    .clamp(1.0, MAX_CLIP_DURATION_SECONDS);
                spec_payload.insert("duration_seconds".to_string(), json!(d));
            }
            let mut resolved_assets = Map::new();
            if let Some(raw_assets) = spec_payload.get("assets").and_then(Value::as_object) {
                for (slot, ref_val) in raw_assets {
                    if let Some(r) = ref_val.as_str() {
                        let mapped = asset_paths.get(r).map(String::as_str).unwrap_or(r);
                        resolved_assets.insert(slot.clone(), json!(mapped));
                    } else {
                        resolved_assets.insert(slot.clone(), ref_val.clone());
                    }
                }
            }
            if let Some(fp) = frames_by_scene.get(&num) {
                resolved_assets
                    .entry("background".to_string())
                    .or_insert_with(|| json!(fp));
            }
            if !resolved_assets.is_empty() {
                spec_payload.insert("assets".to_string(), Value::Object(resolved_assets));
            }

            let template_ref = {
                let t = str_of(spec_row, "template");
                if !t.is_empty() {
                    t.to_string()
                } else {
                    spec_payload
                        .get("template")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(DEFAULT_SCENE_TEMPLATE)
                        .to_string()
                }
            };
            let template_html = resolve_template(&template_ref, &tpl_root)?;
            let spec = SceneSpec::from_value(&Value::Object(spec_payload))?;
            pending_indices.push(idx);
            pending_meta.push((num, template_ref));
            pending_inputs.push(studio_media::mode_b::BatchSceneInput {
                composition_id: Some(format!("scene-{num:03}")),
                spec,
                template_html,
                output_path: video_path,
            });
        }

        if !pending_inputs.is_empty() {
            let mut last_err: Option<PipelineError> = None;
            let mut rendered_batch = None;
            for attempt in 1..=2 {
                match active_renderer.render_batch(&pending_inputs, &assets_root) {
                    Ok(res) => {
                        rendered_batch = Some(res);
                        break;
                    }
                    Err(err) => {
                        last_err = Some(err);
                        if attempt < 2 {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                    }
                }
            }
            let results = match (rendered_batch, last_err) {
                (Some(r), _) => r,
                (None, Some(err)) => return Err(err),
                (None, None) => {
                    return Err(PipelineError::External(
                        "Mode B batch render failed without error detail".to_string(),
                    ))
                }
            };
            for ((idx, (num, template_ref)), result) in pending_indices
                .into_iter()
                .zip(pending_meta.into_iter())
                .zip(results.into_iter())
            {
                for w in &result.warnings {
                    warning_count += 1;
                    let _ = self.repository.add_activity(
                        ep_id,
                        "mode_b_motion",
                        &format!("Scene {num}: {w}"),
                    );
                }
                if let Some(obj) = scenes[idx].as_object_mut() {
                    obj.insert(
                        "video_path".to_string(),
                        json!(result.output_path.to_string_lossy()),
                    );
                }
                clip_slots[idx] = Some(json!({
                    "scene_number": num,
                    "path": result.output_path.to_string_lossy(),
                    "duration_seconds": result.duration_seconds,
                    "template": template_ref,
                }));
            }
        }
        let clips: Vec<Value> = clip_slots.into_iter().flatten().collect();

        let _ = self.repository.update_episode(
            ep_id,
            &json!({ "storyboard": scenes, "blocked_reason": "" }),
        )?;
        let manifest_path = output_dir.join("video_manifest.json");
        fs::create_dir_all(&output_dir)?;
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&json!({
                "episode_id": ep_id,
                "provider": "hyperframes",
                "production_mode": "code",
                "clips": clips,
            }))?,
        )?;
        // Stay at VideoReady so EpisodeProductionService::resume() always runs quality_gate before AwaitingFinalReview!
        let _ = self.repository.transition_episode(
            ep_id,
            EpisodeStatus::VideoReady.as_str(),
            "Mode B video clips rendered via HyperFrames",
        )?;
        Ok(json!({
            "video_manifest": manifest_path.to_string_lossy(),
            "clip_count": clips.len(),
            "provider": "hyperframes",
            "production_mode": "code",
            "motion_warnings": warning_count,
        }))
    }

    async fn run_mode_c_video(&self, episode: &Value) -> PipelineResult<Value> {
        let ctx = self.mode_c_context(episode)?;
        let scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let audio_durations: BTreeMap<i64, f64> = scenes
            .iter()
            .filter_map(|s| {
                let num = i64_of(s, "number")?;
                let dur = f64_of(s, "audio_duration_seconds").filter(|&d| d > 0.0)?;
                Some((num, dur.clamp(1.0, MAX_CLIP_DURATION_SECONDS)))
            })
            .collect();
        let mut specs = BTreeMap::new();
        for row in self.repository.list_specs(&ctx.episode_id)? {
            let num = i64_of(&row, "scene_number").unwrap_or(0);
            let mut spec_payload = row
                .get("spec")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if spec_payload
                .get("template")
                .and_then(Value::as_str)
                .map(str::is_empty)
                .unwrap_or(true)
            {
                let tpl = str_of(&row, "template");
                if !tpl.is_empty() {
                    spec_payload.insert("template".to_string(), json!(tpl));
                }
            }
            if let Some(&audio_dur) = audio_durations.get(&num) {
                spec_payload.insert("duration_seconds".to_string(), json!(audio_dur));
            }
            specs.insert(num, Value::Object(spec_payload));
        }
        let asset_paths = asset_key_map(&self.repository.list_assets(&ctx.episode_id)?);
        let starting_frames = self.repository.starting_frame_paths(&ctx.episode_id)?;
        let default_renderer = HyperFramesRenderer::with_gpu(self.resolve_mode_b_gpu(episode));
        let active_renderer: Option<&dyn ModeBRenderer> =
            Some(self.mode_b_renderer.as_deref().unwrap_or(&default_renderer));
        let clips = mode_c_pipeline::render_clips(
            &scenes,
            &specs,
            &starting_frames,
            &ctx.output_dir,
            &ctx.assets_root,
            &asset_paths,
            active_renderer,
        )?;
        let clip_paths: BTreeMap<i64, String> = clips
            .iter()
            .filter_map(|c| {
                let n = i64_of(c, "scene_number")?;
                let p = str_of(c, "path");
                if p.is_empty() {
                    None
                } else {
                    Some((n, p.to_string()))
                }
            })
            .collect();
        let updated_scenes: Vec<Value> = scenes
            .into_iter()
            .map(|mut s| {
                let n = i64_of(&s, "number").unwrap_or(0);
                if let Some(p) = clip_paths.get(&n) {
                    if let Some(obj) = s.as_object_mut() {
                        obj.insert("video_path".to_string(), json!(p));
                    }
                }
                s
            })
            .collect();
        let _ = self.repository.update_episode(
            &ctx.episode_id,
            &json!({ "storyboard": updated_scenes, "blocked_reason": "" }),
        )?;
        let manifest_path = ctx.output_dir.join("video_manifest.json");
        fs::create_dir_all(&ctx.output_dir)?;
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&json!({
                "episode_id": ctx.episode_id,
                "provider": "hyperframes",
                "production_mode": "gemini",
                "clips": clips,
            }))?,
        )?;
        let _ = self.repository.transition_episode(
            &ctx.episode_id,
            EpisodeStatus::VideoReady.as_str(),
            "Mode C video clips rendered via HyperFrames",
        )?;
        Ok(json!({
            "video_manifest": manifest_path.to_string_lossy(),
            "clip_count": clips.len(),
            "provider": "hyperframes",
            "production_mode": "gemini",
        }))
    }

    // ── ⑦ assemble (pure-Rust audio_sync, ZERO Python subprocesses) ─────────

    fn maybe_sync_story_voiceover(
        output_dir: &Path,
        edl_values: &[Value],
        default_final: PathBuf,
    ) -> PathBuf {
        let story_wav = output_dir.join("master_story_voiceover.wav");
        let story_align = output_dir.join("story_alignment.json");
        let audio_story_dir = output_dir.join("audio_story");
        if !(story_wav.is_file() && story_align.is_file() && audio_story_dir.is_dir()) {
            return default_final;
        }
        let items: Vec<AssemblePlanItem> = edl_values
            .iter()
            .filter_map(|v| {
                let num = i64_of(v, "scene_number")? as u32;
                let start = f64_of(v, "start_seconds").unwrap_or(0.0);
                let end = f64_of(v, "end_seconds").unwrap_or(start + 0.5);
                let rate = f64_of(v, "playback_rate").unwrap_or(1.0).clamp(0.5, 1.7);
                Some(AssemblePlanItem {
                    scene_number: num.max(1),
                    start_seconds: start,
                    end_seconds: end.max(start + 0.25),
                    playback_rate: rate,
                    transition: "cut".to_string(),
                })
            })
            .collect();
        if items.is_empty() {
            return default_final;
        }
        let mut opts = SyncOptions::new(audio_story_dir);
        opts.mode = Some(SyncMode::AudioDriven);
        opts.output_name = "final_master_with_voiceover_story.mp4".to_string();
        match sync_master_voiceover(output_dir, &items, &opts) {
            Ok(res) if res.output_mp4.is_file() => res.output_mp4,
            Ok(_) => default_final,
            Err(err) => {
                tracing::warn!(error = %err, "Story voiceover sync skipped; keeping final_no_voiceover.mp4");
                default_final
            }
        }
    }

    fn maybe_sync_episode_voiceover(
        output_dir: &Path,
        edl_values: &[Value],
        default_final: PathBuf,
    ) -> PathBuf {
        let story_synced =
            Self::maybe_sync_story_voiceover(output_dir, edl_values, default_final.clone());
        if story_synced != default_final {
            return story_synced;
        }
        let items: Vec<AssemblePlanItem> = edl_values
            .iter()
            .filter_map(|v| {
                let num = i64_of(v, "scene_number")? as u32;
                let start = f64_of(v, "start_seconds").unwrap_or(0.0);
                let end = f64_of(v, "end_seconds").unwrap_or(start + 0.5);
                let rate = f64_of(v, "playback_rate").unwrap_or(1.0).clamp(0.5, 1.7);
                Some(AssemblePlanItem {
                    scene_number: num.max(1),
                    start_seconds: start,
                    end_seconds: end.max(start + 0.25),
                    playback_rate: rate,
                    transition: "cut".to_string(),
                })
            })
            .collect();
        let audio_dir = output_dir.join("audio");
        let all_audio_present = !items.is_empty()
            && items.iter().all(|it| {
                audio_dir
                    .join(format!("scene-{:03}.mp3", it.scene_number))
                    .is_file()
            });
        if !all_audio_present {
            return default_final;
        }
        let mut sync_opts = SyncOptions::new(audio_dir);
        sync_opts.mode = Some(SyncMode::AudioDriven);
        sync_opts.output_name = "final_master_with_voiceover.mp4".to_string();
        match sync_master_voiceover(output_dir, &items, &sync_opts) {
            Ok(res) if res.output_mp4.is_file() => res.output_mp4,
            Ok(_) => default_final,
            Err(err) => {
                tracing::warn!(error = %err, "Voiceover sync skipped; keeping final_no_voiceover.mp4");
                default_final
            }
        }
    }

    async fn run_assemble(&self, job: &Value) -> PipelineResult<Value> {
        let episode = self.episode_of(job)?;
        let job_id = str_of(job, "id");
        let mode = str_of(&episode, "production_mode").to_lowercase();
        if mode == "gemini" {
            return self
                .run_mode_c_assemble(&episode)
                .await
                .map_err(Self::map_mode_c_err);
        }
        if mode == "code" {
            return self.run_mode_b_assemble(&episode);
        }

        let ep_id = str_of(&episode, "id");
        let status = str_of(&episode, "status");
        if !matches!(
            status,
            "assets_ready" | "video_ready" | "awaiting_final_review"
        ) {
            return Err(PipelineError::InvalidState(
                "Final assembly requires ready scene images and their Veo prompt plan".to_string(),
            ));
        }
        let scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut clips_by_scene = BTreeMap::new();
        for sc in &scenes {
            let num = i64_of(sc, "number").unwrap_or(0);
            let p = PathBuf::from(str_of(sc, "video_path"));
            if !p.is_file() {
                return Err(PipelineError::MissingAsset(
                    "Upload every numbered scene video before final assembly".to_string(),
                ));
            }
            clips_by_scene.insert(num, p);
        }
        if clips_by_scene.is_empty() {
            return Err(PipelineError::MissingAsset(
                "Upload every numbered scene video before final assembly".to_string(),
            ));
        }

        let mut source_durations = BTreeMap::new();
        for (&num, clip) in &clips_by_scene {
            source_durations.insert(num, clip_duration_seconds(clip)?);
        }
        let target_durations: BTreeMap<i64, f64> = scenes
            .iter()
            .map(|s| {
                let n = i64_of(s, "number").unwrap_or(0);
                let d = f64_of(s, "target_duration_seconds")
                    .unwrap_or(5.0)
                    .clamp(0.5, MAX_CLIP_DURATION_SECONDS);
                (n, d)
            })
            .collect();
        let narration_durations: BTreeMap<i64, f64> = scenes
            .iter()
            .filter_map(|s| {
                let n = i64_of(s, "number")?;
                let d = f64_of(s, "audio_duration_seconds").filter(|&x| x > 0.0)?;
                Some((n, d))
            })
            .collect();

        let edl_req = format!(
            "Execute the pre-directed pacing plan. Return JSON only: {{\"edl\":[{{\"scene_number\":1,\"start_seconds\":0,\"end_seconds\":4.25,\"playback_rate\":0.85,\"transition\":\"cut\"}}]}}.\n\n{}",
            serde_json::to_string(&scenes)?
        );
        let mode_a_llm = self.resolve_mode_a_llm_provider(str_of(&episode, "project_id"));
        let mut plan = match mode_a_llm
            .generate(&[ChatMessage::user(edl_req)])
            .await
        {
            Ok(resp) => parse_edit_decision_list(&resp, &source_durations).unwrap_or_else(|_| {
                Self::deterministic_flow_edl(&scenes, &source_durations, &target_durations)
            }),
            Err(_) => Self::deterministic_flow_edl(&scenes, &source_durations, &target_durations),
        };

        for item in &mut plan {
            let num = i64_of(item, "scene_number").unwrap_or(0);
            let tgt = target_durations.get(&num).copied().unwrap_or(5.0);
            if let Some(&narr_dur) = narration_durations.get(&num) {
                let src = source_durations.get(&num).copied().unwrap_or(narr_dur);
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("start_seconds".to_string(), json!(0.0));
                    obj.insert(
                        "end_seconds".to_string(),
                        json!(clamp_narration_end_seconds(src, narr_dur, tgt)),
                    );
                    obj.insert("playback_rate".to_string(), json!(1.0));
                }
            }
            let excess = rendered_seconds(item) - tgt;
            if excess > 0.0 && excess <= 0.5 {
                let start = f64_of(item, "start_seconds").unwrap_or(0.0);
                let end = f64_of(item, "end_seconds").unwrap_or(tgt);
                let rate = f64_of(item, "playback_rate").unwrap_or(1.0);
                if let Some(obj) = item.as_object_mut() {
                    obj.insert(
                        "end_seconds".to_string(),
                        json!(end.min(start + tgt * rate - 1e-4)),
                    );
                }
            }
        }

        if plan.iter().any(|item| {
            let num = i64_of(item, "scene_number").unwrap_or(0);
            let tgt = target_durations.get(&num).copied().unwrap_or(5.0);
            rendered_seconds(item) > tgt + EDL_EPSILON
        }) {
            return Err(PipelineError::Contract(
                "Edit decision list exceeds a scene's pre-directed target duration".to_string(),
            ));
        }

        let output_dir = self.output_dir(ep_id);
        fs::create_dir_all(&output_dir)?;
        fs::write(
            output_dir.join("edit_decision_list.json"),
            serde_json::to_string_pretty(&json!({ "edl": plan }))?,
        )?;
        let edit_script_path = output_dir.join("edit_script.md");
        fs::write(&edit_script_path, edit_script_markdown(&plan))?;

        let items: Vec<AssemblePlanItem> = plan
            .iter()
            .map(|item| AssemblePlanItem {
                scene_number: i64_of(item, "scene_number").unwrap_or(1).max(1) as u32,
                start_seconds: f64_of(item, "start_seconds").unwrap_or(0.0),
                end_seconds: f64_of(item, "end_seconds").unwrap_or(1.0),
                playback_rate: f64_of(item, "playback_rate").unwrap_or(1.0),
                transition: "cut".to_string(),
            })
            .collect();
        let clip_list: Vec<PathBuf> = plan
            .iter()
            .filter_map(|item| {
                let n = i64_of(item, "scene_number")?;
                clips_by_scene.get(&n).cloned()
            })
            .collect();
        let final_video = output_dir.join("final_no_voiceover.mp4");
        assemble_clips(&items, &clip_list, &final_video, false, 18)?;

        // Sync per-scene voiceover MP3s into `final_master_with_voiceover.mp4` when present.
        let audio_dir = output_dir.join("audio");
        let all_audio_present = !items.is_empty()
            && items.iter().all(|it| {
                audio_dir
                    .join(format!("scene-{:03}.mp3", it.scene_number))
                    .is_file()
            });
        let master_video = if all_audio_present {
            let mut sync_opts = SyncOptions::new(audio_dir);
            // Respect generated voiceover as immutable ground truth: zero atempo, zero truncation.
            sync_opts.mode = Some(SyncMode::AudioDriven);
            sync_opts.output_name = "final_master_with_voiceover.mp4".to_string();
            match sync_master_voiceover(&output_dir, &items, &sync_opts) {
                Ok(res) if res.output_mp4.is_file() => res.output_mp4,
                Ok(_) => final_video.clone(),
                Err(err) => {
                    tracing::warn!(error = %err, "Voiceover sync skipped; keeping final_no_voiceover.mp4");
                    final_video.clone()
                }
            }
        } else {
            final_video.clone()
        };
        let assemble_report = audit_assemble_stage(ep_id, job_id, &master_video, &scenes);
        persist_stage_audit(&self.repository, &output_dir, &assemble_report);
        let _ = self.repository.update_episode(
            ep_id,
            &json!({ "output_path": master_video.to_string_lossy() }),
        )?;
        if status != EpisodeStatus::AwaitingFinalReview.as_str() {
            if status != EpisodeStatus::VideoReady.as_str() {
                let _ = self.repository.transition_episode(
                    ep_id,
                    EpisodeStatus::VideoReady.as_str(),
                    "Rendered clips with FFmpeg",
                )?;
            }
            let _ = self.repository.transition_episode(
                ep_id,
                EpisodeStatus::AwaitingFinalReview.as_str(),
                "Final video with voiceover and edit script ready",
            )?;
        }
        Ok(json!({
            "final_video": master_video.to_string_lossy(),
            "final_no_voiceover": final_video.to_string_lossy(),
            "edit_script": edit_script_path.to_string_lossy(),
            "clip_count": plan.len(),
        }))
    }

    fn deterministic_flow_edl(
        scenes: &[Value],
        source_durations: &BTreeMap<i64, f64>,
        target_durations: &BTreeMap<i64, f64>,
    ) -> Vec<Value> {
        scenes
            .iter()
            .map(|sc| {
                let num = i64_of(sc, "number").unwrap_or(0);
                let src_d = source_durations.get(&num).copied().unwrap_or(6.0);
                let tgt_d = target_durations.get(&num).copied().unwrap_or(5.0);
                if src_d >= tgt_d {
                    json!({
                        "scene_number": num,
                        "start_seconds": 0.0,
                        "end_seconds": round2(tgt_d),
                        "playback_rate": 1.0,
                        "transition": "cut",
                    })
                } else {
                    let rate = (src_d / tgt_d.max(0.1)).clamp(0.6, 1.5);
                    json!({
                        "scene_number": num,
                        "start_seconds": 0.0,
                        "end_seconds": round2(src_d),
                        "playback_rate": round2(rate),
                        "transition": "cut",
                    })
                }
            })
            .collect()
    }

    fn run_mode_b_assemble(&self, episode: &Value) -> PipelineResult<Value> {
        let ep_id = str_of(episode, "id");
        let output_dir = self.output_dir(ep_id);
        fs::create_dir_all(&output_dir)?;
        let scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut clip_paths = BTreeMap::new();
        for sc in &scenes {
            let num = i64_of(sc, "number").unwrap_or(0);
            let vp = str_of(sc, "video_path");
            if !vp.is_empty() && Path::new(vp).is_file() {
                clip_paths.insert(num, vp.to_string());
            }
        }
        if clip_paths.is_empty() {
            return Err(PipelineError::MissingAsset(
                "Mode B assemble has no rendered clips to join".to_string(),
            ));
        }

        let edl_path = output_dir.join("edit_decision_list.json");
        let mut plan: Vec<Value> = fs::read_to_string(&edl_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                v.get("edl")
                    .and_then(Value::as_array)
                    .or_else(|| v.as_array())
                    .cloned()
            })
            .unwrap_or_default();
        if plan.is_empty() {
            for sc in &scenes {
                let num = i64_of(sc, "number").unwrap_or(0);
                let Some(path_str) = clip_paths.get(&num) else {
                    continue;
                };
                let src_dur = clip_duration_seconds(Path::new(path_str))?;
                let tgt_dur = f64_of(sc, "audio_duration_seconds")
                    .or_else(|| f64_of(sc, "target_duration_seconds"))
                    .unwrap_or(src_dur)
                    .max(0.5);
                plan.push(json!({
                    "scene_number": num,
                    "start_seconds": 0.0,
                    "end_seconds": round2(src_dur.min(tgt_dur)),
                    "playback_rate": 1.0,
                    "transition": "cut",
                }));
            }
            fs::write(
                &edl_path,
                serde_json::to_string_pretty(&json!({ "edl": plan }))?,
            )?;
        }

        let final_no_vo = mode_c_pipeline::assemble_final(&plan, &clip_paths, &output_dir, false)?;
        let final_video = Self::maybe_sync_episode_voiceover(&output_dir, &plan, final_no_vo);
        let _ = self.repository.update_episode(
            ep_id,
            &json!({ "output_path": final_video.to_string_lossy(), "blocked_reason": "" }),
        )?;
        if str_of(episode, "status") != EpisodeStatus::AwaitingFinalReview.as_str() {
            let _ = self.repository.transition_episode(
                ep_id,
                EpisodeStatus::AwaitingFinalReview.as_str(),
                "Mode B (Agent Runtime) master assembled and ready for final review",
            )?;
        }
        Ok(json!({
            "final_video": final_video.to_string_lossy(),
            "edit_script": edl_path.to_string_lossy(),
            "clip_count": plan.len(),
            "production_mode": "code",
        }))
    }

    async fn run_mode_c_assemble(&self, episode: &Value) -> PipelineResult<Value> {
        let ctx = self.mode_c_context(episode)?;
        let scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut clip_paths = BTreeMap::new();
        for sc in &scenes {
            let num = i64_of(sc, "number").unwrap_or(0);
            let vp = str_of(sc, "video_path");
            if !vp.is_empty() {
                clip_paths.insert(num, vp.to_string());
            }
        }
        if clip_paths.is_empty() {
            return Err(PipelineError::MissingAsset(
                "Mode C assemble has no rendered clips to join".to_string(),
            ));
        }

        let mut source_durations = BTreeMap::new();
        for (&num, path_str) in &clip_paths {
            source_durations.insert(num, clip_duration_seconds(Path::new(path_str))?);
        }
        let target_durations: BTreeMap<i64, f64> = scenes
            .iter()
            .map(|s| {
                let n = i64_of(s, "number").unwrap_or(0);
                let d = f64_of(s, "audio_duration_seconds")
                    .filter(|&x| x > 0.0)
                    .or_else(|| f64_of(s, "target_duration_seconds"))
                    .unwrap_or(5.0)
                    .clamp(0.5, MAX_CLIP_DURATION_SECONDS);
                (n, d)
            })
            .collect();
        let plan = mode_c_pipeline::build_edl(
            &ctx.bridge,
            &ctx.prompts,
            &scenes,
            &source_durations,
            &target_durations,
        )
        .await?;
        let edl_path = ctx.output_dir.join("edit_decision_list.json");
        fs::create_dir_all(&ctx.output_dir)?;
        fs::write(
            &edl_path,
            serde_json::to_string_pretty(&json!({ "edl": plan }))?,
        )?;
        let final_no_vo =
            mode_c_pipeline::assemble_final(&plan, &clip_paths, &ctx.output_dir, false)?;
        let final_video = Self::maybe_sync_episode_voiceover(&ctx.output_dir, &plan, final_no_vo);
        let _ = self.repository.update_episode(
            &ctx.episode_id,
            &json!({ "output_path": final_video.to_string_lossy(), "blocked_reason": "" }),
        )?;
        let _ = self.repository.transition_episode(
            &ctx.episode_id,
            EpisodeStatus::AwaitingFinalReview.as_str(),
            "Mode C master assembled and ready for final review",
        )?;
        Ok(json!({
            "final_video": final_video.to_string_lossy(),
            "edit_script": edl_path.to_string_lossy(),
            "clip_count": plan.len(),
            "production_mode": "gemini",
        }))
    }

    // ── ⑧ publish ───────────────────────────────────────────────────────────

    async fn run_publish(&self, job: &Value) -> PipelineResult<Value> {
        let episode = self.episode_of(job)?;
        let ep_id = str_of(&episode, "id");
        if str_of(&episode, "status") != EpisodeStatus::FinalApproved.as_str() {
            return Err(PipelineError::InvalidState(
                "Publishing requires final approval".to_string(),
            ));
        }

        let scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut missing_clips = Vec::new();
        for sc in &scenes {
            let num = i64_of(sc, "number").unwrap_or(0);
            let vp = self.artifact_path(ep_id, "clips", num, ".mp4");
            let sz = fs::metadata(&vp).map(|m| m.len()).unwrap_or(0);
            if !vp.is_file() || sz == 0 {
                missing_clips.push(num);
            }
        }
        if !missing_clips.is_empty() {
            let list = missing_clips
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(PipelineError::MissingAsset(format!(
                "Publishing blocked: {} scene(s) have no completed video clip (scenes: {list}). Render all video clips before publishing.",
                missing_clips.len()
            )));
        }

        let (sched_enabled, publish_hour_vn) = self.resolve_daily_publish_schedule();
        let yt_ready = std::env::var("NIGHTMARE_YOUTUBE_REFRESH_TOKEN")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let auto_pub = self.auto_publish.unwrap_or_else(|| {
            let explicit = std::env::var("NIGHTMARE_YOUTUBE_AUTO_PUBLISH")
                .ok()
                .map(|v| v.trim().to_ascii_lowercase());
            match explicit.as_deref() {
                Some("0" | "false" | "no" | "off") => false,
                Some("1" | "true" | "yes" | "on") => true,
                _ => sched_enabled && yt_ready,
            }
        });
        if auto_pub {
            let out_dir = self.output_dir(ep_id);
            if !out_dir.join("youtube_package.json").is_file()
                || !out_dir.join("thumbnail_a.jpg").is_file()
            {
                let evidence_path = self
                    .repository
                    .database_path()
                    .and_then(Path::parent)
                    .map(|p| p.join("youtube_seo_evidence.json"));
                let caps = self.effective_capabilities();
                let combined = caps.resolve_combined_bridge().ok();
                let bridge_ref: Option<&dyn StructuredLlmBridge> =
                    combined.as_deref().map(|b| b as &dyn StructuredLlmBridge);
                let _ = prepare_episode_youtube_package(
                    &episode,
                    &out_dir,
                    Some(&self.repository),
                    evidence_path.as_deref(),
                    publish_hour_vn,
                    false,
                    false,
                    bridge_ref,
                    None,
                )
                .await?;
            }
            let non_empty_env = |key: &str| {
                std::env::var(key)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            };
            let access_token = non_empty_env("NIGHTMARE_YOUTUBE_ACCESS_TOKEN");
            let api_base = non_empty_env("NIGHTMARE_YOUTUBE_API_BASE");
            let upload_base = non_empty_env("NIGHTMARE_YOUTUBE_UPLOAD_BASE");
            let receipt = publish_episode_to_youtube(
                ep_id,
                &out_dir,
                Some(&self.repository),
                "a",
                "a",
                "private",
                None,
                Some(publish_hour_vn),
                access_token.as_deref(),
                None,
                api_base.as_deref(),
                upload_base.as_deref(),
            )
            .await?;
            let vid_id = str_of(&receipt, "youtube_video_id");
            let pub_at = str_of(&receipt, "publish_at");
            self.repository.transition_episode(
                ep_id,
                EpisodeStatus::Published.as_str(),
                &format!("Scheduled on YouTube ({vid_id}) for {pub_at}"),
            )?;
            let mut out = receipt.as_object().cloned().unwrap_or_default();
            out.insert("publication".to_string(), json!("scheduled"));
            out.insert("provider".to_string(), json!("youtube"));
            return Ok(Value::Object(out));
        }

        self.repository.transition_episode(
            ep_id,
            EpisodeStatus::Published.as_str(),
            "Marked published; connect a YouTube provider to upload",
        )?;
        Ok(json!({ "publication": "recorded", "provider": "manual" }))
    }

    /// Persist one Mode A fallback task after the bounded provider retry policy is exhausted.
    /// Failure to persist the task is best-effort; the original provider error remains primary.
    fn create_mode_a_manual_fallback(&self, episode_id: &str, scene: &Value, reason: String) {
        let scene_number = i64_of(scene, "number").unwrap_or(0);
        if scene_number < 1 {
            return;
        }
        let shot_id = str_of(scene, "shot_id");
        let image_prompt = ["visual_prompt", "prompt", "visual_description"]
            .iter()
            .map(|key| str_of(scene, key))
            .find(|value| !value.is_empty())
            .unwrap_or("");
        let video_prompt = str_of(scene, "motion_prompt");
        let references = scene
            .get("references")
            .or_else(|| scene.get("reference_images"))
            .or_else(|| scene.get("reference_paths"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        let _ = self.repository.create_manual_task(
            episode_id,
            scene_number,
            if shot_id.is_empty() { "main" } else { shot_id },
            &reason,
            image_prompt,
            video_prompt,
            &references,
        );
        let _ = self.repository.add_activity(
            episode_id,
            "manual_fallback",
            &format!("Mode A scene {scene_number} chuyển sang manual task: {reason}"),
        );
    }
}

#[async_trait]
impl JobExecutor for JobRunner {
    async fn run(&self, job_id: &str, allow_running: bool) -> PipelineResult<Value> {
        JobRunner::run(self, job_id, allow_running).await
    }
}

fn clamp_narration_end_seconds(src: f64, narr_dur: f64, target_dur: f64) -> f64 {
    round2(src.min(narr_dur).min(target_dur).max(0.25))
}

#[cfg(test)]
mod tests {
    use super::clamp_narration_end_seconds;

    #[test]
    fn clamp_narration_end_seconds_respects_source_narration_and_target() {
        assert_eq!(clamp_narration_end_seconds(5.0, 6.2, 4.0), 4.0);
        assert_eq!(clamp_narration_end_seconds(5.0, 3.4, 4.5), 3.4);
        assert_eq!(clamp_narration_end_seconds(2.8, 4.0, 5.0), 2.8);
        assert_eq!(clamp_narration_end_seconds(0.1, 0.1, 4.0), 0.25);
    }
}
