//! Mode C — 8-step autonomous production pipeline and deterministic layout helpers (D-132…D-155).
//!
//! Mirrors `app/mode_c_pipeline.py`:
//! 1. `extract_beats`
//! 2. `write_script` (with `AuthoringGuide`, `ContextPack`, and D-127 strategy memory injection)
//! 3. `build_storyboard` (code sentence splitting + batched LLM decoration + `on_progress`)
//! 4. `direct_acting` / `direct_acting_batched` (+ `extract_episode_cast`)
//! 5. `plan_art_set_prompts` / `make_art_set` (LLM prompt authoring + rule validation + 1 repair round)
//! 6. `make_scene_specs` / `build_scene_spec_direct` (code-selected assets, 0 ghost keys)
//! 7. `render_clips` (via `studio_media::mode_b::render_clip`, hard cap <= 10.0s)
//! 8. `build_edl` / `assemble_final` (via `studio_media::ffmpeg::assemble_clips`)

use crate::error::{PipelineError, PipelineResult};
use crate::mode_c::{
    asset_background_is_transparent, asset_filename, scene_asset_key, write_png, GeminiBridge,
    ModeCPrompts, ACTING_SCHEMA, ART_SET_SCHEMA, ASSET_KIND_BACKGROUND, ASSET_KIND_CHARACTER,
    BEATS_SCHEMA, EDL_SCHEMA, EPISODE_CAST_SCHEMA, SCENE_SPEC_SCHEMA, STORYBOARD_SCHEMA,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use studio_core::acting_direction::{load_acting_policy, validate_acting_plan, ActingPolicy};
use studio_core::asset_library::{find_by_label, find_by_prompt_hint, list_library, save_to_library};
use studio_core::authoring_guide::load_authoring_guide;
use studio_core::config_loader::{default_config_root, load_config, ImageRulesConfig};
use studio_core::context_pack::ContextPack;
use studio_core::domain::MAX_CLIP_DURATION_SECONDS;
use studio_core::validation::validate_image_prompt;
use studio_media::ffmpeg::{assemble_clips, clip_duration_seconds, AssemblePlanItem};
use studio_media::mode_b::{
    render_clip as default_mode_b_render_clip, render_clips_batched, resolve_template,
    BatchSceneInput, ModeBRenderResult, RenderClipOptions, SceneSpec,
};
use studio_providers::watchdog::format_strategy_memory_for_prompt;

pub const DEFAULT_SCENE_TEMPLATE: &str = "comic_scene_v2.html";
pub const REQUIRED_LAYERS: &[&str] = &["background", "character"];
pub const DEFAULT_ASPECT_RATIO: &str = "16:9";
pub const DEFAULT_IMAGE_SIZE: &str = "1K";
pub const STORYBOARD_BATCH_SIZE: usize = 20;
pub const STORYBOARD_WORDS_PER_SCENE: usize = 16;

/// Trait allowing callers/tests to replace HyperFrames subprocess rendering cleanly.
pub trait ModeBRenderer: Send + Sync {
    fn render(
        &self,
        spec: &SceneSpec,
        template_html: &str,
        output_path: &Path,
        assets_root: &Path,
    ) -> PipelineResult<ModeBRenderResult>;

    /// Render multiple scenes together (default: sequential per-scene fallback for mock renderers).
    fn render_batch(
        &self,
        items: &[BatchSceneInput],
        assets_root: &Path,
    ) -> PipelineResult<Vec<ModeBRenderResult>> {
        let mut results = Vec::with_capacity(items.len());
        for item in items {
            results.push(self.render(
                &item.spec,
                &item.template_html,
                &item.output_path,
                assets_root,
            )?);
        }
        Ok(results)
    }
}

/// Default renderer backed by `studio_media::mode_b::render_clip` and `render_clips_batched`.
#[derive(Debug, Default)]
pub struct HyperFramesRenderer {
    pub use_gpu: Option<bool>,
}

impl HyperFramesRenderer {
    pub fn with_gpu(use_gpu: Option<bool>) -> Self {
        Self { use_gpu }
    }
}

impl ModeBRenderer for HyperFramesRenderer {
    fn render(
        &self,
        spec: &SceneSpec,
        template_html: &str,
        output_path: &Path,
        assets_root: &Path,
    ) -> PipelineResult<ModeBRenderResult> {
        let opts = RenderClipOptions {
            assets_root: Some(assets_root.to_path_buf()),
            use_gpu: self.use_gpu,
            ..RenderClipOptions::default()
        };
        Ok(default_mode_b_render_clip(
            spec,
            template_html,
            output_path,
            &opts,
        )?)
    }

    fn render_batch(
        &self,
        items: &[BatchSceneInput],
        assets_root: &Path,
    ) -> PipelineResult<Vec<ModeBRenderResult>> {
        let opts = RenderClipOptions {
            assets_root: Some(assets_root.to_path_buf()),
            use_gpu: self.use_gpu,
            ..RenderClipOptions::default()
        };
        Ok(render_clips_batched(items, &opts)?)
    }
}

fn sentence_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[.!?]\s+").unwrap_or_else(|e| panic!("sentence split regex: {e}"))
    })
}

fn templates_dir() -> PathBuf {
    default_config_root()
        .parent()
        .map(|p| p.join("templates").join("mode_b"))
        .unwrap_or_else(|| PathBuf::from("templates").join("mode_b"))
}

fn target_episode_seconds() -> f64 {
    if let Ok(raw) = std::env::var("NIGHTMARE_EPISODE_TARGET_SECONDS") {
        if let Ok(val) = raw.trim().parse::<f64>() {
            if val.is_finite() {
                return val.max(60.0);
            }
        }
    }
    if let Ok(cfg) = load_config(None) {
        return (cfg.strategic.target_duration_minutes * 60.0).max(60.0);
    }
    900.0
}

