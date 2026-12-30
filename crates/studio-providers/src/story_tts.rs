//! VoiceStudio Story / Audiobook TTS orchestration with LLM-authored markup tags.
//!
//! Mirrors `app/story_tts.py`:
//! - Validates bracketed Story markup tags while guaranteeing spoken-word fidelity.
//! - Packs complete-sentence chunks <= 1,000 characters.
//! - Calls `POST /audiobook/preview` with progressive tag-simplification fallback
//!   and retries, then downloads `GET /audio/<rel_output>`.
//! - Transcribes chunk WAVs via `/v1/audio/transcriptions` for word-level timestamps.
//! - Aligns scenes monotonically and slices chunk WAVs into per-scene MP3s.

use crate::adapters::base::{build_http_client, classify_http_status, http_get, to_header_map};
use crate::contracts::{ProviderError, ProviderResult, StructuredLlmBridge};
use regex::Regex;
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use studio_core::config_loader::{default_config_root, strip_url_credentials};
use studio_media::ffmpeg::{clip_duration_seconds, which_bin};
use tokio::process::Command;

pub const DEFAULT_ALLOWED_EMOTIONS: [&str; 8] = [
    "calm", "uneasy", "tense", "dread", "fear", "sad", "angry", "whisper",
];

const PAIR_TAGS: [&str; 4] = ["slow", "fast", "emphasis", "spell"];
const SINGLE_PARALINGUISTICS: [&str; 3] = ["[sigh]", "[laughter]", "[breath]"];

fn any_bracket_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[[^\]]+\]").unwrap_or_else(|e| panic!("regex: {e}")))
}

fn voice_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\[voice:[A-Za-z0-9_ .-]{1,40}\]$").unwrap_or_else(|e| panic!("regex: {e}"))
    })
}

fn emotion_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\[emotion:([a-z]+)\]$").unwrap_or_else(|e| panic!("regex: {e}"))
    })
}

fn pause_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\[pause\s+(\d+(?:\.\d+)?)\s*s\]$")
            .unwrap_or_else(|e| panic!("regex: {e}"))
    })
}

fn word_norm_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[a-z0-9]+").unwrap_or_else(|e| panic!("regex: {e}")))
}

fn whitespace_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap_or_else(|e| panic!("regex: {e}")))
}

fn punct_space_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+([,.;:!?])").unwrap_or_else(|e| panic!("regex: {e}")))
}

fn sentence_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"[.!?"'\u{201d}]\s+"#).unwrap_or_else(|e| panic!("regex: {e}")))
}

fn span_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\[/?(?:slow|fast|emphasis|spell)\]")
            .unwrap_or_else(|e| panic!("regex: {e}"))
    })
}

fn hspaces_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[ \t]{2,}").unwrap_or_else(|e| panic!("regex: {e}")))
}

/// A <= `max_chars` VoiceStudio Story chapter chunk ending on complete sentences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoryChunk {
    pub index: usize,
    pub scene_numbers: Vec<u32>,
    pub text: String,
    pub scenes: Vec<JsonValue>,
}

/// Monotonic time window for one scene inside a rendered Story chunk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneSpan {
    pub scene_number: u32,
    pub start_s: f64,
    pub end_s: f64,
}

/// Result of synthesizing one Story chunk via `/audiobook/preview`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderedStoryChunk {
    pub path: PathBuf,
    pub duration_s: f64,
    pub reused: bool,
}

/// Options for `render_story_chunk`.
#[derive(Debug, Clone)]
pub struct RenderStoryChunkOptions {
    pub base_url: String,
    pub voice_id: String,
    pub output_path: PathBuf,
    pub headers: BTreeMap<String, String>,
    pub voice_map: BTreeMap<String, String>,
    pub language: String,
    pub line_gap_ms: u32,
    pub paragraph_gap_ms: u32,
    pub trim_edges: bool,
    pub emo_text: Option<String>,
    pub timeout_s: f64,
}

impl RenderStoryChunkOptions {
    pub fn new(
        base_url: impl Into<String>,
        voice_id: impl Into<String>,
        output_path: PathBuf,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            voice_id: voice_id.into(),
            output_path,
            headers: BTreeMap::new(),
            voice_map: BTreeMap::new(),
            language: "English".to_string(),
            line_gap_ms: 160,
            paragraph_gap_ms: 480,
            trim_edges: false,
            emo_text: None,
            timeout_s: 300.0,
        }
    }
}

/// Load D-96 VoiceStudio Story markup prompt policy from `config/prompt/story_voice_markup.yaml`.
pub fn load_story_markup_prompt(path: Option<&Path>) -> ProviderResult<JsonValue> {
    let target = path.map(Path::to_path_buf).unwrap_or_else(|| {
        default_config_root()
            .join("prompt")
            .join("story_voice_markup.yaml")
    });
    let text = std::fs::read_to_string(&target).map_err(|e| {
        ProviderError::config(
            "story_tts",
            format!("Cannot read {}: {e}", target.display()),
        )
    })?;
    let yaml: serde_yaml::Value = serde_yaml::from_str(&text).map_err(|e| {
        ProviderError::config(
            "story_tts",
            format!("Invalid YAML {}: {e}", target.display()),
        )
    })?;
    Ok(studio_core::config_loader::yaml_to_json(&yaml))
}

/// Remove all bracketed Story markup tags and normalize whitespace.
pub fn strip_story_tags(text: &str) -> String {
    let without = any_bracket_tag_re().replace_all(text, " ");
    whitespace_re()
        .replace_all(&without, " ")
        .trim()
        .to_string()
}

fn norm_words(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    word_norm_re()
        .find_iter(&lower)
        .map(|m| m.as_str().to_string())
        .collect()
}

fn is_valid_tag(tag: &str, allowed_emotions: &HashSet<String>) -> bool {
    let trimmed = tag.trim();
    let low = trimmed.to_ascii_lowercase();
    if SINGLE_PARALINGUISTICS.contains(&low.as_str()) {
        return true;
    }
    if voice_tag_re().is_match(trimmed) {
        return true;
    }
    if let Some(caps) = emotion_tag_re().captures(&low) {
        if let Some(emo) = caps.get(1) {
            return allowed_emotions.contains(emo.as_str());
        }
    }
    if let Some(caps) = pause_tag_re().captures(&low) {
        if let Some(secs_str) = caps.get(1) {
            if let Ok(secs) = secs_str.as_str().parse::<f64>() {
                return (0.1..=3.0).contains(&secs);
            }
        }
    }
    for name in PAIR_TAGS {
        if low == format!("[{name}]") || low == format!("[/{name}]") {
            return true;
        }
    }
    false
}

fn remove_unbalanced_pair_tags(text: &str) -> String {
    let mut result = text.to_string();
    for name in PAIR_TAGS {
        let Ok(token_re) = Regex::new(&format!(r"(?i)\[/?{name}\]")) else {
            continue;
        };
        let mut depth: i32 = 0;
        let mut balanced = true;
        for m in token_re.find_iter(&result) {
            if m.as_str().starts_with("[/") {
                depth -= 1;
                if depth < 0 {
                    balanced = false;
                    break;
                }
            } else {
                depth += 1;
            }
        }
        if !balanced || depth != 0 {
            result = token_re.replace_all(&result, "").into_owned();
        }
    }
    result
}

/// Validate Story markup tags and verify spoken words stay faithful to `original`.
pub fn sanitize_story_markup(
    raw_markup: &str,
    original: &str,
    default_voice: &str,
    default_emotion: &str,
    allowed_emotions: &[&str],
) -> String {
    let allowed: HashSet<String> = allowed_emotions
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let emo_low = default_emotion.to_ascii_lowercase();
    let emo = if allowed.contains(&emo_low) {
        emo_low.as_str()
    } else {
        "uneasy"
    };
    let fallback = format!(
        "[voice:{default_voice}] [emotion:{emo}] {}",
        original.trim()
    );

    if raw_markup.trim().is_empty() {
        return fallback;
    }

    let kept = any_bracket_tag_re().replace_all(raw_markup, |caps: &regex::Captures<'_>| {
        let tok = caps.get(0).map(|m| m.as_str()).unwrap_or("");
        if is_valid_tag(tok, &allowed) {
            tok.to_string()
        } else {
            String::new()
        }
    });
    let balanced = remove_unbalanced_pair_tags(&kept);
    let collapsed = whitespace_re().replace_all(&balanced, " ");
    let mut cleaned = punct_space_re()
        .replace_all(collapsed.trim(), "$1")
        .into_owned();

    let orig_words = norm_words(original);
    if orig_words.is_empty() {
        return cleaned;
    }
    let spoken_words = norm_words(&strip_story_tags(&cleaned));
    if spoken_words.is_empty() {
        return fallback;
    }

    let ratio = spoken_words.len() as f64 / orig_words.len().max(1) as f64;
    let orig_set: HashSet<&str> = orig_words.iter().map(String::as_str).collect();
    let matches = spoken_words
        .iter()
        .filter(|w| orig_set.contains(w.as_str()))
        .count();
    let overlap = matches as f64 / orig_words.len().max(1) as f64;
    if !(0.80..=1.25).contains(&ratio) || overlap < 0.82 {
        return fallback;
    }

    if !cleaned.starts_with("[voice:") {
        if cleaned.contains("[emotion:") {
            cleaned = format!("[voice:{default_voice}] {cleaned}");
        } else {
            cleaned = format!("[voice:{default_voice}] [emotion:{emo}] {cleaned}");
        }
    }
    cleaned
}