fn str_of<'a>(val: &'a Value, key: &str) -> &'a str {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn i64_of(val: &Value, key: &str) -> Option<i64> {
    match val.get(key)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn f64_of(val: &Value, key: &str) -> Option<f64> {
    match val.get(key)? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn round_n(v: f64, decimals: u32) -> f64 {
    let factor = 10_f64.powi(decimals as i32);
    (v * factor).round() / factor
}

/// Non-truncating lowercase diacritic folding for matching aliases, props, and places.
pub fn fold_text(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for ch in text.chars() {
        let mapped =
            match ch {
                'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ'
                | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' | 'ä' | 'å' | 'ā' | 'ą' | 'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ'
                | 'Ă' | 'Ằ' | 'Ắ' | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ' | 'Ấ' | 'Ẩ' | 'Ẫ' | 'Ậ' | 'Ä'
                | 'Å' | 'Ā' | 'Ą' => 'a',
                'đ' | 'ð' | 'Đ' | 'Ð' => 'd',
                'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' | 'ë' | 'ē'
                | 'ę' | 'È' | 'É' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' | 'Ë'
                | 'Ē' | 'Ę' => 'e',
                'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'î' | 'ï' | 'ī' | 'į' | 'Ì' | 'Í' | 'Ỉ' | 'Ĩ'
                | 'Ị' | 'Î' | 'Ï' | 'Ī' | 'Į' => 'i',
                'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ'
                | 'ớ' | 'ở' | 'ỡ' | 'ợ' | 'ö' | 'ø' | 'ō' | 'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô'
                | 'Ồ' | 'Ố' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ở' | 'Ỡ' | 'Ợ' | 'Ö' | 'Ø'
                | 'Ō' => 'o',
                'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' | 'û' | 'ü'
                | 'ū' | 'ů' | 'Ù' | 'Ú' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự'
                | 'Û' | 'Ü' | 'Ū' | 'Ů' => 'u',
                'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' | 'ÿ' | 'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' | 'Ÿ' => {
                    'y'
                }
                'ç' | 'ć' | 'č' | 'Ç' | 'Ć' | 'Č' => 'c',
                'ñ' | 'ń' | 'ň' | 'Ñ' | 'Ń' | 'Ň' => 'n',
                'ś' | 'š' | 'ş' | 'Ś' | 'Š' | 'Ş' => 's',
                'ź' | 'ž' | 'ż' | 'Ź' | 'Ž' | 'Ż' => 'z',
                'ł' | 'Ł' => 'l',
                'ř' | 'Ř' => 'r',
                c if ('\u{0300}'..='\u{036f}').contains(&c) => continue,
                other => other,
            };
        for lc in mapped.to_lowercase() {
            if lc.is_alphanumeric() {
                folded.push(lc);
            } else {
                folded.push(' ');
            }
        }
    }
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn slug_short(text: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        for lc in ch.to_lowercase() {
            if lc.is_alphanumeric() {
                out.push(lc);
            } else {
                out.push('_');
            }
        }
    }
    let joined = out
        .split('_')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    let capped: String = joined.chars().take(max_len).collect();
    if capped.is_empty() {
        "scene".to_string()
    } else {
        capped
    }
}

/// Format extracted beats as numbered lines for `write_script`.
pub fn beats_text(beats: &[Value]) -> String {
    let mut lines = Vec::new();
    for (idx, beat) in beats.iter().enumerate() {
        let text = str_of(beat, "beat");
        if !text.is_empty() {
            lines.push(format!("{}. {text}", idx + 1));
        }
    }
    lines.join("\n")
}

fn scene_lines(scenes: &[Value]) -> String {
    let mut lines = Vec::new();
    for scene in scenes {
        let num = i64_of(scene, "number")
            .or_else(|| i64_of(scene, "scene_number"))
            .map(|n| n.to_string())
            .unwrap_or_default();
        let narration = str_of(scene, "narration");
        let mut parts = vec![format!("{num}:")];
        let subject = str_of(scene, "subject");
        if !subject.is_empty() {
            parts.push(format!("nhân vật: {subject}"));
        }
        let environment = str_of(scene, "environment");
        if !environment.is_empty() {
            parts.push(format!("nơi chốn: {environment}"));
        }
        parts.push(narration.to_string());
        lines.push(parts.join(" | "));
    }
    lines.join("\n")
}

/// Split script into natural visual shots without truncation or dropped text (`jobs._segment_script_sentences`).
pub fn segment_script_sentences(script: &str, target_words: usize) -> Vec<String> {
    if script.split_whitespace().next().is_none() {
        return Vec::new();
    }
    let tw = target_words.max(1);
    let max_single = 28usize;

    // Split right after sentence-ending punctuation followed by whitespace (Rust regex has no lookbehind).
    let mut raw_sentences = Vec::new();
    let mut last = 0usize;
    for m in sentence_split_re().find_iter(script) {
        // Keep the punctuation character in the left sentence.
        let punct_end = m.start() + 1;
        let seg = script[last..punct_end].trim();
        if !seg.is_empty() {
            raw_sentences.push(seg.to_string());
        }
        last = m.end();
    }
    let tail = script[last..].trim();
    if !tail.is_empty() {
        raw_sentences.push(tail.to_string());
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_words = 0usize;

    for sentence in raw_sentences {
        let s_words: Vec<&str> = sentence.split_whitespace().collect();
        if s_words.len() > max_single {
            if !current.is_empty() {
                chunks.push(current.join(" "));
                current.clear();
                current_words = 0;
            }
            for piece in s_words.chunks(tw) {
                chunks.push(piece.join(" "));
            }
            continue;
        }
        let w_count = s_words.len();
        if current_words > 0 && (current_words + w_count) as f64 > (tw as f64) * 1.5 {
            chunks.push(current.join(" "));
            current = vec![sentence];
            current_words = w_count;
        } else {
            current.push(sentence);
            current_words += w_count;
            if current_words >= tw {
                chunks.push(current.join(" "));
                current.clear();
                current_words = 0;
            }
        }
    }

    if !current.is_empty() {
        if let Some(last_chunk) = chunks.last_mut() {
            if current_words < 6 {
                last_chunk.push(' ');
                last_chunk.push_str(&current.join(" "));
            } else {
                chunks.push(current.join(" "));
            }
        } else {
            chunks.push(current.join(" "));
        }
    }

    // Merge a tiny opening stub (< 6 words, e.g. "My name is Victor Kane.") forward so
    // Scene 1 carries enough narration for a natural >= 4s clip.
    if chunks.len() >= 2 && chunks[0].split_whitespace().count() < 6 {
        let first = chunks.remove(0);
        chunks[0] = format!("{first} {}", chunks[0]);
    }

    chunks
}

// ---------------------------------------------------------------------------
// Step ①: extract_beats
// ---------------------------------------------------------------------------

pub async fn extract_beats(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    source: &str,
    context: Option<&ContextPack>,
) -> PipelineResult<Vec<Value>> {
    if source.trim().is_empty() {
        return Err(PipelineError::Contract(
            "extract_beats requires a non-empty source text.".to_string(),
        ));
    }
    let system = context
        .map(|c| c.system_for("extract_beats", false))
        .unwrap_or_else(|| prompts.system("extract_beats"));
    let rendered = prompts.render("extract_beats", &[("title", title), ("source", source)])?;
    let payload = bridge
        .generate_json("extract_beats", &rendered, &system, Some(&BEATS_SCHEMA), "")
        .await?;
    let beats = payload
        .get("beats")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| PipelineError::Contract("extract_beats returned no beats.".to_string()))?;
    Ok(beats.iter().filter(|b| b.is_object()).cloned().collect())
}

// ---------------------------------------------------------------------------
// Step ②: write_script
// ---------------------------------------------------------------------------

pub async fn write_script(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    brand_bible: &str,
    beats: &[Value],
    context: Option<&ContextPack>,
) -> PipelineResult<String> {
    let guide = load_authoring_guide(None)?;
    let (low, high) = guide.length_range();
    let unit_label = if guide.length_unit() == "words" {
        "từ"
    } else {
        "ký tự"
    };
    let length_str = format!("{low}-{high} {unit_label}");

    let system = if let Some(ctx) = context {
        ctx.system_for("write_script", true)
    } else {
        let canon = if brand_bible.trim().is_empty() {
            "(chưa có channel canon)"
        } else {
            brand_bible
        };
        format!(
            "{}\n\n--- NHÂN VẬT (character file) ---\n{}\n\n\
             --- LUẬT VIẾT (bản rút gọn) ---\n{}\n\n\
             --- CHANNEL CANON & LORE (cùng nhân vật) ---\n{canon}",
            guide.block(2)?,
            guide.block(3)?,
            guide.block(0)?,
        )
    };

    let beats_str = beats_text(beats);
    let mut prompt = prompts.render(
        "write_script",
        &[
            ("title", title),
            ("brand_bible", brand_bible),
            ("length", &length_str),
            ("beats", &beats_str),
            ("source_title", title),
        ],
    )?;

    // D-127 closed-loop feedback: inject active Retention directives & Channel Learnings.
    if let Some(ref repo) = bridge.repository {
        if !bridge.episode_id.is_empty() {
            if let Ok(Some(ep_row)) = repo.get_episode(&bridge.episode_id) {
                let project_id = str_of(&ep_row, "project_id");
                if !project_id.is_empty() {
                    let memory_block = format_strategy_memory_for_prompt(repo, project_id, 6);
                    if !memory_block.is_empty() {
                        prompt = format!("{prompt}\n\n{memory_block}");
                    }
                }
            }
        }
    }

    let script = bridge
        .generate_text("write_script", &prompt, &system, "")
        .await?
        .trim()
        .to_string();
    if script.is_empty() {
        return Err(PipelineError::Contract(
            "write_script returned an empty script.".to_string(),
        ));
    }
    Ok(script)
}

// ---------------------------------------------------------------------------
// Step ③: build_storyboard (+ subject/environment inference & pacing)
// ---------------------------------------------------------------------------

pub type ProgressCallback<'a> = &'a (dyn Fn(&[Value]) + Send + Sync);

#[allow(clippy::too_many_arguments)]
pub async fn build_storyboard(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    script: &str,
    context: Option<&ContextPack>,
    characters: &[Value],
    existing_scenes: &[Value],
    on_progress: Option<ProgressCallback<'_>>,
) -> PipelineResult<Vec<Value>> {
    let scene_texts = segment_script_sentences(script, STORYBOARD_WORDS_PER_SCENE);
    if scene_texts.is_empty() {
        return Err(PipelineError::Contract(
            "build_storyboard: script produced no scene text.".to_string(),
        ));
    }
    let system = context
        .map(|c| c.system_for("build_storyboard", false))
        .unwrap_or_else(|| prompts.system("build_storyboard"));

    let mut decorations: BTreeMap<i64, Value> = BTreeMap::new();
    let mut already: HashSet<i64> = HashSet::new();
    for scene in existing_scenes {
        if let Some(num) = i64_of(scene, "number").filter(|&n| n > 0) {
            if !str_of(scene, "visual_description").is_empty() {
                decorations.insert(num, scene.clone());
                already.insert(num);
            }
        }
    }

    for (chunk_idx, batch) in scene_texts.chunks(STORYBOARD_BATCH_SIZE).enumerate() {
        let offset = (chunk_idx * STORYBOARD_BATCH_SIZE) as i64;
        let all_done = (1..=batch.len() as i64).all(|i| already.contains(&(offset + i)));
        if all_done {
            continue;
        }
        let batch_items: Vec<Value> = batch
            .iter()
            .enumerate()
            .map(|(i, text)| json!({ "number": offset + i as i64 + 1, "narration": text }))
            .collect();
        let rendered = prompts.render(
            "build_storyboard",
            &[("title", title), ("scenes", &scene_lines(&batch_items))],
        )?;
        let payload = bridge
            .generate_json(
                "build_storyboard",
                &rendered,
                &system,
                Some(&STORYBOARD_SCHEMA),
                "",
            )
            .await?;
        if let Some(raw_scenes) = payload.get("scenes").and_then(Value::as_array) {
            for raw in raw_scenes {
                if !raw.is_object() {
                    continue;
                }
                if let Some(num) = i64_of(raw, "number") {
                    decorations.insert(num, raw.clone());
                }
            }
        }
        if let Some(cb) = on_progress {
            let partial = merge_storyboard_batches(&scene_texts, &decorations, characters);
            cb(&partial);
        }
    }

    let mut scenes = merge_storyboard_batches(&scene_texts, &decorations, characters);
    if scenes.is_empty() {
        return Err(PipelineError::Contract(
            "build_storyboard returned no usable scene.".to_string(),
        ));
    }
    pace_scenes(&mut scenes, script, 2.5, 4.0, 8.0, target_episode_seconds());
    Ok(scenes)
}

fn merge_storyboard_batches(
    scene_texts: &[String],
    decorations: &BTreeMap<i64, Value>,
    characters: &[Value],
) -> Vec<Value> {
    let mut scenes = Vec::with_capacity(scene_texts.len());
    for (idx, narration_text) in scene_texts.iter().enumerate() {
        let number = idx as i64 + 1;
        let raw = decorations.get(&number);
        let narration = raw
            .map(|r| str_of(r, "narration"))
            .filter(|s| !s.is_empty())
            .unwrap_or(narration_text.as_str());
        let story_beat = raw
            .map(|r| str_of(r, "story_beat"))
            .filter(|s| !s.is_empty())
            .unwrap_or(narration);
        let mut obj = Map::new();
        obj.insert("number".to_string(), json!(number));
        obj.insert("narration".to_string(), json!(narration));
        obj.insert("story_beat".to_string(), json!(story_beat));
        obj.insert(
            "visual_description".to_string(),
            json!(raw.map(|r| str_of(r, "visual_description")).unwrap_or("")),
        );
        obj.insert(
            "shot_type".to_string(),
            json!(raw.map(|r| str_of(r, "shot_type")).unwrap_or("")),
        );
        obj.insert(
            "subject".to_string(),
            json!(raw.map(|r| str_of(r, "subject")).unwrap_or("")),
        );
        obj.insert(
            "environment".to_string(),
            json!(raw.map(|r| str_of(r, "environment")).unwrap_or("")),
        );
        obj.insert("asset_status".to_string(), json!("pending"));
        if let Some(dur) = raw.and_then(|r| f64_of(r, "target_duration_seconds")) {
            obj.insert(
                "target_duration_seconds".to_string(),
                json!(round_n(dur, 3)),
            );
        }
        scenes.push(Value::Object(obj));
    }
    for scene in &mut scenes {
        if str_of(scene, "environment").is_empty() {
            let inferred = infer_environment(scene, "");
            if let Some(obj) = scene.as_object_mut() {
                obj.insert("environment".to_string(), json!(inferred));
            }
        }
        if str_of(scene, "subject").is_empty() {
            let inferred = infer_subject(scene, characters);
            if let Some(obj) = scene.as_object_mut() {
                obj.insert("subject".to_string(), json!(inferred));
            }
        }
    }
    scenes
}

/// Extract episode-specific cast preserving exact project roster appearances.
pub async fn extract_episode_cast(
    bridge: &GeminiBridge,
    title: &str,
    script: &str,
    project_characters: &[Value],
    scenes: &[Value],
) -> PipelineResult<Vec<Value>> {
    let roster_lines: Vec<String> = project_characters
        .iter()
        .filter_map(|c| {
            let name = str_of(c, "name");
            if name.is_empty() {
                None
            } else {
                Some(format!("- {name}: {}", str_of(c, "profile")))
            }
        })
        .collect();
    let observed_set: BTreeSet<String> = scenes
        .iter()
        .map(|s| str_of(s, "subject"))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let observed: Vec<String> = observed_set.into_iter().take(40).collect();

    let system = "You are a casting director for a 2.5D dark comic-book horror animation studio. \
        Extract ONLY the distinct physical characters who actually appear on screen in this episode. \
        Reuse exact names from the project roster when a recurring character appears. \
        Include `aliases` covering all names/labels used in the script and storyboard subjects, and write a concise ENGLISH visual appearance profile describing ONLY that character. \
        If the story features a recurring ghost, monster, creature, or ominous shadowy figure, include it with `role: \"entity\"`. \
        Return ONLY valid JSON matching the schema.";

    let mut parts = vec![
        format!("Episode title: {title}"),
        String::new(),
        "Existing project roster (reuse exact name if present; omit if absent from this story):"
            .to_string(),
        if roster_lines.is_empty() {
            "- (none)".to_string()
        } else {
            roster_lines.join("\n")
        },
    ];
    if !observed.is_empty() {
        parts.push(String::new());
        parts.push(
            "Storyboard subject labels observed across scenes (map every real character via `aliases`):"
                .to_string(),
        );
        parts.push(observed.join(", "));
    }
    let script_excerpt: String = script.chars().take(12_000).collect();
    parts.push(String::new());
    parts.push("Episode script:".to_string());
    parts.push(script_excerpt);

    let payload = bridge
        .generate_json(
            "extract_episode_cast",
            &parts.join("\n"),
            system,
            Some(&EPISODE_CAST_SCHEMA),
            "",
        )
        .await?;
    let Some(raw_chars) = payload.get("characters").and_then(Value::as_array) else {
        return Ok(project_characters.to_vec());
    };

    let roster_by_folded: HashMap<String, &Value> = project_characters
        .iter()
        .filter_map(|c| {
            let name = str_of(c, "name");
            if name.is_empty() {
                None
            } else {
                Some((fold_text(name), c))
            }
        })
        .collect();

    let mut cast = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_chars {
        let name = str_of(raw, "name");
        if name.is_empty() {
            continue;
        }
        let canonical = roster_by_folded.get(&fold_text(name)).copied();
        let final_name = canonical
            .map(|c| str_of(c, "name"))
            .unwrap_or(name)
            .to_string();
        if !seen.insert(fold_text(&final_name)) {
            continue;
        }
        let profile = canonical
            .map(|c| str_of(c, "profile"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| str_of(raw, "profile"))
            .to_string();
        let aliases: Vec<String> = raw
            .get("aliases")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let role = {
            let r = str_of(raw, "role");
            if r.is_empty() {
                if canonical.is_some() {
                    "protagonist"
                } else {
                    "supporting"
                }
            } else {
                r
            }
        };
        cast.push(json!({
            "name": final_name,
            "aliases": aliases,
            "role": role,
            "profile": profile,
            "from_roster": canonical.is_some(),
        }));
    }
    if cast.is_empty() {
        Ok(project_characters.to_vec())
    } else {
        Ok(cast)
    }
}

const SUBJECT_STOPWORDS: &[&str] = &[
    "the", "a", "an", "of", "in", "on", "at", "to", "for", "and", "with", "de", "la",
];
const SUBJECT_GENERIC_WORDS: &[&str] = &[
    "white", "black", "dark", "red", "blue", "sea", "lane", "road", "street", "house", "entity",
    "woman", "man", "boy", "girl", "captain", "old", "young", "shadow", "figure", "ghost",
    "spirit",
];
const NARRATOR_ALIASES: &[&str] = &["narrator", "nguoi ke", "protagonist"];

/// Infer up to `max_subjects` characters appearing in `scene` using `subject`, aliases, and fallback scan.
pub fn infer_subjects(scene: &Value, characters: &[Value], max_subjects: usize) -> Vec<String> {
    if max_subjects == 0 || characters.is_empty() {
        return Vec::new();
    }
    let subject_raw = str_of(scene, "subject");
    let subject_folded = fold_text(subject_raw);
    let subject_tokens: Vec<&str> = subject_folded.split_whitespace().collect();
    let subject_word_set: HashSet<&str> = subject_tokens.iter().copied().collect();

    let haystack = [
        str_of(scene, "subject"),
        str_of(scene, "visual_description"),
        str_of(scene, "narration"),
        str_of(scene, "story_beat"),
    ]
    .join(" ");
    let folded_haystack = fold_text(&haystack);
    let words: HashSet<&str> = folded_haystack.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }

    let alias_pos = |alias: &str| -> Option<usize> {
        let fa = fold_text(alias);
        if fa.is_empty() {
            return None;
        }
        let a_words: Vec<&str> = fa.split_whitespace().collect();
        if a_words.len() == 1 {
            if subject_word_set.contains(a_words[0]) {
                subject_tokens.iter().position(|&t| t == a_words[0])
            } else {
                None
            }
        } else {
            subject_folded.find(&fa)
        }
    };

    if !subject_folded.is_empty() {
        let mut matched_in_subject: Vec<(usize, String)> = Vec::new();
        for character in characters {
            let name = str_of(character, "name");
            if name.is_empty() {
                continue;
            }
            let mut candidates = vec![name];
            if let Some(arr) = character.get("aliases").and_then(Value::as_array) {
                for a in arr.iter().filter_map(Value::as_str).map(str::trim) {
                    if !a.is_empty() {
                        candidates.push(a);
                    }
                }
            }
            let mut best_pos: Option<usize> = None;
            for cand in candidates {
                if let Some(pos) = alias_pos(cand) {
                    best_pos = Some(best_pos.map_or(pos, |cur| cur.min(pos)));
                }
            }
            if best_pos.is_none() && NARRATOR_ALIASES.iter().any(|a| subject_folded.contains(a)) {
                let profile = fold_text(str_of(character, "profile"));
                let role = fold_text(str_of(character, "role"));
                if role.contains("protagonist")
                    || profile.contains("narrator")
                    || profile.contains("chronicle")
                    || profile.contains("first person")
                {
                    best_pos = NARRATOR_ALIASES
                        .iter()
                        .filter_map(|a| subject_folded.find(a))
                        .min();
                }
            }
            if let Some(pos) = best_pos {
                matched_in_subject.push((pos, name.to_string()));
            }
        }
        if !matched_in_subject.is_empty() {
            matched_in_subject.sort_by_key(|(pos, _)| *pos);
            let mut ordered = Vec::new();
            for (_, name) in matched_in_subject {
                if !ordered.contains(&name) {
                    ordered.push(name);
                    if ordered.len() >= max_subjects {
                        break;
                    }
                }
            }
            return ordered;
        }
    }

    let mut scored: Vec<((usize, usize), String)> = Vec::new();
    for character in characters {
        let name = str_of(character, "name");
        if name.is_empty() {
            continue;
        }
        let folded_name = fold_text(name);
        let name_words: Vec<&str> = folded_name
            .split_whitespace()
            .filter(|w| !SUBJECT_STOPWORDS.contains(w))
            .collect();
        if name_words.is_empty() {
            continue;
        }
        let matched: Vec<&str> = name_words
            .iter()
            .copied()
            .filter(|w| words.contains(w))
            .collect();
        if matched.is_empty() {
            continue;
        }
        if name_words.len() >= 3 && matched.len() < 2 && !folded_haystack.contains(&folded_name) {
            continue;
        }
        if matched.len() == 1
            && (matched[0].len() <= 1 || SUBJECT_GENERIC_WORDS.contains(&matched[0]))
        {
            continue;
        }
        scored.push(((matched.len(), name_words.len()), name.to_string()));
    }
    if !scored.is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        return scored
            .into_iter()
            .take(max_subjects)
            .map(|(_, name)| name)
            .collect();
    }

    if !subject_folded.is_empty() && NARRATOR_ALIASES.iter().any(|a| subject_folded.contains(a)) {
        for character in characters {
            let name = str_of(character, "name");
            if !name.is_empty() {
                return vec![name.to_string()];
            }
        }
    }
    Vec::new()
}