fn tension_to_emotion(tension: &str) -> &'static str {
    match tension {
        "calm" => "calm",
        "uneasy" => "uneasy",
        "dread" => "dread",
        "climax" => "fear",
        _ => "uneasy",
    }
}

/// Annotate scenes with VoiceStudio Story markup using a structured LLM bridge.
pub async fn annotate_scenes_story_markup(
    bridge: &dyn StructuredLlmBridge,
    title: &str,
    scenes: &[JsonValue],
    acting_plan: Option<&JsonValue>,
    default_voice: &str,
    batch_size: usize,
    prompt_config_path: Option<&Path>,
) -> ProviderResult<Vec<JsonValue>> {
    let prompt_cfg = load_story_markup_prompt(prompt_config_path)?;
    let allowed_owned: Vec<String> = prompt_cfg
        .get("allowed_emotions")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(|s| s.to_ascii_lowercase())
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| {
            DEFAULT_ALLOWED_EMOTIONS
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });
    let allowed_refs: Vec<&str> = allowed_owned.iter().map(String::as_str).collect();
    let system_prompt = prompt_cfg
        .get("system")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let user_template = prompt_cfg
        .get("user_template")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();

    let mut acting_by_scene: HashMap<u32, &JsonValue> = HashMap::new();
    if let Some(arr) = acting_plan
        .and_then(|p| p.get("scenes"))
        .and_then(JsonValue::as_array)
    {
        for row in arr {
            let sn = row
                .get("scene_number")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0) as u32;
            if sn > 0 {
                acting_by_scene.insert(sn, row);
            }
        }
    }

    let schema = json!({
        "type": "object",
        "properties": {
            "scenes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "scene_number": {"type": "integer"},
                        "emotion": {"type": "string"},
                        "markup": {"type": "string"},
                    },
                    "required": ["scene_number", "emotion", "markup"],
                }
            }
        },
        "required": ["scenes"],
    });

    let mut annotated = Vec::with_capacity(scenes.len());
    for batch in scenes.chunks(batch_size.max(1)) {
        let mut payload_rows = Vec::with_capacity(batch.len());
        for sc in batch {
            let sn = sc
                .get("number")
                .or_else(|| sc.get("scene_number"))
                .and_then(JsonValue::as_u64)
                .unwrap_or(0) as u32;
            let act = acting_by_scene.get(&sn).copied();
            let tension = act
                .and_then(|a| a.get("tension_level"))
                .or_else(|| sc.get("tension_level"))
                .and_then(JsonValue::as_str)
                .unwrap_or("uneasy")
                .trim()
                .to_ascii_lowercase();
            payload_rows.push(json!({
                "scene_number": sn,
                "tension_level": tension,
                "beat": sc.get("beat").and_then(JsonValue::as_str).unwrap_or(""),
                "narration": sc.get("narration").and_then(JsonValue::as_str).unwrap_or("").trim(),
            }));
        }

        let scenes_json =
            serde_json::to_string_pretty(&payload_rows).unwrap_or_else(|_| "[]".to_string());
        let user_prompt = user_template
            .replace("{{", "{")
            .replace("}}", "}")
            .replace("{title}", title)
            .replace("{default_voice}", default_voice)
            .replace("{scenes_json}", &scenes_json);

        let mut llm_by_scene: HashMap<u32, JsonValue> = HashMap::new();
        match bridge
            .generate_json("story_voice_markup", &user_prompt, system_prompt, &schema)
            .await
        {
            Ok(raw) => {
                if let Some(arr) = raw.get("scenes").and_then(JsonValue::as_array) {
                    for item in arr {
                        let sn = item
                            .get("scene_number")
                            .and_then(JsonValue::as_u64)
                            .unwrap_or(0) as u32;
                        if sn > 0 {
                            llm_by_scene.insert(sn, item.clone());
                        }
                    }
                }
            }
            Err(err) => {
                tracing::warn!("Story markup LLM batch failed: {err}");
            }
        }

        for row in payload_rows {
            let sn = row
                .get("scene_number")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0) as u32;
            let narration = row
                .get("narration")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let tension = row
                .get("tension_level")
                .and_then(JsonValue::as_str)
                .unwrap_or("uneasy");
            let default_emo = tension_to_emotion(tension);
            let llm_item = llm_by_scene.get(&sn);
            let raw_emo = llm_item
                .and_then(|i| i.get("emotion"))
                .and_then(JsonValue::as_str)
                .unwrap_or(default_emo)
                .trim()
                .to_ascii_lowercase();
            let emo = if allowed_owned.contains(&raw_emo) {
                raw_emo
            } else {
                default_emo.to_string()
            };
            let raw_markup = llm_item
                .and_then(|i| i.get("markup"))
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let markup =
                sanitize_story_markup(raw_markup, narration, default_voice, &emo, &allowed_refs);
            annotated.push(json!({
                "scene_number": sn,
                "emotion": emo,
                "narration": narration,
                "markup": markup,
            }));
        }
    }
    Ok(annotated)
}