pub fn infer_subject(scene: &Value, characters: &[Value]) -> String {
    infer_subjects(scene, characters, 1)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Pace scenes proportionally within `[min_seconds, max_seconds]` (hard-clamped `<= 10.0s`).
pub fn pace_scenes(
    scenes: &mut [Value],
    script: &str,
    words_per_second: f64,
    min_seconds: f64,
    max_seconds: f64,
    target_seconds: f64,
) {
    if scenes.is_empty() {
        return;
    }
    let wps = if words_per_second.is_finite() && words_per_second > 0.0 {
        words_per_second
    } else {
        2.5
    };
    let max_s = max_seconds.clamp(1.0, MAX_CLIP_DURATION_SECONDS);
    let min_s = min_seconds.clamp(0.5, max_s);

    let script_words = script.split_whitespace().count() as f64;
    let script_duration = script_words / wps;
    let ceiling = (scenes.len() as f64) * max_s;
    let mut visual_budget = script_duration.max(target_seconds).min(ceiling);
    if visual_budget <= 0.0 {
        visual_budget = script_duration;
    }
    let weights: Vec<f64> = scenes
        .iter()
        .map(|s| str_of(s, "narration").split_whitespace().count().max(1) as f64)
        .collect();
    let weight_total = weights.iter().sum::<f64>().max(1.0);

    for (scene, weight) in scenes.iter_mut().zip(weights.iter()) {
        let mut target = (visual_budget * weight / weight_total).clamp(min_s, max_s);
        let narr_dur = (str_of(scene, "narration").split_whitespace().count() as f64) / wps;
        target = target.max(narr_dur).clamp(min_s, max_s);
        if let Some(obj) = scene.as_object_mut() {
            obj.insert(
                "target_duration_seconds".to_string(),
                json!(round_n(target, 2)),
            );
            obj.insert(
                "script_duration_seconds".to_string(),
                json!(round_n(script_duration, 2)),
            );
            obj.insert(
                "visual_duration_budget_seconds".to_string(),
                json!(round_n(visual_budget, 2)),
            );
        }
    }
}

const PLACE_WORDS: &[&str] = &[
    "hầm mộ",
    "hầm",
    "boong",
    "hành lang",
    "phòng ngủ",
    "căn phòng",
    "phòng",
    "nhà kho",
    "kho đồ",
    "kho",
    "tầng",
    "cầu thang",
    "gác mái",
    "gác",
    "sân",
    "vườn",
    "rừng thông",
    "rừng",
    "đồi",
    "bờ biển",
    "biển",
    "bến cảng",
    "cảng",
    "bến",
    "căn nhà",
    "nhà",
    "biệt thự",
    "chung cư",
    "khách sạn",
    "nhà máy",
    "xí nghiệp",
    "văn phòng",
    "quán bar",
    "quán cà phê",
    "quán rượu",
    "nhà thờ",
    "nghĩa trang",
    "trường học",
    "bệnh viện",
    "đường sắt",
    "đường ray",
    "con đường",
    "đường",
    "hẻm",
    "ngõ",
    "cầu",
    "nhà ga",
    "ga",
    "tàu",
    "toilet",
    "nhà vệ sinh",
];
const CAMERA_WORDS: &[&str] = &[
    "cận cảnh",
    "toàn cảnh",
    "trung cảnh",
    "góc thấp",
    "góc cao",
    "từ trên xuống",
    "cận",
    "xa",
    "chân trời",
    "phía sau",
    "nhìn từ",
    "theo nhịp",
    "cầm tay",
    "mặt đất",
    "đường ray",
    "sâu trong",
    "trước mặt",
];

fn place_phrase(text: &str) -> String {
    let mut lowered = text.to_lowercase();
    for cam in CAMERA_WORDS {
        lowered = lowered.replace(cam, " ");
    }
    for place in PLACE_WORDS {
        if lowered.contains(place) {
            return (*place).to_string();
        }
    }
    String::new()
}

pub fn infer_environment(scene: &Value, fallback: &str) -> String {
    for key in ["environment", "visual_description"] {
        let val = str_of(scene, key);
        if !val.is_empty() {
            let found = place_phrase(val);
            if !found.is_empty() {
                return found;
            }
        }
    }
    let narr = str_of(scene, "narration");
    if !narr.is_empty() {
        let found = place_phrase(narr);
        if !found.is_empty() {
            return found;
        }
    }
    fallback.to_string()
}

// ---------------------------------------------------------------------------
// Step ④: direct_acting / direct_acting_batched
// ---------------------------------------------------------------------------

pub async fn direct_acting(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    scenes: &[Value],
    context: Option<&ContextPack>,
) -> PipelineResult<Value> {
    let policy = load_acting_policy(None)?;
    let mut subject_types: Vec<&str> = policy.subject_types.iter().map(String::as_str).collect();
    subject_types.sort_unstable();
    let mut rig_modes: Vec<&str> = policy.rig_modes.keys().map(String::as_str).collect();
    rig_modes.sort_unstable();
    let mut joints_set = BTreeSet::new();
    for rule in policy.rig_modes.values() {
        for j in &rule.allowed_joints {
            joints_set.insert(j.as_str());
        }
    }
    let joints: Vec<&str> = joints_set.into_iter().collect();
    let mut camera_motions: Vec<&str> = policy.camera_motions.iter().map(String::as_str).collect();
    camera_motions.sort_unstable();
    let mut tension_levels: Vec<&str> = policy.tension_levels.iter().map(String::as_str).collect();
    tension_levels.sort_unstable();

    let system = context
        .map(|c| c.system_for("direct_acting", false))
        .unwrap_or_else(|| prompts.system("direct_acting"));
    let rendered = prompts.render(
        "direct_acting",
        &[
            ("title", title),
            ("scenes", &scene_lines(scenes)),
            ("subject_types", &subject_types.join(", ")),
            ("rig_modes", &rig_modes.join(", ")),
            ("joints", &joints.join(", ")),
            ("camera_motions", &camera_motions.join(", ")),
            ("tension_levels", &tension_levels.join(", ")),
        ],
    )?;
    let payload = bridge
        .generate_json(
            "direct_acting",
            &rendered,
            &system,
            Some(&ACTING_SCHEMA),
            "",
        )
        .await?;
    let raw_scenes = payload
        .get("scenes")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| PipelineError::Contract("direct_acting returned no scenes.".to_string()))?;

    let normalized: Vec<Value> = raw_scenes
        .iter()
        .filter(|r| r.is_object())
        .map(|r| normalize_acting_scene(r, &policy))
        .collect();
    let validated = validate_acting_plan(&normalized, Some(&policy)).map_err(|e| {
        PipelineError::Contract(format!("direct_acting violates acting_direction.yaml: {e}"))
    })?;

    Ok(json!({
        "summary": str_of(&payload, "summary"),
        "scenes": validated,
    }))
}

pub async fn direct_acting_batched(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    scenes: &[Value],
    context: Option<&ContextPack>,
    batch_size: usize,
) -> PipelineResult<Value> {
    let policy = load_acting_policy(None)?;
    let step = batch_size.max(1);
    let mut all_scenes: Vec<Value> = Vec::new();
    let mut summaries: Vec<String> = Vec::new();

    for batch in scenes.chunks(step) {
        let res = direct_acting(bridge, prompts, title, batch, context).await?;
        let summary = str_of(&res, "summary");
        if !summary.is_empty() {
            summaries.push(summary.to_string());
        }
        if let Some(arr) = res.get("scenes").and_then(Value::as_array) {
            all_scenes.extend(arr.iter().cloned());
        }
    }
    if all_scenes.is_empty() {
        return Err(PipelineError::Contract(
            "direct_acting returned no scenes.".to_string(),
        ));
    }

    let covered: HashSet<i64> = all_scenes
        .iter()
        .filter_map(|row| i64_of(row, "scene_number"))
        .collect();
    for scene in scenes {
        let num = i64_of(scene, "number")
            .or_else(|| i64_of(scene, "scene_number"))
            .unwrap_or(0);
        if num > 0 && !covered.contains(&num) {
            all_scenes.push(normalize_acting_scene(
                &json!({
                    "scene_number": num,
                    "subject_type": "human",
                    "rig_mode": "none",
                }),
                &policy,
            ));
        }
    }
    all_scenes.sort_by_key(|row| i64_of(row, "scene_number").unwrap_or(0));

    Ok(json!({
        "summary": summaries.join(" "),
        "scenes": all_scenes,
    }))
}

fn closest_choice<'a>(value: &str, choices: &'a BTreeSet<String>, default: &str) -> String {
    if value.is_empty() {
        return default.to_string();
    }
    if choices.contains(value) {
        return value.to_string();
    }
    for choice in choices {
        if value.contains(choice.as_str()) || choice.contains(value) {
            return choice.clone();
        }
    }
    for choice in choices {
        if value.starts_with(choice.as_str()) || choice.starts_with(value) {
            return choice.clone();
        }
    }
    default.to_string()
}

fn closest_rig_for_subject(policy: &ActingPolicy, subject: &str) -> String {
    for (name, rule) in &policy.rig_modes {
        if rule.allowed_subjects.contains(subject) {
            return name.clone();
        }
    }
    String::new()
}

fn normalize_acting_scene(scene: &Value, policy: &ActingPolicy) -> Value {
    let mut clean = scene.as_object().cloned().unwrap_or_default();

    let raw_subj = str_of(scene, "subject_type").to_lowercase();
    let subject = closest_choice(&raw_subj, &policy.subject_types, "human");
    clean.insert("subject_type".to_string(), json!(subject));

    let rig_keys: BTreeSet<String> = policy.rig_modes.keys().cloned().collect();
    let raw_rig = str_of(scene, "rig_mode").to_lowercase();
    let mut rig = closest_choice(&raw_rig, &rig_keys, "none");

    let raw_cam = str_of(scene, "camera_motion").to_lowercase();
    if !raw_cam.is_empty() && !policy.camera_motions.is_empty() {
        clean.insert(
            "camera_motion".to_string(),
            json!(closest_choice(&raw_cam, &policy.camera_motions, "static")),
        );
    }

    let raw_tension = str_of(scene, "tension_level").to_lowercase();
    if !raw_tension.is_empty() && !policy.tension_levels.is_empty() {
        clean.insert(
            "tension_level".to_string(),
            json!(closest_choice(&raw_tension, &policy.tension_levels, "calm")),
        );
    }

    if let Some(rule) = policy.rig_modes.get(&rig) {
        if !rule.allowed_subjects.contains(&subject) {
            let fallback_rig = closest_rig_for_subject(policy, &subject);
            if !fallback_rig.is_empty() {
                rig = fallback_rig;
            }
        }
    }
    clean.insert("rig_mode".to_string(), json!(rig));

    if let Some(rule) = policy.rig_modes.get(&rig) {
        if !rule.allowed_joints.is_empty() {
            let raw_joints: Vec<String> = clean
                .get("active_joints")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut kept: Vec<String> = raw_joints
                .iter()
                .filter(|j| rule.allowed_joints.contains(j.as_str()))
                .cloned()
                .collect();
            let dropped: HashSet<&str> = raw_joints
                .iter()
                .filter(|j| !rule.allowed_joints.contains(j.as_str()))
                .map(String::as_str)
                .collect();
            if !dropped.is_empty() {
                let kept_motions: Vec<Value> = clean
                    .get("motions")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|m| !m.is_empty() && !dropped.iter().any(|d| m.contains(d)))
                            .map(|m| json!(m))
                            .collect()
                    })
                    .unwrap_or_default();
                clean.insert("motions".to_string(), Value::Array(kept_motions));
            }
            if kept.is_empty() && rule.requires_action_asset {
                kept = rule.default_joints.clone();
            }
            clean.insert("active_joints".to_string(), json!(kept));
        }

        if rule.requires_motivation {
            let mot = clean
                .get("motivation")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if mot.is_empty() {
                let act = clean
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("The subject moves in a way the narration does not describe.");
                clean.insert("motivation".to_string(), json!(act));
            }
        }
        if rule.requires_action_asset {
            let req = clean
                .get("required_action_asset")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if req.is_empty() {
                clean.insert(
                    "required_action_asset".to_string(),
                    json!(format!(
                        "Custom {subject} sprite performing the described action."
                    )),
                );
            }
        }
    }

    Value::Object(clean)
}

// ---------------------------------------------------------------------------
// Step ⑤: clustering, character variants, art-set planning & generation
// ---------------------------------------------------------------------------

fn normalize_bg_key(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.chars() {
        for lc in ch.to_lowercase() {
            if lc.is_alphanumeric() {
                cleaned.push(lc);
            } else {
                cleaned.push(' ');
            }
        }
    }
    cleaned
        .split_whitespace()
        .filter(|w| !matches!(*w, "a" | "an" | "the" | "of" | "in" | "on" | "with" | "and"))
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .take(6)
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone)]
struct BgCluster {
    key: String,
    hint: String,
    scenes: Vec<i64>,
}

const BACKGROUND_ANGLE_VARIATIONS: &[&str] = &[
    "wide establishing perspective",
    "low-angle depth view",
    "doorway and threshold framing",
    "deep shadow corner angle",
    "side-angle architectural perspective",
    "tight mid-ground atmospheric view",
    "high-angle ominous corridor view",
    "dramatic backlit silhouette perspective",
];

/// Recommended minimum background diversity for Mode C episodes.
///
/// Short test storyboards (`< 20` scenes) impose no floor; longer episodes ensure roughly one
/// distinct background plate per ~5.5 scenes (`219` scenes -> `40` backgrounds).
pub fn recommended_min_backgrounds(scene_count: usize) -> usize {
    if scene_count < 20 {
        0
    } else {
        ((scene_count as f64) / 5.5).ceil() as usize
    }
}

/// Cluster scenes into natural backgrounds; `max_backgrounds == 0` imposes no ceiling (D-149),
/// while automatically enforcing `recommended_min_backgrounds(scenes.len())` for visual diversity.
pub fn cluster_backgrounds(scenes: &[Value], max_backgrounds: usize) -> Vec<Value> {
    let min_bg = if max_backgrounds > 0 {
        0
    } else {
        recommended_min_backgrounds(scenes.len())
    };
    cluster_backgrounds_with_min(scenes, min_bg, max_backgrounds)
}

/// Cluster scenes into backgrounds with explicit diversity floor and optional ceiling.
///
/// When `clusters.len() < min_backgrounds`, iteratively splits the largest cluster (`len >= 2`)
/// into two contiguous chronological halves and attaches distinct framing angle hints so each
/// plate has a unique label and visual perspective.
pub fn cluster_backgrounds_with_min(
    scenes: &[Value],
    min_backgrounds: usize,
    max_backgrounds: usize,
) -> Vec<Value> {
    let mut groups: HashMap<String, BgCluster> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for scene in scenes {
        let number = i64_of(scene, "number").unwrap_or(0);
        let raw_env = str_of(scene, "environment");
        let mut key = normalize_bg_key(raw_env);
        if key.is_empty() {
            key = order
                .last()
                .cloned()
                .unwrap_or_else(|| format!("scene_{number:03}"));
        }
        if !groups.contains_key(&key) {
            groups.insert(
                key.clone(),
                BgCluster {
                    key: key.clone(),
                    hint: String::new(),
                    scenes: Vec::new(),
                },
            );
            order.push(key.clone());
        }
        if let Some(group) = groups.get_mut(&key) {
            group.scenes.push(number);
            if group.hint.is_empty() && !raw_env.is_empty() {
                group.hint = raw_env.to_string();
            }
        }
    }

    let mut clusters: Vec<BgCluster> = order
        .into_iter()
        .filter_map(|k| groups.remove(&k))
        .collect();

    while max_backgrounds > 0 && clusters.len() > max_backgrounds {
        clusters.sort_by_key(|g| g.scenes.len());
        let smallest = clusters.remove(0);
        let head = smallest.key.split_whitespace().next().unwrap_or("");
        let target_idx = if !head.is_empty() {
            clusters
                .iter()
                .position(|c| c.key.split_whitespace().next() == Some(head))
        } else {
            None
        }
        .or_else(|| {
            clusters
                .iter()
                .enumerate()
                .max_by_key(|(_, c)| c.scenes.len())
                .map(|(idx, _)| idx)
        });
        if let Some(idx) = target_idx {
            clusters[idx].scenes.extend(smallest.scenes);
            clusters[idx].scenes.sort_unstable();
        } else {
            break;
        }
    }

    let allow_split = min_backgrounds > 0 && (max_backgrounds == 0 || min_backgrounds <= max_backgrounds);
    while allow_split && clusters.len() < min_backgrounds {
        let Some((split_idx, _)) = clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.scenes.len() >= 2)
            .max_by_key(|(_, c)| (c.scenes.len(), std::cmp::Reverse(c.scenes.iter().copied().min().unwrap_or(0))))
        else {
            break;
        };
        let mut target = clusters.remove(split_idx);
        target.scenes.sort_unstable();
        let mid = target.scenes.len().div_ceil(2);
        let right_scenes = target.scenes.split_off(mid);
        let right = BgCluster {
            key: target.key.clone(),
            hint: target.hint.clone(),
            scenes: right_scenes,
        };
        clusters.push(target);
        clusters.push(right);
    }

    clusters.sort_by_key(|g| g.scenes.iter().copied().min().unwrap_or(0));

    let mut base_counts: HashMap<String, usize> = HashMap::new();
    for g in &clusters {
        *base_counts.entry(g.key.clone()).or_insert(0) += 1;
    }
    let mut base_seen: HashMap<String, usize> = HashMap::new();

    clusters
        .into_iter()
        .enumerate()
        .map(|(i, group)| {
            let total_for_key = base_counts.get(&group.key).copied().unwrap_or(1);
            let occ = base_seen.entry(group.key.clone()).or_insert(0);
            let idx_for_key = *occ;
            *occ += 1;

            let base_slug = slug_short(&group.key, 40);
            let (label, hint) = if total_for_key > 1 {
                let angle = BACKGROUND_ANGLE_VARIATIONS[idx_for_key % BACKGROUND_ANGLE_VARIATIONS.len()];
                let variant_slug = if idx_for_key == 0 {
                    base_slug
                } else {
                    format!("{base_slug}_v{}", idx_for_key + 1)
                };
                let full_hint = if group.hint.is_empty() {
                    angle.to_string()
                } else {
                    format!("{} — {angle}", group.hint)
                };
                (format!("bg_{:02}_{variant_slug}", i + 1), full_hint)
            } else {
                (format!("bg_{:02}_{base_slug}", i + 1), group.hint)
            };

            json!({
                "label": label,
                "hint": hint,
                "scene_numbers": group.scenes,
            })
        })
        .collect()
}

/// Extract `{assets: [{label, prompt}]}` into lowercase `label -> prompt`.
pub fn prompts_by_label(payload: &Value) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(arr) = payload.get("assets").and_then(Value::as_array) else {
        return map;
    };
    for raw in arr {
        let label = str_of(raw, "label");
        let prompt = str_of(raw, "prompt");
        if !label.is_empty() && !prompt.is_empty() {
            map.insert(label.to_lowercase(), prompt.to_string());
        }
    }
    map
}

const PROP_MODIFIER_STOPWORDS: &[&str] = &[
    "a", "an", "the", "my", "his", "her", "beam", "glow", "on", "in", "at", "of", "to", "with",
    "chiec", "cai", "tren", "ban", "tay", "phai", "trai", "xin",
];
const VI_PROP_TO_EN: &[(&str, &str)] = &[
    ("den pin", "flashlight"),
    ("dien thoai", "phone"),
    ("nhan bac", "silver ring"),
    ("nhan", "ring"),
    ("so tay", "notebook"),
    ("ban do", "map"),
    ("anh", "photographs"),
    ("chia khoa", "keys"),
    ("sung", "rifle"),
];
const EMPTY_PROP_VALUES: &[&str] = &["none", "null", "n/a", "na", "khong", "khong co", "-"];

fn normalize_prop_tokens(raw_prop: &str) -> (String, BTreeSet<String>) {
    let primary = raw_prop.split(',').next().unwrap_or("").trim();
    if primary.is_empty() {
        return (String::new(), BTreeSet::new());
    }
    let mut folded = fold_text(primary);
    if folded.is_empty() || EMPTY_PROP_VALUES.contains(&folded.as_str()) {
        return (String::new(), BTreeSet::new());
    }
    for (vi, en) in VI_PROP_TO_EN {
        if folded.contains(vi) {
            folded = (*en).to_string();
            break;
        }
    }
    let mut tokens: Vec<&str> = folded
        .split_whitespace()
        .filter(|w| !PROP_MODIFIER_STOPWORDS.contains(w))
        .collect();
    if tokens.is_empty() {
        tokens = folded.split_whitespace().collect();
    }
    let slug: String = tokens
        .iter()
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join("_")
        .chars()
        .take(32)
        .collect();
    let token_set: BTreeSet<String> = tokens.iter().take(4).map(|s| (*s).to_string()).collect();
    (slug, token_set)
}

#[derive(Debug, Clone)]
struct ActionGroup {
    variant: String,
    prop: String,
    tokens: BTreeSet<String>,
    rig_mode: String,
    motivations: Vec<String>,
    scenes: Vec<i64>,
}

/// Group character action/prop variants deduplicating overlapping props (PO 2026-12-18).
pub fn character_action_variants(
    acting: &Value,
    scenes: &[Value],
    characters: &[Value],
) -> BTreeMap<String, Vec<Value>> {
    let acting_rows: Vec<&Value> = acting
        .get("scenes")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter(|r| r.is_object()).collect())
        .unwrap_or_default();

    let mut char_scenes: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut scene_to_chars: HashMap<i64, Vec<String>> = HashMap::new();
    for scene in scenes {
        let Some(num) = i64_of(scene, "number").filter(|&n| n > 0) else {
            continue;
        };
        let names = if !characters.is_empty() {
            infer_subjects(scene, characters, 2)
        } else {
            let s = str_of(scene, "subject");
            if s.is_empty() {
                Vec::new()
            } else {
                vec![s.to_string()]
            }
        };
        if names.is_empty() {
            continue;
        }
        for name in &names {
            char_scenes.entry(name.clone()).or_default().push(num);
        }
        scene_to_chars.insert(num, names);
    }

    let mut result = BTreeMap::new();
    for (name, all_scene_nums) in char_scenes {
        let mut action_groups: Vec<ActionGroup> = Vec::new();
        for row in &acting_rows {
            let num = i64_of(row, "scene_number").unwrap_or(0);
            let Some(present) = scene_to_chars.get(&num) else {
                continue;
            };
            if present.first().map(String::as_str) != Some(name.as_str()) {
                continue;
            }
            let rig_mode = str_of(row, "rig_mode").to_lowercase();
            if !matches!(
                rig_mode.as_str(),
                "purposeful_prop_action" | "uncanny_horror_rig"
            ) {
                continue;
            }
            let raw_prop = str_of(row, "required_action_asset");
            let (slug, tokens) = normalize_prop_tokens(raw_prop);
            if slug.is_empty() {
                continue;
            }
            let mot = str_of(row, "motivation");
            let match_idx = action_groups.iter().position(|grp| {
                let overlap = grp.tokens.intersection(&tokens).count();
                grp.variant == slug
                    || (overlap > 0 && overlap >= grp.tokens.len().min(tokens.len()))
            });
            match match_idx {
                None => action_groups.push(ActionGroup {
                    variant: slug,
                    prop: raw_prop.split(',').next().unwrap_or("").trim().to_string(),
                    tokens,
                    rig_mode,
                    motivations: if mot.is_empty() {
                        Vec::new()
                    } else {
                        vec![mot.to_string()]
                    },
                    scenes: vec![num],
                }),
                Some(idx) => {
                    let grp = &mut action_groups[idx];
                    if !grp.scenes.contains(&num) {
                        grp.scenes.push(num);
                    }
                    if !mot.is_empty() && !grp.motivations.iter().any(|m| m == mot) {
                        grp.motivations.push(mot.to_string());
                    }
                }
            }
        }

        // Attach subtle_human scenes that mention the same prop token.
        for row in &acting_rows {
            let num = i64_of(row, "scene_number").unwrap_or(0);
            let Some(present) = scene_to_chars.get(&num) else {
                continue;
            };
            if present.first().map(String::as_str) != Some(name.as_str()) {
                continue;
            }
            let raw_prop = str_of(row, "required_action_asset");
            if raw_prop.is_empty() {
                continue;
            }
            let (slug, tokens) = normalize_prop_tokens(raw_prop);
            if tokens.is_empty() {
                continue;
            }
            for grp in &mut action_groups {
                if grp.scenes.contains(&num) {
                    continue;
                }
                let overlap = grp.tokens.intersection(&tokens).count();
                if overlap > 0
                    && (grp.variant == slug
                        || (tokens.len() == 1 && overlap == tokens.len())
                        || overlap >= grp.tokens.len().min(tokens.len()))
                {
                    grp.scenes.push(num);
                    break;
                }
            }
        }

        let action_scene_set: HashSet<i64> = action_groups
            .iter()
            .flat_map(|g| g.scenes.iter().copied())
            .collect();
        let mut sorted_all = all_scene_nums.clone();
        sorted_all.sort_unstable();
        let neutral_scenes: Vec<i64> = sorted_all
            .iter()
            .copied()
            .filter(|n| !action_scene_set.contains(n))
            .collect();

        let mut entries = vec![json!({
            "variant": "",
            "prop": "",
            "rig_mode": "subtle_human",
            "state": "Neutral composed standing/observing posture, BOTH hands completely empty (wearing only signature outfit and worn accessories; zero hand-held props).",
            "scenes": if neutral_scenes.is_empty() { sorted_all } else { neutral_scenes },
        })];

        action_groups.sort_by_key(|g| g.scenes.iter().copied().min().unwrap_or(0));
        for mut grp in action_groups {
            grp.scenes.sort_unstable();
            let mot_text = grp
                .motivations
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ");
            let state_text = if mot_text.is_empty() {
                format!(
                    "Active prop action ({}): holding ONLY '{}' with natural two-hand posture (no extra props).",
                    grp.rig_mode, grp.prop
                )
            } else {
                format!(
                    "Active prop action ({}): holding ONLY '{}' with natural two-hand posture (no extra props). Action context: {mot_text}",
                    grp.rig_mode, grp.prop
                )
            };
            entries.push(json!({
                "variant": grp.variant,
                "prop": grp.prop,
                "rig_mode": grp.rig_mode,
                "state": state_text,
                "scenes": grp.scenes,
            }));
        }
        result.insert(name, entries);
    }
    result
}