fn split_oversized_scene(scene: &JsonValue, max_body_chars: usize) -> Vec<JsonValue> {
    let markup = scene
        .get("markup")
        .or_else(|| scene.get("narration"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    if markup.chars().count() <= max_body_chars {
        return vec![scene.clone()];
    }

    let voice_tag = any_bracket_tag_re()
        .find_iter(markup)
        .map(|m| m.as_str())
        .find(|t| t.starts_with("[voice:"))
        .unwrap_or("");
    let emo_tag = any_bracket_tag_re()
        .find_iter(markup)
        .map(|m| m.as_str())
        .find(|t| t.starts_with("[emotion:"))
        .unwrap_or("");
    let prefix = [voice_tag, emo_tag]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    let plain = strip_story_tags(markup);
    let mut sentences = Vec::new();
    let mut last = 0usize;
    for m in sentence_split_re().find_iter(&plain) {
        let s = plain[last..m.start() + 1].trim();
        if !s.is_empty() {
            sentences.push(s.to_string());
        }
        last = m.end();
    }
    let tail = plain[last..].trim();
    if !tail.is_empty() {
        sentences.push(tail.to_string());
    }
    if sentences.is_empty() {
        return vec![scene.clone()];
    }

    let sn = scene
        .get("scene_number")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0) as u32;
    let emotion = scene
        .get("emotion")
        .and_then(JsonValue::as_str)
        .unwrap_or("uneasy");

    let mut parts = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    for sent in sentences {
        let mut trial = cur.clone();
        trial.push(sent.clone());
        let joined_trial = trial.join(" ");
        let candidate = if prefix.is_empty() {
            joined_trial
        } else {
            format!("{prefix} {joined_trial}")
        };
        if !cur.is_empty() && candidate.chars().count() > max_body_chars {
            let joined = cur.join(" ");
            let mk = if prefix.is_empty() {
                joined.clone()
            } else {
                format!("{prefix} {joined}")
            };
            parts.push(json!({
                "scene_number": sn,
                "emotion": emotion,
                "narration": joined,
                "markup": mk.trim(),
            }));
            cur = vec![sent];
        } else {
            cur.push(sent);
        }
    }
    if !cur.is_empty() {
        let joined = cur.join(" ");
        let mk = if prefix.is_empty() {
            joined.clone()
        } else {
            format!("{prefix} {joined}")
        };
        parts.push(json!({
            "scene_number": sn,
            "emotion": emotion,
            "narration": joined,
            "markup": mk.trim(),
        }));
    }
    parts
}

/// Pack annotated scenes into complete-sentence chunks <= `max_chars`.
pub fn pack_story_chunks(
    annotated_scenes: &[JsonValue],
    title: &str,
    max_chars: usize,
) -> Vec<StoryChunk> {
    let safe_limit = max_chars.max(250);
    let title_prefix: String = title.chars().take(40).collect();
    let header_reserve = format!("# {title_prefix} - Part 999\n\n").chars().count();
    let max_body = safe_limit.saturating_sub(header_reserve).max(200);

    let mut expanded = Vec::new();
    for sc in annotated_scenes {
        expanded.extend(split_oversized_scene(sc, max_body));
    }

    let mut chunks = Vec::new();
    let mut cur_scenes: Vec<JsonValue> = Vec::new();
    let mut cur_blocks: Vec<String> = Vec::new();

    let flush = |chunks: &mut Vec<StoryChunk>,
                 cur_scenes: &mut Vec<JsonValue>,
                 cur_blocks: &mut Vec<String>| {
        if cur_scenes.is_empty() {
            return;
        }
        let idx = chunks.len() + 1;
        let header = format!("# {title_prefix} - Part {idx}\n\n");
        let text = format!("{header}{}", cur_blocks.join("\n\n"));
        let mut seen_nums = Vec::new();
        for s in cur_scenes.iter() {
            let sn = s
                .get("scene_number")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0) as u32;
            if !seen_nums.contains(&sn) {
                seen_nums.push(sn);
            }
        }
        chunks.push(StoryChunk {
            index: idx,
            scene_numbers: seen_nums,
            text,
            scenes: std::mem::take(cur_scenes),
        });
        cur_blocks.clear();
    };

    for sc in expanded {
        let block = sc
            .get("markup")
            .or_else(|| sc.get("narration"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if block.is_empty() {
            continue;
        }
        let candidate_len = if cur_blocks.is_empty() {
            block.chars().count()
        } else {
            cur_blocks
                .iter()
                .map(|b| b.chars().count() + 2)
                .sum::<usize>()
                + block.chars().count()
        };
        if !cur_blocks.is_empty() && (header_reserve + candidate_len) > safe_limit {
            flush(&mut chunks, &mut cur_scenes, &mut cur_blocks);
        }
        cur_scenes.push(sc);
        cur_blocks.push(block);
    }
    flush(&mut chunks, &mut cur_scenes, &mut cur_blocks);
    chunks
}

/// Remove inline span tags (`[slow]`, `[fast]`, `[emphasis]`, `[spell]`).
pub fn simplify_chunk_markup(text: &str) -> String {
    let stripped = span_tag_re().replace_all(text, "");
    hspaces_re().replace_all(&stripped, " ").trim().to_string()
}

/// Collapse markup into continuous plain narration with a single `[voice:Narrator]` prefix.
pub fn flatten_chunk_markup(text: &str) -> String {
    let mut lines = text.lines();
    let (header, body) = match lines.next() {
        Some(first) if first.starts_with('#') => {
            (first.to_string(), lines.collect::<Vec<_>>().join(" "))
        }
        Some(first) => {
            let mut all = vec![first];
            all.extend(lines);
            ("# Story".to_string(), all.join(" "))
        }
        None => ("# Story".to_string(), String::new()),
    };
    let plain = strip_story_tags(&body);
    format!("{header}\n\n[voice:Narrator] {plain}")
}

/// Synthesize a single <=1,000-char Story chunk via VoiceStudio `POST /audiobook/preview`
/// with progressive tag-simplification fallback and retries.
pub async fn render_story_chunk(
    chunk: &StoryChunk,
    opts: &RenderStoryChunkOptions,
) -> ProviderResult<RenderedStoryChunk> {
    if let Some(parent) = opts
        .output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let existing_size = std::fs::metadata(&opts.output_path)
        .map(|m| m.len())
        .unwrap_or(0);
    if opts.output_path.is_file() && existing_size > 10_000 {
        let dur = clip_duration_seconds(&opts.output_path).unwrap_or(0.0);
        return Ok(RenderedStoryChunk {
            path: opts.output_path.clone(),
            duration_s: dur,
            reused: true,
        });
    }

    let mut merged_map = JsonMap::new();
    merged_map.insert("Narrator".to_string(), json!(opts.voice_id));
    for (k, v) in &opts.voice_map {
        merged_map.insert(k.clone(), json!(v));
    }

    let build_payload = |text_body: &str, use_trim: bool, use_emo: Option<&str>| -> JsonValue {
        let mut body = json!({
            "text": text_body,
            "chapter_index": 0,
            "default_voice": opts.voice_id,
            "voice_map": merged_map,
            "language": opts.language,
            "line_gap_ms": opts.line_gap_ms,
            "paragraph_gap_ms": opts.paragraph_gap_ms,
            "trim_edges": use_trim,
        });
        if let (Some(emo), Some(obj)) = (use_emo, body.as_object_mut()) {
            obj.insert("emo_text".to_string(), json!(emo));
        }
        body
    };

    let simplified = simplify_chunk_markup(&chunk.text);
    let flattened = flatten_chunk_markup(&chunk.text);
    let raw_attempts = [
        build_payload(&chunk.text, opts.trim_edges, opts.emo_text.as_deref()),
        build_payload(&chunk.text, false, None),
        build_payload(&simplified, false, None),
        build_payload(&flattened, false, None),
    ];
    let mut attempts: Vec<JsonValue> = Vec::new();
    for cand in raw_attempts {
        if !attempts.contains(&cand) {
            attempts.push(cand);
        }
    }

    let base = opts.base_url.trim_end_matches('/');
    let url = format!("{base}/audiobook/preview");
    let client = build_http_client(opts.timeout_s)?;
    let hdr_map = to_header_map(&opts.headers)?;
    let backoffs = [5.0_f64, 10.0, 20.0, 30.0];

    let mut data: Option<JsonValue> = None;
    for (idx, payload) in attempts.iter().enumerate() {
        let mut status_code = 0u16;
        let mut resp_bytes = Vec::new();
        for retry in 0..=backoffs.len() {
            match client
                .post(&url)
                .headers(hdr_map.clone())
                .json(payload)
                .send()
                .await
            {
                Ok(resp) => {
                    status_code = resp.status().as_u16();
                    resp_bytes = resp.bytes().await.unwrap_or_default().to_vec();
                    break;
                }
                Err(err) => {
                    if retry >= backoffs.len() {
                        return Err(ProviderError::unavailable(
                            "story_tts",
                            format!(
                                "VoiceStudio /audiobook/preview transport error: {}",
                                strip_url_credentials(&err.to_string())
                            ),
                        ));
                    }
                    tokio::time::sleep(Duration::from_secs_f64(backoffs[retry])).await;
                }
            }
        }
        if status_code == 200 {
            let parsed: JsonValue = serde_json::from_slice(&resp_bytes).map_err(|e| {
                ProviderError::bad_output(
                    "story_tts",
                    format!("VoiceStudio /audiobook/preview invalid JSON: {e}"),
                )
            })?;
            data = Some(parsed);
            break;
        }
        if status_code < 500 || idx + 1 == attempts.len() {
            let snippet = String::from_utf8_lossy(&resp_bytes);
            return Err(classify_http_status(
                status_code,
                &snippet,
                "story_tts",
                &url,
            ));
        }
    }

    let doc = data.ok_or_else(|| {
        ProviderError::unavailable(
            "story_tts",
            "VoiceStudio /audiobook/preview returned no data",
        )
    })?;
    let rel_output = doc
        .get("output")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string();
    if rel_output.is_empty() {
        return Err(ProviderError::bad_output(
            "story_tts",
            format!("VoiceStudio /audiobook/preview missing output field: {doc}"),
        ));
    }

    let audio_url = format!("{base}/audio/{rel_output}");
    let audio_bytes = http_get(&audio_url, &opts.headers, 120.0, "story_tts").await?;
    if audio_bytes.len() < 1000 {
        return Err(ProviderError::bad_output(
            "story_tts",
            format!(
                "VoiceStudio GET {} returned only {} bytes",
                strip_url_credentials(&audio_url),
                audio_bytes.len()
            ),
        ));
    }
    std::fs::write(&opts.output_path, audio_bytes)?;
    let duration_s = doc
        .get("duration_s")
        .and_then(JsonValue::as_f64)
        .filter(|&d| d > 0.0)
        .unwrap_or_else(|| clip_duration_seconds(&opts.output_path).unwrap_or(0.0));
    Ok(RenderedStoryChunk {
        path: opts.output_path.clone(),
        duration_s,
        reused: false,
    })
}

/// Fetch word-level timestamps for a rendered chunk WAV from VoiceStudio `/v1/audio/transcriptions`.
pub async fn transcribe_chunk_words(
    wav_path: &Path,
    base_url: &str,
    headers: &BTreeMap<String, String>,
    timeout_s: f64,
) -> Vec<JsonValue> {
    let Ok(bytes) = std::fs::read(wav_path) else {
        return Vec::new();
    };
    let file_name = wav_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("chunk.wav")
        .to_string();
    let Ok(client) = build_http_client(timeout_s) else {
        return Vec::new();
    };
    let Ok(hdr_map) = to_header_map(headers) else {
        return Vec::new();
    };
    let url = format!("{}/v1/audio/transcriptions", base_url.trim_end_matches('/'));

    for retry in 0..3 {
        let Ok(file_part) = Part::bytes(bytes.clone())
            .file_name(file_name.clone())
            .mime_str("audio/wav")
        else {
            return Vec::new();
        };
        let form = Form::new()
            .text("response_format", "verbose_json")
            .text("timestamp_granularities[]", "word")
            .part("file", file_part);
        match client
            .post(&url)
            .headers(hdr_map.clone())
            .multipart(form)
            .send()
            .await
        {
            Ok(resp) => {
                if !resp.status().is_success() {
                    return Vec::new();
                }
                let Ok(payload) = resp.json::<JsonValue>().await else {
                    return Vec::new();
                };
                return payload
                    .get("words")
                    .and_then(JsonValue::as_array)
                    .map(|arr| arr.iter().filter(|w| w.is_object()).cloned().collect())
                    .unwrap_or_default();
            }
            Err(_) => {
                if retry < 2 {
                    tokio::time::sleep(Duration::from_secs(5 * (retry as u64 + 1))).await;
                }
            }
        }
    }
    Vec::new()
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn weighted_fallback_spans(scenes: &[JsonValue], total_duration_s: f64) -> Vec<SceneSpan> {
    let weights: Vec<usize> = scenes
        .iter()
        .map(|s| {
            let n = s.get("narration").and_then(JsonValue::as_str).unwrap_or("");
            norm_words(n).len().max(1)
        })
        .collect();
    let total_w = weights.iter().sum::<usize>().max(1) as f64;
    let mut spans = Vec::with_capacity(scenes.len());
    let mut cursor = 0.0_f64;
    for (idx, (sc, w)) in scenes.iter().zip(weights.iter()).enumerate() {
        let sn = sc
            .get("scene_number")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as u32;
        let end = if idx + 1 == scenes.len() {
            total_duration_s
        } else {
            round3(cursor + total_duration_s * (*w as f64 / total_w))
        };
        let end_clamped = end.max(round3(cursor + 0.05));
        spans.push(SceneSpan {
            scene_number: sn,
            start_s: round3(cursor),
            end_s: end_clamped,
        });
        cursor = end_clamped;
    }
    spans
}

/// Align scenes inside a chunk to monotonic `(start_s, end_s)` windows using Whisper word timestamps.
pub fn align_chunk_scenes_from_words(
    scenes: &[JsonValue],
    words: &[JsonValue],
    total_duration_s: f64,
) -> Vec<SceneSpan> {
    if scenes.is_empty() {
        return Vec::new();
    }
    if scenes.len() == 1 {
        let sn = scenes[0]
            .get("scene_number")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as u32;
        return vec![SceneSpan {
            scene_number: sn,
            start_s: 0.0,
            end_s: round3(total_duration_s),
        }];
    }
    if words.is_empty() {
        return weighted_fallback_spans(scenes, total_duration_s);
    }

    let norm_w: Vec<String> = words
        .iter()
        .map(|w| {
            let txt = w.get("word").and_then(JsonValue::as_str).unwrap_or("");
            norm_words(txt).into_iter().next().unwrap_or_default()
        })
        .collect();
    let n_words = words.len();
    let mut scene_word_starts = vec![0usize];
    let mut cursor_idx = 0usize;

    for sc_idx in 1..scenes.len() {
        let prev_narr = scenes[sc_idx - 1]
            .get("narration")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let prev_len = norm_words(prev_narr).len().max(1);
        let expected = (cursor_idx + prev_len).min(n_words - 1);
        let cur_narr = scenes[sc_idx]
            .get("narration")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let target_head: Vec<String> = norm_words(cur_narr).into_iter().take(4).collect();
        if target_head.is_empty() {
            scene_word_starts.push(expected);
            cursor_idx = expected;
            continue;
        }
        let lo = (cursor_idx + 1).max(expected.saturating_sub(10));
        let hi = (n_words - 1).min(expected + 12);
        let mut best_idx = expected;
        let mut best_score = -1.0_f64;
        for cand in lo..=hi {
            let window = &norm_w[cand..norm_w.len().min(cand + target_head.len())];
            let matches = target_head
                .iter()
                .zip(window.iter())
                .filter(|(a, b)| !a.is_empty() && *a == *b)
                .count() as f64;
            let dist_penalty = cand.abs_diff(expected) as f64 * 0.03;
            let score = matches - dist_penalty;
            if score > best_score {
                best_score = score;
                best_idx = cand;
            }
        }
        scene_word_starts.push(best_idx);
        cursor_idx = best_idx;
    }

    let mut boundaries = vec![0.0_f64];
    for &w_idx in scene_word_starts.iter().skip(1) {
        let prev_end = words[w_idx.saturating_sub(1)]
            .get("end")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0);
        let next_start = words[w_idx.min(n_words - 1)]
            .get("start")
            .and_then(JsonValue::as_f64)
            .unwrap_or(prev_end);
        let raw_cut = round3((prev_end + next_start.max(prev_end)) / 2.0);
        let prev_b = boundaries.last().copied().unwrap_or(0.0);
        let cut = raw_cut
            .max(prev_b + 0.1)
            .min((total_duration_s - 0.1).max(prev_b + 0.1));
        boundaries.push(cut);
    }
    boundaries.push(round3(total_duration_s));

    scenes
        .iter()
        .enumerate()
        .map(|(idx, sc)| SceneSpan {
            scene_number: sc
                .get("scene_number")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0) as u32,
            start_s: boundaries[idx],
            end_s: boundaries[idx + 1],
        })
        .collect()
}

/// Slice a chunk WAV into per-scene MP3s without altering voice speed or pitch.
pub async fn slice_chunk_to_scene_audios(
    chunk_wav: &Path,
    spans: &[SceneSpan],
    audio_dir: &Path,
) -> ProviderResult<BTreeMap<u32, PathBuf>> {
    std::fs::create_dir_all(audio_dir)?;
    let ffmpeg = which_bin("ffmpeg")?;

    let mut grouped: BTreeMap<u32, Vec<&SceneSpan>> = BTreeMap::new();
    for sp in spans {
        grouped.entry(sp.scene_number).or_default().push(sp);
    }

    let mut out_map = BTreeMap::new();
    for (sn, parts) in grouped {
        let start_s = parts
            .iter()
            .map(|p| p.start_s)
            .fold(f64::INFINITY, f64::min);
        let end_s = parts
            .iter()
            .map(|p| p.end_s)
            .fold(f64::NEG_INFINITY, f64::max);
        let dur_s = (end_s - start_s).max(0.25);
        let dest = audio_dir.join(format!("scene-{sn:03}.mp3"));
        let mut cmd = Command::new(&ffmpeg);
        cmd.args([
            "-y",
            "-ss",
            &format!("{start_s:.3}"),
            "-t",
            &format!("{dur_s:.3}"),
            "-i",
        ])
        .arg(chunk_wav)
        .args(["-c:a", "libmp3lame", "-b:a", "192k"])
        .arg(&dest)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        let output = tokio::time::timeout(Duration::from_secs(120), cmd.output())
            .await
            .map_err(|_| {
                ProviderError::bad_output(
                    "story_tts",
                    format!("FFmpeg slice scene {sn:03} timed out"),
                )
            })?
            .map_err(|e| {
                ProviderError::bad_output(
                    "story_tts",
                    format!("FFmpeg slice scene {sn:03} spawn error: {e}"),
                )
            })?;
        if !output.status.success() || !dest.is_file() {
            return Err(ProviderError::bad_output(
                "story_tts",
                format!(
                    "FFmpeg slice scene {sn:03} failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                ),
            ));
        }
        let abs = std::fs::canonicalize(&dest).unwrap_or(dest);
        out_map.insert(sn, abs);
    }
    Ok(out_map)
}