/// Group character pose/rig states from acting direction (D-151).
pub fn character_states_from_acting(
    acting: &Value,
    scenes: &[Value],
    characters: &[Value],
) -> BTreeMap<String, Vec<Value>> {
    let by_number: HashMap<i64, &Value> = scenes
        .iter()
        .filter_map(|s| i64_of(s, "number").map(|n| (n, s)))
        .collect();
    let mut variants: BTreeMap<String, HashMap<String, Value>> = BTreeMap::new();

    if let Some(rows) = acting.get("scenes").and_then(Value::as_array) {
        for row in rows.iter().filter(|r| r.is_object()) {
            let num = i64_of(row, "scene_number").unwrap_or(0);
            let Some(scene) = by_number.get(&num).copied() else {
                continue;
            };
            let raw_subject = str_of(scene, "subject");
            if raw_subject.is_empty() {
                continue;
            }
            let name = if !characters.is_empty() {
                let resolved = infer_subject(scene, characters);
                if resolved.is_empty() {
                    continue;
                }
                resolved
            } else {
                raw_subject.to_string()
            };
            let subject_type = str_of(row, "subject_type");
            let rig_mode = str_of(row, "rig_mode");
            let motivation = str_of(row, "motivation");
            let notes = str_of(row, "notes");
            let key = format!("{subject_type}|{rig_mode}|{motivation}");
            let bucket = variants.entry(name).or_default();
            let entry = bucket.entry(key.clone()).or_insert_with(|| {
                json!({
                    "key": key,
                    "subject_type": subject_type,
                    "rig_mode": rig_mode,
                    "motivation": motivation,
                    "notes": notes,
                    "scenes": [],
                })
            });
            if let Some(arr) = entry.get_mut("scenes").and_then(Value::as_array_mut) {
                arr.push(json!(num));
            }
        }
    }

    let mut out = BTreeMap::new();
    for (name, bucket) in variants {
        let mut entries: Vec<Value> = bucket.into_values().collect();
        entries.sort_by_key(|e| {
            e.get("scenes")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().filter_map(Value::as_i64).min())
                .unwrap_or(0)
        });
        out.insert(name, entries);
    }
    out
}

fn variant_state(variant: &Value) -> String {
    let mut parts = Vec::new();
    let mot = str_of(variant, "motivation");
    if !mot.is_empty() {
        parts.push(mot.to_string());
    }
    let rig = str_of(variant, "rig_mode");
    if !rig.is_empty() && rig != "none" {
        parts.push(format!("mức độ cử động: {rig}"));
    }
    let notes = str_of(variant, "notes");
    if !notes.is_empty() {
        parts.push(notes.to_string());
    }
    parts.join("; ")
}

fn prompt_writing_system(guide: &str, style_lock: &str) -> String {
    let mut parts = Vec::new();
    if !guide.is_empty() {
        parts.push(guide.to_string());
    }
    if !style_lock.is_empty() {
        parts.push(format!(
            "Exact project STYLE LOCK sentence to end every prompt with: STYLE LOCK: {style_lock}."
        ));
    }
    parts.push(
        "Write every prompt in complete, natural ENGLISH sentences. Describe only what should appear in the frame."
            .to_string(),
    );
    parts.join("\n\n")
}

fn prompt_writing_user(rules: &ImageRulesConfig, targets: &[Value], title: &str) -> String {
    let mut lines = Vec::new();
    if !title.is_empty() {
        lines.push(format!("Project: {title}"));
    }
    lines.push(String::new());
    for item in targets {
        lines.push(format!("- {}", str_of(item, "label")));
        for (key, label) in [
            ("description", "Appearance profile"),
            (
                "hint",
                "Location & scene notes (extract environment/atmosphere ONLY, omit people)",
            ),
            ("state", "Current state/pose"),
        ] {
            let val = str_of(item, key);
            if !val.is_empty() {
                lines.push(format!("  {label}: {val}"));
            }
        }
    }
    lines.push(String::new());
    lines.push(format!(
        "Return JSON matching: {}",
        rules.prompt_output_format
    ));
    lines.push(
        "— exactly one entry per bullet above, with the exact label string unchanged.".to_string(),
    );
    lines.join("\n")
}

fn active_characters_for_episode(
    characters: &[Value],
    scene_context: &[Value],
    character_states: Option<&BTreeMap<String, Vec<Value>>>,
) -> Vec<Value> {
    if characters.is_empty() || scene_context.is_empty() {
        return characters.to_vec();
    }
    let mut present = HashSet::new();
    if let Some(states) = character_states {
        for (name, variants) in states {
            if !variants.is_empty() {
                present.insert(name.trim().to_string());
            }
        }
    }
    for scene in scene_context {
        for matched in infer_subjects(scene, characters, 2) {
            present.insert(matched);
        }
    }
    characters
        .iter()
        .filter(|c| present.contains(str_of(c, "name")))
        .cloned()
        .collect()
}

fn validate_prompt_strict(prompt: &str, label: &str) -> PipelineResult<()> {
    let errors = validate_image_prompt(prompt)?;
    if !errors.is_empty() {
        let detail = errors.join("; ");
        let suffix = if label.is_empty() {
            String::new()
        } else {
            format!(" ({label})")
        };
        return Err(PipelineError::Contract(format!(
            "Prompt ảnh vi phạm luật của project{suffix}: {detail}"
        )));
    }
    Ok(())
}

async fn repair_invalid_art_prompts(
    bridge: &GeminiBridge,
    rules: &ImageRulesConfig,
    style_lock: &str,
    failing: &[Value],
    title: &str,
) -> PipelineResult<BTreeMap<String, String>> {
    if failing.is_empty() {
        return Ok(BTreeMap::new());
    }
    let bg_items: Vec<&Value> = failing
        .iter()
        .filter(|i| str_of(i, "kind") == ASSET_KIND_BACKGROUND)
        .collect();
    let char_items: Vec<&Value> = failing
        .iter()
        .filter(|i| str_of(i, "kind") == ASSET_KIND_CHARACTER)
        .collect();
    let mut repaired = BTreeMap::new();

    for (group, guide) in [
        (bg_items, rules.background_prompt_guide.as_str()),
        (char_items, rules.character_prompt_guide.as_str()),
    ] {
        if group.is_empty() {
            continue;
        }
        let system = prompt_writing_system(guide, style_lock);
        let mut lines = Vec::new();
        if !title.is_empty() {
            lines.push(format!("Project: {title}"));
        }
        lines.push(
            "Rewrite ONLY the prompts below so each passes every listed validation rule \
             while remaining a natural, cohesive, self-contained English Nano Banana 3 prompt:"
                .to_string(),
        );
        lines.push(String::new());
        for item in group {
            lines.push(format!("- {}", str_of(item, "label")));
            lines.push(format!("  Previous draft: {}", str_of(item, "prompt")));
            let errs = item
                .get("errors")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            lines.push(format!("  Validation errors to fix: {errs}"));
            let hint = str_of(item, "hint");
            if !hint.is_empty() {
                lines.push(format!("  Context: {hint}"));
            }
        }
        lines.push(String::new());
        lines.push(format!(
            "Return JSON matching: {}",
            rules.prompt_output_format
        ));

        let payload = bridge
            .generate_json(
                "make_art_set_repair",
                &lines.join("\n"),
                &system,
                Some(&ART_SET_SCHEMA),
                "",
            )
            .await?;
        repaired.extend(prompts_by_label(&payload));
    }
    Ok(repaired)
}

#[allow(clippy::too_many_arguments)]
pub async fn plan_art_set_prompts(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    characters: &[Value],
    project_id: &str,
    aspect_ratio: &str,
    image_size: &str,
    backgrounds: &[Value],
    character_states: Option<&BTreeMap<String, Vec<Value>>>,
    scene_context: &[Value],
    context: Option<&ContextPack>,
    check_library: bool,
) -> PipelineResult<Vec<Value>> {
    plan_art_set_prompts_with_library(
        bridge,
        prompts,
        title,
        characters,
        project_id,
        aspect_ratio,
        image_size,
        backgrounds,
        character_states,
        scene_context,
        context,
        check_library,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn plan_art_set_prompts_with_library(
    bridge: &GeminiBridge,
    _prompts: &ModeCPrompts,
    title: &str,
    characters: &[Value],
    project_id: &str,
    aspect_ratio: &str,
    image_size: &str,
    backgrounds: &[Value],
    character_states: Option<&BTreeMap<String, Vec<Value>>>,
    scene_context: &[Value],
    context: Option<&ContextPack>,
    check_library: bool,
    library_root: Option<&Path>,
) -> PipelineResult<Vec<Value>> {
    let rules = load_config(None)?.image_rules;
    let style_lock = context
        .map(|c| c.art_direction.style_lock.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(rules.style_lock.as_str())
        .to_string();
    let eff_size = if image_size.trim().is_empty() {
        DEFAULT_IMAGE_SIZE
    } else {
        image_size.trim()
    };

    let by_number: HashMap<i64, &Value> = scene_context
        .iter()
        .filter_map(|s| i64_of(s, "number").map(|n| (n, s)))
        .collect();
    let mut bg_targets = Vec::new();
    for item in backgrounds {
        let label = str_of(item, "label");
        if label.is_empty() {
            continue;
        }
        let scene_numbers: Vec<i64> = item
            .get("scene_numbers")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let mut hint_parts = Vec::new();
        let place = str_of(item, "hint");
        if !place.is_empty() {
            hint_parts.push(place.to_string());
        }
        for n in scene_numbers.iter().take(2) {
            if let Some(sc) = by_number.get(n) {
                let vd = str_of(sc, "visual_description");
                if !vd.is_empty() {
                    hint_parts.push(vd.to_string());
                }
            }
        }
        let scenes_str = scene_numbers
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        bg_targets.push(json!({
            "kind": ASSET_KIND_BACKGROUND,
            "label": label,
            "hint": hint_parts.join(" | "),
            "scenes": scenes_str,
        }));
    }

    let active_chars = active_characters_for_episode(characters, scene_context, character_states);
    let mut char_targets = Vec::new();
    for character in active_chars {
        let name = str_of(&character, "name");
        if name.is_empty() {
            continue;
        }
        let description = str_of(&character, "profile");
        let variants = character_states
            .and_then(|m| m.get(name))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !variants.is_empty() && variants.iter().any(|v| v.get("variant").is_some()) {
            for v in variants {
                let v_slug = str_of(v, "variant");
                let label = if v_slug.is_empty() {
                    name.to_string()
                } else {
                    format!("{name}__{v_slug}")
                };
                let state = {
                    let s = str_of(v, "state");
                    if s.is_empty() {
                        variant_state(v)
                    } else {
                        s.to_string()
                    }
                };
                let v_scenes = v
                    .get("scenes")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_i64)
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                char_targets.push(json!({
                    "kind": ASSET_KIND_CHARACTER,
                    "label": label,
                    "description": description,
                    "state": state,
                    "variant": v_slug,
                    "scenes": v_scenes,
                }));
            }
        } else {
            let state = variants
                .first()
                .map(variant_state)
                .unwrap_or_else(|| {
                    "Neutral composed standing/observing posture, BOTH hands completely empty (wearing only signature outfit and worn accessories; zero hand-held props)."
                        .to_string()
                });
            char_targets.push(json!({
                "kind": ASSET_KIND_CHARACTER,
                "label": name,
                "description": description,
                "state": state,
                "variant": "",
                "scenes": "",
            }));
        }
    }

    let has_library = check_library
        && !project_id.is_empty()
        && !list_library(project_id, Some("background"), library_root).is_empty();

    let bg_prompts = if !bg_targets.is_empty() {
        let sys = prompt_writing_system(&rules.background_prompt_guide, &style_lock);
        let mut merged = BTreeMap::new();
        for chunk in bg_targets.chunks(12) {
            let user = prompt_writing_user(&rules, chunk, title);
            let payload = bridge
                .generate_json(
                    "make_art_set_background",
                    &user,
                    &sys,
                    Some(&ART_SET_SCHEMA),
                    "",
                )
                .await?;
            merged.extend(prompts_by_label(&payload));
        }
        merged
    } else {
        BTreeMap::new()
    };

    let char_prompts = if !char_targets.is_empty() {
        let sys = prompt_writing_system(&rules.character_prompt_guide, &style_lock);
        let user = prompt_writing_user(&rules, &char_targets, title);
        let payload = bridge
            .generate_json(
                "make_art_set_character",
                &user,
                &sys,
                Some(&ART_SET_SCHEMA),
                "",
            )
            .await?;
        prompts_by_label(&payload)
    } else {
        BTreeMap::new()
    };

    let mut plan: Vec<Value> = Vec::new();
    let mut failing: Vec<Value> = Vec::new();
    let mut used_library_bg_paths: HashSet<PathBuf> = HashSet::new();
    for item in bg_targets.into_iter().chain(char_targets.into_iter()) {
        let kind = str_of(&item, "kind").to_string();
        let label = str_of(&item, "label").to_string();
        let base_label = if kind == ASSET_KIND_CHARACTER {
            label.split("__").next().unwrap_or(&label).to_string()
        } else {
            label.clone()
        };
        let asset_key = scene_asset_key(&kind, &label);
        let filename = asset_filename(&kind, &label);
        let background = if asset_background_is_transparent(&kind) {
            "transparent"
        } else {
            "opaque"
        };

        if kind == ASSET_KIND_BACKGROUND && has_library {
            let is_split_variant = label.contains("_v")
                && label
                    .rsplit("_v")
                    .next()
                    .is_some_and(|tail| !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()));
            let needle = {
                let h = str_of(&item, "hint");
                if h.is_empty() {
                    &label
                } else {
                    h
                }
            };
            let lib_match = if is_split_variant {
                find_by_label(project_id, &label, Some("background"), library_root)
            } else {
                find_by_label(project_id, &label, Some("background"), library_root)
                    .or_else(|| find_by_prompt_hint(project_id, needle, "background", library_root))
            };
            if let Some(existing) = lib_match.filter(|e| !used_library_bg_paths.contains(&e.path)) {
                used_library_bg_paths.insert(existing.path.clone());
                plan.push(json!({
                    "kind": kind,
                    "label": label,
                    "base_label": base_label,
                    "key": asset_key,
                    "filename": filename,
                    "prompt": existing.prompt,
                    "aspect_ratio": aspect_ratio,
                    "image_size": eff_size,
                    "background": background,
                    "reused": true,
                    "library_path": existing.path.to_string_lossy(),
                    "scenes": str_of(&item, "scenes"),
                    "hint": str_of(&item, "hint"),
                    "variant": str_of(&item, "variant"),
                }));
                continue;
            }
        }

        let prompt = if kind == ASSET_KIND_BACKGROUND {
            bg_prompts.get(&label.to_lowercase())
        } else {
            char_prompts.get(&label.to_lowercase())
        }
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

        let entry = json!({
            "kind": kind,
            "label": label,
            "base_label": base_label,
            "key": asset_key,
            "filename": filename,
            "prompt": prompt,
            "aspect_ratio": aspect_ratio,
            "image_size": eff_size,
            "background": background,
            "reused": false,
            "library_path": "",
            "scenes": str_of(&item, "scenes"),
            "hint": str_of(&item, "hint"),
            "variant": str_of(&item, "variant"),
        });
        let errors = if prompt.is_empty() {
            vec!["LLM returned an empty prompt.".to_string()]
        } else {
            validate_image_prompt(&prompt)?
        };
        if !errors.is_empty() {
            let ctx_hint = {
                let h = str_of(&item, "hint");
                if h.is_empty() {
                    str_of(&item, "description")
                } else {
                    h
                }
            };
            failing.push(json!({
                "kind": kind,
                "label": label,
                "prompt": prompt,
                "errors": errors,
                "hint": ctx_hint,
            }));
        }
        plan.push(entry);
    }

    if !failing.is_empty() {
        let repaired =
            repair_invalid_art_prompts(bridge, &rules, &style_lock, &failing, title).await?;
        for entry in &mut plan {
            if entry.get("reused").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let lbl = str_of(entry, "label").to_lowercase();
            if let Some(rep) = repaired.get(&lbl).filter(|s| !s.trim().is_empty()) {
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("prompt".to_string(), json!(rep.trim()));
                }
            }
        }
    }

    for entry in &plan {
        if entry.get("reused").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        validate_prompt_strict(str_of(entry, "prompt"), str_of(entry, "label"))?;
    }
    Ok(plan)
}

#[allow(clippy::too_many_arguments)]
pub async fn make_art_set(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    brand_bible: &str,
    characters: &[Value],
    assets_dir: &Path,
    repository: Option<&studio_db::StudioRepository>,
    episode_id: &str,
    project_id: &str,
    image_model: &str,
    aspect_ratio: &str,
    image_size: &str,
    backgrounds: &[Value],
    character_states: Option<&BTreeMap<String, Vec<Value>>>,
    scene_context: &[Value],
    context: Option<&ContextPack>,
    prompt_plan: Option<&[Value]>,
) -> PipelineResult<Vec<Value>> {
    make_art_set_with_library(
        bridge,
        prompts,
        title,
        brand_bible,
        characters,
        assets_dir,
        repository,
        episode_id,
        project_id,
        image_model,
        aspect_ratio,
        image_size,
        backgrounds,
        character_states,
        scene_context,
        context,
        prompt_plan,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn make_art_set_with_library(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    title: &str,
    _brand_bible: &str,
    characters: &[Value],
    assets_dir: &Path,
    repository: Option<&studio_db::StudioRepository>,
    episode_id: &str,
    project_id: &str,
    image_model: &str,
    aspect_ratio: &str,
    image_size: &str,
    backgrounds: &[Value],
    character_states: Option<&BTreeMap<String, Vec<Value>>>,
    scene_context: &[Value],
    context: Option<&ContextPack>,
    prompt_plan: Option<&[Value]>,
    library_root: Option<&Path>,
) -> PipelineResult<Vec<Value>> {
    let eff_ratio = if aspect_ratio.trim().is_empty() {
        DEFAULT_ASPECT_RATIO
    } else {
        aspect_ratio.trim()
    };
    let eff_size = if image_size.trim().is_empty() {
        DEFAULT_IMAGE_SIZE
    } else {
        image_size.trim()
    };

    let planned = match prompt_plan {
        Some(p) => p.to_vec(),
        None => {
            plan_art_set_prompts_with_library(
                bridge,
                prompts,
                title,
                characters,
                project_id,
                eff_ratio,
                eff_size,
                backgrounds,
                character_states,
                scene_context,
                context,
                repository.is_some() && !project_id.is_empty(),
                library_root,
            )
            .await?
        }
    };

    struct PendingArtRender {
        slot_idx: usize,
        kind: String,
        label: String,
        base_label: String,
        asset_key: String,
        filename: String,
        prompt: String,
        variant: String,
        background: String,
        ar: String,
        sz: String,
        target_path: PathBuf,
    }

    let env_c = std::env::var("NIGHTMARE_MODE_C_IMAGE_CONCURRENCY").ok();
    let concurrency = resolve_mode_c_image_concurrency(env_c.as_deref());

    let mut created_slots: Vec<Option<Value>> = Vec::with_capacity(planned.len());
    let mut to_render: Vec<PendingArtRender> = Vec::new();
    for entry in planned {
        let kind = {
            let k = str_of(&entry, "kind");
            if k.is_empty() {
                ASSET_KIND_BACKGROUND
            } else {
                k
            }
        }
        .to_string();
        let label = str_of(&entry, "label").to_string();
        if label.is_empty() {
            continue;
        }
        let base_label = {
            let b = str_of(&entry, "base_label");
            if !b.is_empty() {
                b.to_string()
            } else if kind == ASSET_KIND_CHARACTER {
                label.split("__").next().unwrap_or(&label).to_string()
            } else {
                label.clone()
            }
        };
        let asset_key = {
            let k = str_of(&entry, "key");
            if k.is_empty() {
                scene_asset_key(&kind, &label)
            } else {
                k.to_string()
            }
        };
        let filename = {
            let f = str_of(&entry, "filename");
            if f.is_empty() {
                asset_filename(&kind, &label)
            } else {
                f.to_string()
            }
        };
        let prompt = str_of(&entry, "prompt").to_string();
        let variant = str_of(&entry, "variant").to_string();
        let reused = entry
            .get("reused")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let library_path = str_of(&entry, "library_path");

        if reused && !library_path.is_empty() {
            let existing = Path::new(library_path);
            let local_path = assets_dir.join(&filename);
            if let Some(parent) = local_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            if existing.is_file() {
                let src_canon =
                    fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
                let dst_canon =
                    fs::canonicalize(&local_path).unwrap_or_else(|_| local_path.clone());
                if src_canon != dst_canon {
                    fs::copy(existing, &local_path)?;
                }
            }
            let mut rec = json!({
                "kind": kind,
                "label": label,
                "prompt": prompt,
                "path": local_path.to_string_lossy(),
                "filename": filename,
                "key": asset_key,
                "reused": true,
            });
            if let Some(repo) = repository {
                if !episode_id.is_empty() {
                    let meta = json!({
                        "asset_key": asset_key,
                        "variant": variant,
                        "source": "library",
                        "library_path": library_path,
                    });
                    let saved = repo.upsert_asset(
                        episode_id,
                        &kind,
                        &base_label,
                        &local_path.to_string_lossy(),
                        None,
                        &prompt,
                        "ready",
                        Some(&meta),
                    )?;
                    if let Some(obj) = rec.as_object_mut() {
                        obj.insert("id".to_string(), json!(str_of(&saved, "id")));
                    }
                }
            }
            created_slots.push(Some(rec));
            continue;
        }

        let target_path = assets_dir.join(&filename);
        let cached_size = fs::metadata(&target_path).map(|m| m.len()).unwrap_or(0);
        if target_path.is_file() && cached_size > 0 {
            let mut rec = json!({
                "kind": kind,
                "label": label,
                "prompt": prompt,
                "path": target_path.to_string_lossy(),
                "filename": filename,
                "key": asset_key,
                "reused": true,
            });
            if let Some(repo) = repository {
                if !episode_id.is_empty() {
                    let meta = json!({
                        "asset_key": asset_key,
                        "base_label": base_label,
                        "variant": variant,
                        "source": "gemini_cached",
                        "model": image_model,
                    });
                    let saved = repo.upsert_asset(
                        episode_id,
                        &kind,
                        &label,
                        &target_path.to_string_lossy(),
                        None,
                        &prompt,
                        "ready",
                        Some(&meta),
                    )?;
                    if let Some(obj) = rec.as_object_mut() {
                        obj.insert("id".to_string(), json!(str_of(&saved, "id")));
                    }
                }
            }
            created_slots.push(Some(rec));
            continue;
        }

        validate_prompt_strict(&prompt, &label)?;
        let background = {
            let b = str_of(&entry, "background");
            if !b.is_empty() {
                b
            } else if asset_background_is_transparent(&kind) {
                "transparent"
            } else {
                "opaque"
            }
        }
        .to_string();
        let ar = {
            let a = str_of(&entry, "aspect_ratio");
            if a.is_empty() {
                eff_ratio
            } else {
                a
            }
        }
        .to_string();
        let sz = {
            let s = str_of(&entry, "image_size");
            if s.is_empty() {
                eff_size
            } else {
                s
            }
        }
        .to_string();
        let slot_idx = created_slots.len();
        created_slots.push(None);
        to_render.push(PendingArtRender {
            slot_idx,
            kind,
            label,
            base_label,
            asset_key,
            filename,
            prompt,
            variant,
            background,
            ar,
            sz,
            target_path,
        });
    }

    for wave in to_render.chunks(concurrency) {
        let wave_results = futures::future::join_all(wave.iter().map(|item| {
            bridge.generate_image(
                "make_art_set",
                &item.prompt,
                image_model,
                &item.ar,
                &item.sz,
                &item.background,
            )
        }))
        .await;
        for (item, result) in wave.iter().zip(wave_results) {
            let bytes = result?;
            let saved_path = write_png(&item.target_path, &bytes)?;
            let mut rec = json!({
                "kind": item.kind,
                "label": item.label,
                "prompt": item.prompt,
                "path": saved_path.to_string_lossy(),
                "filename": item.filename,
                "key": item.asset_key,
            });
            if let Some(repo) = repository {
                if !episode_id.is_empty() {
                    let meta = json!({
                        "asset_key": item.asset_key,
                        "base_label": item.base_label,
                        "variant": item.variant,
                        "source": "gemini",
                        "model": image_model,
                    });
                    let saved = repo.upsert_asset(
                        episode_id,
                        &item.kind,
                        &item.label,
                        &saved_path.to_string_lossy(),
                        None,
                        &item.prompt,
                        "ready",
                        Some(&meta),
                    )?;
                    if let Some(obj) = rec.as_object_mut() {
                        obj.insert("id".to_string(), json!(str_of(&saved, "id")));
                    }
                }
            }
            if !project_id.is_empty() {
                if let Ok(lib_entry) = save_to_library(
                    project_id,
                    &item.kind,
                    &item.label,
                    &saved_path,
                    &item.prompt,
                    episode_id,
                    library_root,
                ) {
                    if let Some(obj) = rec.as_object_mut() {
                        obj.insert("library_key".to_string(), json!(lib_entry.key()));
                    }
                }
            }
            created_slots[item.slot_idx] = Some(rec);
        }
    }
    let created: Vec<Value> = created_slots.into_iter().flatten().collect();
    Ok(created)
}

// ---------------------------------------------------------------------------
// Step ⑥: code-selected assets & scene specs (0 ghost keys, D-153)
// ---------------------------------------------------------------------------

/// Select real assets from `asset_paths` for a scene (never returns ghost keys).
pub fn build_scene_assets(
    scene: &Value,
    backgrounds: &[Value],
    asset_paths: &BTreeMap<String, String>,
    characters: &[Value],
    character_variants: Option<&BTreeMap<String, Vec<Value>>>,
    acting_row: Option<&Value>,
) -> BTreeMap<String, String> {
    let mut chosen = BTreeMap::new();
    if asset_paths.is_empty() {
        return chosen;
    }

    let number = i64_of(scene, "number").unwrap_or(0);
    let mut bg_key = String::new();
    for cluster in backgrounds {
        let hit = cluster
            .get("scene_numbers")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|n| n.as_i64() == Some(number)));
        if hit {
            bg_key = scene_asset_key(ASSET_KIND_BACKGROUND, str_of(cluster, "label"));
            break;
        }
    }
    if bg_key.is_empty() || !asset_paths.contains_key(&bg_key) {
        let prefix = format!("{ASSET_KIND_BACKGROUND}_");
        bg_key = asset_paths
            .keys()
            .find(|k| k.starts_with(&prefix))
            .cloned()
            .unwrap_or_default();
    }
    if !bg_key.is_empty() {
        chosen.insert("background".to_string(), bg_key);
    }

    let resolve_char_key = |char_name: &str| -> String {
        let base_key = scene_asset_key(ASSET_KIND_CHARACTER, char_name);
        let mut variant_key = String::new();
        if let Some(vars) = character_variants.and_then(|m| m.get(char_name)) {
            for entry in vars {
                let v_slug = str_of(entry, "variant");
                if v_slug.is_empty() {
                    continue;
                }
                let in_scenes = entry
                    .get("scenes")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|n| n.as_i64() == Some(number)));
                if !in_scenes {
                    continue;
                }
                let cand = scene_asset_key(ASSET_KIND_CHARACTER, &format!("{char_name}__{v_slug}"));
                if asset_paths.contains_key(&cand) {
                    variant_key = cand;
                    break;
                }
                let v_tokens: HashSet<&str> = v_slug.split('_').filter(|t| t.len() >= 3).collect();
                let prefix = format!("{base_key}_");
                let mut best_key = String::new();
                let mut best_score = 0usize;
                for key in asset_paths.keys() {
                    if let Some(rest) = key.strip_prefix(&prefix) {
                        let k_tokens: HashSet<&str> =
                            rest.split('_').filter(|t| t.len() >= 3).collect();
                        let score = v_tokens.intersection(&k_tokens).count();
                        if score > best_score {
                            best_score = score;
                            best_key = key.clone();
                        }
                    }
                }
                if !best_key.is_empty() {
                    variant_key = best_key;
                    break;
                }
            }
        }
        let target = if variant_key.is_empty() {
            base_key
        } else {
            variant_key
        };
        if asset_paths.contains_key(&target) {
            return target;
        }
        let folded_name = fold_text(char_name);
        let prefix = format!("{ASSET_KIND_CHARACTER}_");
        for key in asset_paths.keys() {
            if let Some(rest) = key.strip_prefix(&prefix) {
                let cand = fold_text(&rest.replace('_', " "));
                if !cand.is_empty() && folded_name.contains(&cand) {
                    return key.clone();
                }
            }
        }
        String::new()
    };

    let subject_raw = str_of(scene, "subject");
    let matched_subjects: Vec<String> = if !subject_raw.is_empty() && !characters.is_empty() {
        infer_subjects(scene, characters, 2)
    } else if !subject_raw.is_empty() {
        vec![subject_raw.to_string()]
    } else {
        Vec::new()
    };

    let mut resolved_keys = Vec::new();
    for char_name in matched_subjects {
        let key = resolve_char_key(&char_name);
        if !key.is_empty() && !resolved_keys.contains(&key) {
            resolved_keys.push(key);
        }
    }
    if let Some(first) = resolved_keys.first() {
        chosen.insert("character".to_string(), first.clone());
    }
    if let Some(second) = resolved_keys.get(1) {
        chosen.insert("character_secondary".to_string(), second.clone());
    }

    if let Some(row) = acting_row {
        let a_rig = str_of(row, "rig_mode").to_lowercase();
        let a_subj = str_of(row, "subject_type").to_lowercase();
        if a_rig == "uncanny_horror_rig" || a_subj == "entity" {
            let mut entity_key = String::new();
            for ch in characters {
                if str_of(ch, "role").eq_ignore_ascii_case("entity") {
                    let cand = resolve_char_key(str_of(ch, "name"));
                    if !cand.is_empty() {
                        entity_key = cand;
                        break;
                    }
                }
            }
            if !entity_key.is_empty() && !chosen.values().any(|v| v == &entity_key) {
                if !chosen.contains_key("character") {
                    chosen.insert("character".to_string(), entity_key);
                } else {
                    chosen.insert("character_secondary".to_string(), entity_key);
                }
            }
        }
    }
    chosen
}

#[allow(clippy::too_many_arguments)]
pub fn build_scene_spec_direct(
    scene: &Value,
    backgrounds: &[Value],
    asset_paths: &BTreeMap<String, String>,
    characters: &[Value],
    acting_row: Option<&Value>,
    character_variants: Option<&BTreeMap<String, Vec<Value>>>,
    duration_seconds: f64,
    prev_background_key: &str,
) -> Value {
    let scene_number = i64_of(scene, "number")
        .or_else(|| i64_of(scene, "scene_number"))
        .unwrap_or(1)
        .max(1);
    let chosen = build_scene_assets(
        scene,
        backgrounds,
        asset_paths,
        characters,
        character_variants,
        acting_row,
    );
    let variables = framing_variables(
        scene,
        acting_row,
        scene_number,
        &chosen,
        characters,
        prev_background_key,
    );
    let clamped_dur = if duration_seconds.is_finite() {
        duration_seconds.clamp(1.0, MAX_CLIP_DURATION_SECONDS)
    } else {
        5.0
    };
    json!({
        "scene_number": scene_number,
        "template": DEFAULT_SCENE_TEMPLATE,
        "duration_seconds": round_n(clamped_dur, 3),
        "assets": chosen,
        "variables": variables,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn make_scene_specs(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    scene: &Value,
    asset_paths: &BTreeMap<String, String>,
    templates: &[String],
    duration_seconds: f64,
    context: Option<&ContextPack>,
    backgrounds: &[Value],
    characters: &[Value],
) -> PipelineResult<Value> {
    let available = if asset_paths.is_empty() {
        "- chưa có".to_string()
    } else {
        asset_paths
            .iter()
            .map(|(k, p)| format!("- {k} → {p}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let tpl_list = if templates.is_empty() {
        DEFAULT_SCENE_TEMPLATE.to_string()
    } else {
        templates.join(", ")
    };
    let shot = {
        let s = str_of(scene, "shot");
        if s.is_empty() {
            str_of(scene, "shot_type")
        } else {
            s
        }
    };
    let scene_num_str = i64_of(scene, "number").unwrap_or(1).to_string();
    let system = context
        .map(|c| c.system_for("make_scene_specs", false))
        .unwrap_or_else(|| prompts.system("make_scene_specs"));
    let rendered = prompts.render(
        "make_scene_specs",
        &[
            ("scene_number", &scene_num_str),
            ("narration", str_of(scene, "narration")),
            ("visual_description", str_of(scene, "visual_description")),
            ("shot", shot),
            ("available_assets", &available),
            ("templates", &tpl_list),
        ],
    )?;
    let payload = bridge
        .generate_json(
            "make_scene_specs",
            &rendered,
            &system,
            Some(&SCENE_SPEC_SCHEMA),
            "",
        )
        .await?;
    let raw_spec = payload
        .get("specs")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            PipelineError::Contract("make_scene_specs returned no specs.".to_string())
        })?;

    let mut chosen = build_scene_assets(scene, backgrounds, asset_paths, characters, None, None);
    if let Some(llm_assets) = raw_spec.get("assets").and_then(Value::as_object) {
        for (layer, key_val) in llm_assets {
            let key = key_val.as_str().unwrap_or("").trim();
            if key.is_empty() || !asset_paths.contains_key(key) {
                continue;
            }
            if REQUIRED_LAYERS.contains(&layer.as_str()) {
                continue;
            }
            chosen
                .entry(layer.clone())
                .or_insert_with(|| key.to_string());
        }
    }

    let variables = merge_scene_variables(raw_spec.get("variables"));
    let clamped_dur = if duration_seconds.is_finite() {
        duration_seconds.clamp(1.0, MAX_CLIP_DURATION_SECONDS)
    } else {
        5.0
    };
    Ok(json!({
        "scene_number": i64_of(scene, "number").unwrap_or(1).max(1),
        "template": DEFAULT_SCENE_TEMPLATE,
        "duration_seconds": round_n(clamped_dur, 3),
        "assets": chosen,
        "variables": variables,
    }))
}

fn entity_asset_keys(characters: &[Value]) -> HashSet<String> {
    let mut keys = HashSet::new();
    for ch in characters {
        let name = str_of(ch, "name");
        if name.is_empty() {
            continue;
        }
        let role = str_of(ch, "role").to_lowercase();
        let folded = fold_text(name);
        let is_entity = role == "entity"
            || [
                "entity",
                "ghost",
                "monster",
                "creature",
                "shadow",
                "stalker",
                "apparition",
                "wraith",
            ]
            .iter()
            .any(|tok| folded.contains(tok));
        if is_entity {
            keys.insert(scene_asset_key(ASSET_KIND_CHARACTER, name));
        }
    }
    keys
}

fn resolve_acting_directives(
    acting_row: Option<&Value>,
    chosen_assets: &BTreeMap<String, String>,
    characters: &[Value],
    prev_background_key: &str,
) -> BTreeMap<&'static str, String> {
    let rig_mode = acting_row
        .map(|r| str_of(r, "rig_mode").to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if chosen_assets.contains_key("character") {
                "subtle_human".to_string()
            } else {
                "none".to_string()
            }
        });
    let subject_type = acting_row
        .map(|r| str_of(r, "subject_type").to_lowercase())
        .unwrap_or_default();
    let joints: HashSet<String> = acting_row
        .and_then(|r| r.get("active_joints"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let hint_folded = acting_row
        .map(|r| fold_text(str_of(r, "template_hint")))
        .unwrap_or_default();

    let entities = entity_asset_keys(characters);
    let primary_key = chosen_assets
        .get("character")
        .map(String::as_str)
        .unwrap_or("");
    let secondary_key = chosen_assets
        .get("character_secondary")
        .map(String::as_str)
        .unwrap_or("");
    let entity_layer = if !primary_key.is_empty() && entities.contains(primary_key) {
        "primary"
    } else if !secondary_key.is_empty() && entities.contains(secondary_key) {
        "secondary"
    } else {
        "none"
    };

    let raw_tension = acting_row
        .map(|r| str_of(r, "tension_level").to_lowercase())
        .unwrap_or_default();
    let tension = match raw_tension.as_str() {
        "calm" | "uneasy" | "dread" | "climax" => raw_tension.as_str(),
        _ if rig_mode == "uncanny_horror_rig" || subject_type == "entity" => "dread",
        _ if rig_mode == "purposeful_prop_action" => "uneasy",
        _ => "calm",
    };

    let wants_flashlight_sweep = joints.contains("prop_beam")
        || (hint_folded.contains("flashlight")
            && ["sweep", "pov", "intersecting"]
                .iter()
                .any(|t| hint_folded.contains(t)));
    let fx_mode = if wants_flashlight_sweep {
        "flashlight_sweep"
    } else if tension == "climax" {
        "climax_strobe"
    } else if rig_mode == "uncanny_horror_rig" || tension == "dread" {
        "dread_pulse"
    } else {
        "ambient"
    };

    let curr_bg = chosen_assets
        .get("background")
        .map(String::as_str)
        .unwrap_or("");
    let same_bg = !prev_background_key.is_empty() && prev_background_key == curr_bg;

    let raw_cam = acting_row
        .map(|r| str_of(r, "camera_motion").to_lowercase())
        .unwrap_or_default();
    let mut camera_motion = match raw_cam.as_str() {
        "static" | "slow_drift" | "slow_push" | "handheld_shake" | "jolt" => raw_cam.as_str(),
        _ if rig_mode == "uncanny_horror_rig" || subject_type == "entity" => {
            if wants_flashlight_sweep || joints.contains("full_body_warp") {
                "jolt"
            } else {
                "handheld_shake"
            }
        }
        _ if tension == "climax" => "handheld_shake",
        _ if hint_folded.contains("handheld") || hint_folded.contains("shake") => "handheld_shake",
        _ if ["static", "tinh", "giu khung", "minimal"]
            .iter()
            .any(|t| hint_folded.contains(t)) =>
        {
            "static"
        }
        _ if ["push in", "push-in", "tien vao"]
            .iter()
            .any(|t| hint_folded.contains(t)) =>
        {
            "slow_push"
        }
        _ if ["tracking", "montage", "aerial", "pan"]
            .iter()
            .any(|t| hint_folded.contains(t)) =>
        {
            "slow_drift"
        }
        _ => "static",
    };

    if same_bg && matches!(camera_motion, "slow_push" | "slow_drift") {
        camera_motion = "static";
    }

    let mut out = BTreeMap::new();
    out.insert("camera_motion", camera_motion.to_string());
    out.insert("rig_mode", rig_mode);
    out.insert("fx_mode", fx_mode.to_string());
    out.insert("tension_level", tension.to_string());
    out.insert("entity_layer", entity_layer.to_string());
    out
}

fn framing_variables(
    scene: &Value,
    acting_row: Option<&Value>,
    scene_number: i64,
    chosen_assets: &BTreeMap<String, String>,
    characters: &[Value],
    prev_background_key: &str,
) -> Map<String, Value> {
    let shot_raw = {
        let s = str_of(scene, "shot_type");
        if s.is_empty() {
            str_of(scene, "shot")
        } else {
            s
        }
    };
    let shot = fold_text(shot_raw);
    let env_folded = fold_text(str_of(scene, "environment"));

    let (mut height_pct, align, mut base_offset_pct) =
        if ["extreme close", "close up", "closeup", "can canh"]
            .iter()
            .any(|t| shot.contains(t))
        {
            (128, "center", 24)
        } else if ["medium close", "trung can"]
            .iter()
            .any(|t| shot.contains(t))
        {
            (
                116,
                if scene_number % 2 == 0 {
                    "flex-start"
                } else {
                    "flex-end"
                },
                17,
            )
        } else if ["wide", "establishing", "long", "toan canh"]
            .iter()
            .any(|t| shot.contains(t))
        {
            (
                98,
                if scene_number % 2 == 0 {
                    "flex-end"
                } else {
                    "flex-start"
                },
                4,
            )
        } else {
            let aligns = ["flex-end", "flex-start", "center"];
            (108, aligns[(scene_number.max(0) as usize) % 3], 11)
        };

    let directives =
        resolve_acting_directives(acting_row, chosen_assets, characters, prev_background_key);
    let opacity = if directives.get("entity_layer").map(String::as_str) == Some("primary") {
        "0.90"
    } else {
        "0.97"
    };
    let secondary_align = if align != "flex-start" {
        "flex-start"
    } else {
        "flex-end"
    };
    let in_car = ["inside car", "car interior", "trong xe"]
        .iter()
        .any(|t| env_folded.contains(t));
    if in_car {
        height_pct = height_pct.max(126);
        base_offset_pct = 24;
    }
    let secondary_height_pct = if in_car { 120 } else { 104 };

    let mut vars = Map::new();
    vars.insert("char_height".to_string(), json!(format!("{height_pct}%")));
    vars.insert("char_align".to_string(), json!(align));
    vars.insert("char_opacity".to_string(), json!(opacity));
    vars.insert(
        "char_offset_y".to_string(),
        json!(format!("{base_offset_pct}%")),
    );
    vars.insert(
        "char_secondary_height".to_string(),
        json!(format!("{secondary_height_pct}%")),
    );
    vars.insert("char_secondary_align".to_string(), json!(secondary_align));
    vars.insert("char_secondary_opacity".to_string(), json!("0.94"));
    for (k, v) in directives {
        vars.insert(k.to_string(), json!(v));
    }
    vars
}

fn merge_scene_variables(raw: Option<&Value>) -> Map<String, Value> {
    let mut vars = Map::new();
    if let Some(obj) = raw.and_then(Value::as_object) {
        for (k, v) in obj {
            if !v.is_null() && v.as_str() != Some("") {
                vars.insert(k.clone(), v.clone());
            }
        }
    }
    vars.entry("char_height".to_string())
        .or_insert_with(|| json!("92%"));
    vars.entry("char_align".to_string())
        .or_insert_with(|| json!("flex-end"));
    vars.entry("char_opacity".to_string())
        .or_insert_with(|| json!("0.97"));
    vars.entry("char_offset_y".to_string())
        .or_insert_with(|| json!("0%"));
    vars.entry("camera_motion".to_string())
        .or_insert_with(|| json!("static"));
    vars.entry("rig_mode".to_string())
        .or_insert_with(|| json!("subtle_human"));
    vars.entry("fx_mode".to_string())
        .or_insert_with(|| json!("ambient"));
    vars.entry("tension_level".to_string())
        .or_insert_with(|| json!("calm"));
    vars.entry("entity_layer".to_string())
        .or_insert_with(|| json!("none"));
    vars
}

// ---------------------------------------------------------------------------
// Step ⑦: render_clips
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn render_clips(
    scenes: &[Value],
    specs: &BTreeMap<i64, Value>,
    starting_frames: &BTreeMap<i64, String>,
    output_dir: &Path,
    assets_root: &Path,
    asset_paths: &BTreeMap<String, String>,
    renderer: Option<&dyn ModeBRenderer>,
) -> PipelineResult<Vec<Value>> {
    let default_renderer = HyperFramesRenderer::default();
    let active_renderer = renderer.unwrap_or(&default_renderer);

    let mut missing = Vec::new();
    for scene in scenes {
        let num = i64_of(scene, "number").unwrap_or(0);
        if !specs.contains_key(&num) {
            missing.push(num);
        }
    }
    if !missing.is_empty() {
        missing.sort_unstable();
        return Err(PipelineError::MissingSpec(format!(
            "Mode C render thiếu scene spec cho scene {missing:?}."
        )));
    }

    let tpl_root = templates_dir();
    let mut slots: Vec<Option<Value>> = vec![None; scenes.len()];
    let mut pending_indices: Vec<usize> = Vec::new();
    let mut pending_meta: Vec<(i64, String)> = Vec::new();
    let mut pending_inputs: Vec<BatchSceneInput> = Vec::new();

    for (idx, scene) in scenes.iter().enumerate() {
        let num = i64_of(scene, "number").unwrap_or(0);
        let video_path = output_dir.join("clips").join(format!("scene-{num:03}.mp4"));
        let existing_size = fs::metadata(&video_path).map(|m| m.len()).unwrap_or(0);
        if video_path.is_file() && existing_size > 0 {
            slots[idx] = Some(json!({
                "scene_number": num,
                "path": video_path.to_string_lossy(),
                "reused": true,
            }));
            continue;
        }

        let raw_spec = specs.get(&num).ok_or_else(|| {
            PipelineError::MissingSpec(format!("Mode C render thiếu scene spec cho scene {num}."))
        })?;
        let inner = raw_spec
            .get("spec")
            .filter(|v| v.is_object())
            .unwrap_or(raw_spec);
        let mut spec_obj = inner.as_object().cloned().unwrap_or_default();
        if spec_obj
            .get("template")
            .and_then(Value::as_str)
            .map(str::is_empty)
            .unwrap_or(true)
        {
            let fallback_tpl = str_of(raw_spec, "template");
            if !fallback_tpl.is_empty() {
                spec_obj.insert("template".to_string(), json!(fallback_tpl));
            }
        }
        spec_obj
            .entry("scene_number".to_string())
            .or_insert_with(|| json!(num));
        if !spec_obj.contains_key("duration_seconds") {
            let d = f64_of(scene, "target_duration_seconds")
                .unwrap_or(5.0)
                .clamp(1.0, MAX_CLIP_DURATION_SECONDS);
            spec_obj.insert("duration_seconds".to_string(), json!(d));
        }

        let mut resolved_assets = Map::new();
        if let Some(raw_assets) = spec_obj.get("assets").and_then(Value::as_object) {
            for (layer, r) in raw_assets {
                let ref_str = r.as_str().unwrap_or("").trim();
                let mapped = asset_paths
                    .get(ref_str)
                    .map(String::as_str)
                    .unwrap_or(ref_str);
                resolved_assets.insert(layer.clone(), json!(mapped));
            }
        }
        if let Some(frame_path) = starting_frames.get(&num) {
            resolved_assets
                .entry("background".to_string())
                .or_insert_with(|| json!(frame_path));
        }
        if !resolved_assets.is_empty() {
            spec_obj.insert("assets".to_string(), Value::Object(resolved_assets));
        }

        let template_ref = spec_obj
            .get("template")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SCENE_TEMPLATE)
            .to_string();
        let template_html = resolve_template(&template_ref, &tpl_root)?;
        let scene_spec = SceneSpec::from_value(&Value::Object(spec_obj))?;
        pending_indices.push(idx);
        pending_meta.push((num, template_ref));
        pending_inputs.push(BatchSceneInput {
            composition_id: Some(format!("scene-{num:03}")),
            spec: scene_spec,
            template_html,
            output_path: video_path,
        });
    }

    if !pending_inputs.is_empty() {
        let rendered_batch = active_renderer.render_batch(&pending_inputs, assets_root)?;
        for ((idx, (num, template_ref)), rendered) in pending_indices
            .into_iter()
            .zip(pending_meta.into_iter())
            .zip(rendered_batch.into_iter())
        {
            slots[idx] = Some(json!({
                "scene_number": num,
                "path": rendered.output_path.to_string_lossy(),
                "duration_seconds": rendered.duration_seconds,
                "template": template_ref,
                "warnings": rendered.warnings,
            }));
        }
    }
    Ok(slots.into_iter().flatten().collect())
}

// ---------------------------------------------------------------------------
// Step ⑧: build_edl & assemble_final
// ---------------------------------------------------------------------------

pub async fn build_edl(
    bridge: &GeminiBridge,
    prompts: &ModeCPrompts,
    scenes: &[Value],
    source_durations: &BTreeMap<i64, f64>,
    target_durations: &BTreeMap<i64, f64>,
) -> PipelineResult<Vec<Value>> {
    let rows: Vec<Value> = scenes
        .iter()
        .map(|scene| {
            let num = i64_of(scene, "number").unwrap_or(0);
            json!({
                "scene_number": num,
                "source_duration_seconds": round_n(source_durations.get(&num).copied().unwrap_or(0.0), 3),
                "target_duration_seconds": round_n(target_durations.get(&num).copied().unwrap_or(5.0), 3),
                "narration": str_of(scene, "narration"),
            })
        })
        .collect();
    let rows_json = serde_json::to_string(&rows)?;
    let rendered = prompts.render("make_edl", &[("scenes", &rows_json)])?;
    let payload = bridge
        .generate_json(
            "make_edl",
            &rendered,
            &prompts.system("make_edl"),
            Some(&EDL_SCHEMA),
            "",
        )
        .await?;
    let raw_edl = payload
        .get("edl")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| PipelineError::Contract("make_edl returned an empty EDL.".to_string()))?;

    let mut by_number: BTreeMap<i64, Value> = BTreeMap::new();
    for raw in raw_edl {
        let Some(num) = i64_of(raw, "scene_number") else {
            continue;
        };
        if by_number.contains_key(&num) {
            continue;
        }
        let source = source_durations.get(&num).copied().unwrap_or(0.0);
        let target = target_durations
            .get(&num)
            .copied()
            .unwrap_or(5.0)
            .clamp(0.5, MAX_CLIP_DURATION_SECONDS);
        let start = f64_of(raw, "start_seconds").unwrap_or(0.0).max(0.0);
        let mut end = f64_of(raw, "end_seconds").unwrap_or(source);
        if source > 0.0 {
            end = end.min(source);
        }
        if end <= start {
            end = if source > start {
                source
            } else {
                start + target.max(0.5)
            };
        }
        let rate = f64_of(raw, "playback_rate").unwrap_or(1.0).clamp(0.5, 1.7);
        if source > 0.0 && (end - start) / rate > target {
            end = start + target * rate;
        }
        by_number.insert(
            num,
            json!({
                "scene_number": num,
                "start_seconds": round_n(start, 3),
                "end_seconds": round_n(end, 3),
                "playback_rate": rate,
                "transition": "cut",
            }),
        );
    }

    let mut ordered = Vec::with_capacity(scenes.len());
    for scene in scenes {
        let num = i64_of(scene, "number").unwrap_or(0);
        if let Some(item) = by_number.remove(&num) {
            ordered.push(item);
            continue;
        }
        let source = source_durations.get(&num).copied().unwrap_or(0.0);
        let target = target_durations
            .get(&num)
            .copied()
            .unwrap_or(5.0)
            .clamp(0.5, MAX_CLIP_DURATION_SECONDS);
        let end = if source > 0.0 {
            source.min(target)
        } else {
            target
        };
        ordered.push(json!({
            "scene_number": num,
            "start_seconds": 0.0,
            "end_seconds": round_n(end.max(0.5), 3),
            "playback_rate": 1.0,
            "transition": "cut",
        }));
    }
    Ok(ordered)
}

/// Assemble master `final_no_voiceover.mp4` via `studio_media::ffmpeg::assemble_clips`
/// (re-encodes cleanly when `-filter_complex` is active and uses POSIX concat paths on Windows).
pub fn assemble_final(
    plan: &[Value],
    clips: &BTreeMap<i64, String>,
    output_dir: &Path,
    gpu_enabled: bool,
) -> PipelineResult<PathBuf> {
    if plan.is_empty() {
        return Err(PipelineError::InvalidInput(
            "Mode C assemble has no clips to join.".to_string(),
        ));
    }
    fs::create_dir_all(output_dir)?;

    let mut items = Vec::with_capacity(plan.len());
    let mut paths = Vec::with_capacity(plan.len());
    for raw in plan {
        let num = i64_of(raw, "scene_number").ok_or_else(|| {
            PipelineError::InvalidInput("EDL entry missing scene_number".to_string())
        })?;
        let clip_str = clips.get(&num).ok_or_else(|| {
            PipelineError::MissingAsset(format!("Mode C assemble missing clip for scene {num}"))
        })?;
        let clip_path = PathBuf::from(clip_str);
        if !clip_path.is_file() {
            return Err(PipelineError::MissingAsset(format!(
                "Mode C assemble is missing a clip: {}",
                clip_path.display()
            )));
        }
        let src_dur = clip_duration_seconds(&clip_path).unwrap_or(0.0);
        let start = f64_of(raw, "start_seconds").unwrap_or(0.0).max(0.0);
        let mut end = f64_of(raw, "end_seconds").unwrap_or(src_dur);
        if src_dur > 0.0 && (end <= start || end > src_dur) {
            end = src_dur;
        }
        if end <= start {
            end = start + 0.5;
        }
        let rate = f64_of(raw, "playback_rate").unwrap_or(1.0).clamp(0.5, 1.7);
        items.push(AssemblePlanItem {
            scene_number: num.max(1) as u32,
            start_seconds: start,
            end_seconds: end,
            playback_rate: rate,
            transition: "cut".to_string(),
        });
        paths.push(clip_path);
    }

    let final_video = output_dir.join("final_no_voiceover.mp4");
    Ok(assemble_clips(
        &items,
        &paths,
        &final_video,
        gpu_enabled,
        18,
    )?)
}

const MAX_MODE_C_IMAGE_CONCURRENCY: usize = 16;

fn resolve_mode_c_image_concurrency(env_override: Option<&str>) -> usize {
    env_override
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, MAX_MODE_C_IMAGE_CONCURRENCY)
}

#[cfg(test)]
mod concurrency_tests {
    use super::*;

    #[test]
    fn resolve_mode_c_image_concurrency_supports_ten_and_clamps_bounds() {
        assert_eq!(resolve_mode_c_image_concurrency(None), 1);
        assert_eq!(resolve_mode_c_image_concurrency(Some("10")), 10);
        assert_eq!(resolve_mode_c_image_concurrency(Some("99")), 16);
        assert_eq!(resolve_mode_c_image_concurrency(Some("0")), 1);
    }
}
