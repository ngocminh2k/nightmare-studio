//! Media providers: muse2api (Meta Muse + Flow bridge), Google Flow CDP runner, Kira AI, Google Veo, and fail-closed defaults.
//!
//! Mirrors `app/media.py` with strict safety invariants:
//! - Hard-clamps every video clip duration to `{4, 6, 8, 10}` (`<= 10s`).
//! - ZERO pink-noise or still-image animation fallbacks anywhere (Mode A requires real AI video).
//! - Strips credentials/keys from every error message via `strip_url_credentials`.

use crate::adapters::base::{build_http_client, classify_http_status, safe_endpoint};
use crate::contracts::{LlmProvider, MediaProvider, ProviderError, ProviderResult};
use crate::llm::ProviderSettings;
use crate::registry::default_registry;
use async_trait::async_trait;
use base64::Engine;
use regex::Regex;
use reqwest::header::{HeaderValue, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use studio_core::config_loader::strip_url_credentials;
use studio_core::nanobanana_prompt_rules::{
    build_nanobanana_image_prompt, build_nanobanana_image_prompt_for_mode, character_present,
};
use studio_core::validation::{
    validate_generated_image, validate_generated_video, validate_image_prompt,
    validate_reference_image,
};
use tokio::process::Command;

/// Durations Google Flow accepts for a clip (never > 10s per AGENTS §4.7).
pub const FLOW_VIDEO_DURATIONS: [u32; 4] = [4, 6, 8, 10];
/// Hard ceiling for every generated video clip duration.
pub const MAX_VIDEO_DURATION_S: u32 = 10;

/// Generated clip length for a scene target duration (bucketed to `{4, 6, 8, 10}`).
/// Must stay in sync with the duration sent to the video provider in `jobs.rs`.
pub fn calc_flow_duration_s(target_dur: Option<f64>) -> u32 {
    match target_dur {
        Some(d) if d > 0.0 && d <= 4.2 => 4,
        Some(d) if d > 4.2 && d <= 6.2 => 6,
        Some(d) if d > 6.2 && d <= 8.2 => 8,
        Some(d) if d > 8.2 => 10,
        _ => 8,
    }
}

/// Snap a requested clip length onto `{4, 6, 8, 10}` and hard-cap at `10` seconds.
pub fn clamp_video_duration(duration_s: Option<u32>, default: u32) -> u32 {
    let raw = duration_s.filter(|&d| d > 0).unwrap_or(default.max(1));
    if FLOW_VIDEO_DURATIONS.contains(&raw) {
        return raw.min(MAX_VIDEO_DURATION_S);
    }
    let snapped = FLOW_VIDEO_DURATIONS
        .iter()
        .copied()
        .min_by_key(|allowed| allowed.abs_diff(raw))
        .unwrap_or(8);
    snapped.min(MAX_VIDEO_DURATION_S)
}

fn default_image_fallback_models() -> Vec<String> {
    vec!["muse-image-2.0".to_string()]
}

fn mime_for_image_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/jpeg",
    }
}

/// Settings for browser/REST media providers (mirrors `CanvasCDPSettings`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasCDPSettings {
    pub media_mode: String,
    pub cdp_url: String,
    pub image_url: String,
    pub video_url: String,
    pub flow_character_reference_path: String,
    pub kira_api_key: String,
    pub kira_api_base: String,
    pub google_api_key: String,
    pub timeout_seconds: u64,
    pub auto_launch_cdp: bool,
    pub chrome_path: String,
    pub chrome_user_data_dir: String,
    pub flow_model_image: String,
    pub flow_model_video: String,
    pub flow_video_resolution: String,
    pub flow_aspect_ratio: String,
    pub flow_video_input_mode: String,
    pub flow_video_duration: u32,
    pub flow_runner_backend: String,
    pub flow_runner_path: String,
    pub veo_base_url: String,
    // muse2api (OpenAI-compatible Meta Muse gateway, default http://127.0.0.1:18610).
    pub muse2api_url: String,
    pub muse2api_api_key: String,
    pub muse2api_image_model: String,
    /// Ordered fallback image models after quota/throttle/unavailable (default `muse-image-2.0`).
    #[serde(default = "default_image_fallback_models")]
    pub muse2api_image_fallback_models: Vec<String>,
    pub muse2api_video_model: String,
    /// Ordered fallback video models (empty = quota wait, never static-image fallback).
    #[serde(default)]
    pub muse2api_video_fallback_models: Vec<String>,
    pub muse2api_image_size: String,
    pub muse2api_video_size: String,
    pub muse2api_video_duration: u32,
    pub muse2api_video_resolution: String,
    pub muse2api_poll_interval_seconds: f64,
    pub muse2api_video_timeout_seconds: u64,
    pub muse2api_profile: String,
}

impl Default for CanvasCDPSettings {
    fn default() -> Self {
        Self {
            media_mode: "not_configured".to_string(),
            cdp_url: "http://127.0.0.1:9222".to_string(),
            image_url: String::new(),
            video_url: String::new(),
            flow_character_reference_path: String::new(),
            kira_api_key: String::new(),
            kira_api_base: "https://kiraai.vn/api/v1".to_string(),
            google_api_key: String::new(),
            timeout_seconds: 180,
            auto_launch_cdp: true,
            chrome_path: String::new(),
            chrome_user_data_dir: String::new(),
            flow_model_image: "Nano Banana 2".to_string(),
            flow_model_video: "Omni 1.1 Flash".to_string(),
            flow_video_resolution: "360p".to_string(),
            flow_aspect_ratio: "16:9".to_string(),
            flow_video_input_mode: "frames".to_string(),
            flow_video_duration: 6,
            flow_runner_backend: "auto".to_string(),
            flow_runner_path: String::new(),
            veo_base_url: "https://generativelanguage.googleapis.com".to_string(),
            muse2api_url: "http://127.0.0.1:18610".to_string(),
            muse2api_api_key: String::new(),
            muse2api_image_model: "muse-image".to_string(),
            muse2api_image_fallback_models: default_image_fallback_models(),
            muse2api_video_model: "muse-video".to_string(),
            muse2api_video_fallback_models: Vec::new(),
            muse2api_image_size: "16:9".to_string(),
            muse2api_video_size: "16:9".to_string(),
            muse2api_video_duration: 5,
            muse2api_video_resolution: "720p".to_string(),
            muse2api_poll_interval_seconds: 5.0,
            muse2api_video_timeout_seconds: 600,
            muse2api_profile: String::new(),
        }
    }
}

impl CanvasCDPSettings {
    pub fn from_environment() -> Self {
        let env_str = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .unwrap_or_default()
        };
        let env_or = |k: &str, def: &str| {
            let v = env_str(k);
            if v.is_empty() {
                def.to_string()
            } else {
                v
            }
        };
        let google_api_key = ["NIGHTMARE_VEO_API_KEY", "GOOGLE_API_KEY", "GEMINI_API_KEY"]
            .into_iter()
            .map(env_str)
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let runner_backend = {
            let a = env_str("NIGHTMARE_FLOW_RUNNER_BACKEND");
            let b = env_str("NIGHTMARE_FLOW_RUNNER");
            let chosen = if !a.is_empty() { a } else { b };
            if chosen.is_empty() {
                "auto".to_string()
            } else {
                chosen.to_ascii_lowercase()
            }
        };
        let auto_launch_cdp = !matches!(
            env_str("NIGHTMARE_AUTO_LAUNCH_CDP")
                .to_ascii_lowercase()
                .as_str(),
            "false" | "0" | "no"
        );
        let default_ref = {
            let env_ref = env_str("NIGHTMARE_FLOW_CHARACTER_REFERENCE_PATH");
            if !env_ref.is_empty() {
                env_ref
            } else {
                let candidate = Path::new("assets/mrkane-flow-reference.png");
                if candidate.is_file() {
                    candidate.to_string_lossy().into_owned()
                } else {
                    String::new()
                }
            }
        };
        Self {
            media_mode: env_or("NIGHTMARE_MEDIA_MODE", "not_configured").to_ascii_lowercase(),
            cdp_url: env_or("NIGHTMARE_CANVAS_CDP_URL", "http://127.0.0.1:9222"),
            image_url: env_str("NIGHTMARE_CANVAS_IMAGE_URL"),
            video_url: env_str("NIGHTMARE_CANVAS_VIDEO_URL"),
            flow_character_reference_path: default_ref,
            kira_api_key: env_str("KIRA_API_KEY"),
            kira_api_base: env_or("KIRA_API_BASE", "https://kiraai.vn/api/v1"),
            google_api_key,
            timeout_seconds: env_or("NIGHTMARE_CANVAS_TIMEOUT_SECONDS", "180")
                .parse()
                .unwrap_or(180),
            auto_launch_cdp,
            chrome_path: env_str("NIGHTMARE_CHROME_PATH"),
            chrome_user_data_dir: env_str("NIGHTMARE_CHROME_USER_DATA_DIR"),
            flow_model_image: env_or("NIGHTMARE_FLOW_MODEL_IMAGE", "Nano Banana 2"),
            flow_model_video: env_or("NIGHTMARE_FLOW_MODEL_VIDEO", "Omni 1.1 Flash"),
            flow_video_resolution: env_or("NIGHTMARE_FLOW_VIDEO_RESOLUTION", "360p"),
            flow_aspect_ratio: env_or("NIGHTMARE_FLOW_ASPECT_RATIO", "16:9"),
            flow_video_input_mode: env_or("NIGHTMARE_FLOW_VIDEO_INPUT_MODE", "frames"),
            flow_video_duration: clamp_video_duration(
                env_str("NIGHTMARE_FLOW_VIDEO_DURATION").parse::<u32>().ok(),
                6,
            ),
            flow_runner_backend: runner_backend,
            flow_runner_path: env_str("NIGHTMARE_FLOW_RUNNER_PATH"),
            veo_base_url: "https://generativelanguage.googleapis.com".to_string(),
            muse2api_url: env_or("NIGHTMARE_MUSE2API_URL", "http://127.0.0.1:18610")
                .trim_end_matches('/')
                .to_string(),
            muse2api_api_key: {
                let primary = env_str("MUSE2API_KEY");
                if !primary.is_empty() {
                    primary
                } else {
                    env_str("NIGHTMARE_MUSE2API_KEY")
                }
            },
            muse2api_image_model: env_or("NIGHTMARE_MUSE2API_IMAGE_MODEL", "muse-image"),
            muse2api_image_fallback_models: default_image_fallback_models(),
            muse2api_video_model: env_or("NIGHTMARE_MUSE2API_VIDEO_MODEL", "muse-video"),
            muse2api_video_fallback_models: Vec::new(),
            muse2api_image_size: env_or("NIGHTMARE_MUSE2API_IMAGE_SIZE", "16:9"),
            muse2api_video_size: env_or("NIGHTMARE_MUSE2API_VIDEO_SIZE", "16:9"),
            muse2api_video_duration: env_or("NIGHTMARE_MUSE2API_VIDEO_DURATION", "5")
                .parse::<u32>()
                .unwrap_or(5)
                .clamp(3, MAX_VIDEO_DURATION_S),
            muse2api_video_resolution: {
                let r = env_or("NIGHTMARE_MUSE2API_VIDEO_RESOLUTION", "720p").to_ascii_lowercase();
                if r == "360p" {
                    "360p".to_string()
                } else {
                    "720p".to_string()
                }
            },
            muse2api_poll_interval_seconds: env_or("NIGHTMARE_MUSE2API_POLL_INTERVAL_SECONDS", "5")
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(5.0),
            muse2api_video_timeout_seconds: env_or(
                "NIGHTMARE_MUSE2API_VIDEO_TIMEOUT_SECONDS",
                "600",
            )
            .parse::<u64>()
            .unwrap_or(600)
            .max(10),
            muse2api_profile: env_str("NIGHTMARE_MUSE2API_PROFILE"),
        }
    }
}

/// Fail-closed provider used when `NIGHTMARE_MEDIA_MODE` is not configured.
#[derive(Debug, Clone, Default)]
pub struct MediaNotConfiguredProvider;

impl MediaNotConfiguredProvider {
    fn unavailable() -> ProviderError {
        ProviderError::config(
            "not_configured",
            "Real media generation is not configured. Set NIGHTMARE_MEDIA_MODE=muse2api \
             (or canvas_cdp / google_flow_cdp) before approving assets.",
        )
    }
}

#[async_trait]
impl MediaProvider for MediaNotConfiguredProvider {
    fn name(&self) -> &str {
        "not_configured"
    }

    async fn generate_image(&self, _prompt: &str, _output_path: &Path) -> ProviderResult<PathBuf> {
        Err(Self::unavailable())
    }

    async fn generate_video(
        &self,
        _image_path: &Path,
        _motion_prompt: &str,
        _output_path: &Path,
        _duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        Err(Self::unavailable())
    }
}

/// Sanitize Veo / Omni Flash prompts to avoid named-person and policy-trigger tokens.
pub fn sanitize_veo_prompt(prompt: &str) -> String {
    let mut out = prompt.to_string();
    let replacements = [
        ("Victor Kane's", "the detective's"),
        ("Victor Kane", "the detective"),
        ("Victor", "the detective"),
        ("Kane's", "the detective's"),
        ("Kane", "the detective"),
        ("Clara", "the woman"),
        ("Evelyn", "the woman"),
        ("Harlan", "the stranger"),
    ];
    for (old, new) in replacements {
        let pattern = format!("(?i){}", regex::escape(old));
        if let Ok(re) = Regex::new(&pattern) {
            out = re.replace_all(&out, new).into_owned();
        }
    }
    let policy_patterns = [
        r"(?i)\b(?:tax\s+)?delinquenc\w*\b",
        r"(?i)\btax(?:es)?\b",
        r"(?i)\bulcer\w*\b",
        r"(?i)\bbankrupt\w*\b",
        r"(?i)\bfraud\w*\b",
        r"(?i)\bcorrupt\w*\b",
        r"(?i)\blawsuit\w*\b",
        r"(?i)\billegal\w*\b",
        r"(?i)\bpolitic\w*\b",
        r"(?i)\belect\w*\b",
        r"(?i)\bprotest\w*\b",
        r"(?i)\bcriminal\w*\b",
        r"(?i)\bcrime\w*\b",
        r"(?i)\bgore\b",
        r"(?i)\btortur\w*\b",
    ];
    for pat in policy_patterns {
        if let Ok(re) = Regex::new(pat) {
            out = re.replace_all(&out, "").into_owned();
        }
    }
    if let Ok(re) = Regex::new(r"(?i),\s*no cuts,\s*no text overlays.*") {
        out = re.replace_all(&out, "").into_owned();
    }
    if let Ok(ws) = Regex::new(r"\s+") {
        out = ws.replace_all(&out, " ").into_owned();
    }
    out.trim().to_string()
}

/// Build the scene context prompt fed to the LLM for Veo motion prompt generation.
pub fn build_motion_prompt(scene: &JsonValue) -> String {
    let str_of = |key: &str| {
        scene
            .get(key)
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
    };
    let shot = {
        let s = str_of("shot");
        if s.is_empty() {
            "Cinematic horror medium shot"
        } else {
            s
        }
    };
    let visual = str_of("visual_description");
    let narration = str_of("narration");
    let story_beat = str_of("story_beat");
    let target_dur = scene
        .get("target_duration_seconds")
        .and_then(JsonValue::as_f64)
        .unwrap_or(6.0);
    let transition = str_of("transition");
    let shot_type = str_of("shot_type");
    let subject = str_of("subject");
    let environment = str_of("environment");
    let mood = str_of("mood");
    let reference = str_of("prompt");
    let emotional = str_of("emotional_direction");
    let blocking = str_of("blocking");
    let start_state = str_of("start_state");
    let end_state = str_of("end_state");
    let lighting = str_of("lighting");
    let audio_direction = str_of("audio_direction");
    let clip_dur = calc_flow_duration_s(Some(target_dur));
    let usable = target_dur.min(clip_dur as f64);
    let handle = (clip_dur as f64 - target_dur).max(0.0);

    let mut lines = vec![format!("Shot: {shot}")];
    if !shot_type.is_empty() {
        lines.push(format!("Shot type: {shot_type}"));
    }
    if !subject.is_empty() {
        lines.push(format!("Subject: {subject}"));
    }
    if !environment.is_empty() {
        lines.push(format!("Environment: {environment}"));
    }
    if !mood.is_empty() {
        lines.push(format!("Mood: {mood}"));
    }
    if !visual.is_empty() {
        lines.push(format!("Visual description: {visual}"));
    }
    let beat_text = if !story_beat.is_empty() {
        story_beat
    } else {
        narration
    };
    lines.push(format!("Narrative beat: {beat_text}"));
    if !narration.is_empty() && narration != story_beat {
        let excerpt: String = narration.chars().take(200).collect();
        lines.push(format!("Narration excerpt: {excerpt}"));
    }
    if !emotional.is_empty() {
        lines.push(format!("Emotional direction: {emotional}"));
    }
    if !blocking.is_empty() {
        lines.push(format!("Character blocking: {blocking}"));
    }
    if !start_state.is_empty() {
        lines.push(format!("Start state: {start_state}"));
    }
    if !end_state.is_empty() {
        lines.push(format!("End state: {end_state}"));
    }
    if !lighting.is_empty() {
        lines.push(format!("Lighting: {lighting}"));
    }
    if !audio_direction.is_empty() {
        lines.push(format!("Audio direction: {audio_direction}"));
    }
    if !reference.is_empty() {
        let r: String = reference.chars().take(1600).collect();
        lines.push(format!(
            "Starting frame reference image — description: {r}"
        ));
    }
    lines.push(format!(
        "Generated clip duration: {clip_dur}s — ALL timecodes MUST stay within 0-{clip_dur}s"
    ));
    lines.push(format!(
        "Scene target duration: {target_dur:.2}s — land the essential visual beat within the first {usable:.2}s"
    ));
    if handle > 0.05 {
        lines.push(format!(
            "Outgoing handle: {handle:.2}s of stable tail (after the beat) for the cut"
        ));
    }
    if !transition.is_empty() {
        lines.push(format!("Outgoing transition: {transition}"));
    }
    let context = lines.join("\n");
    format!(
        "SCENE INPUT:\n{context}\n\n\
         Direct the essential visual beat to land within the first {usable:.2} seconds. Follow FlowKit \
         multi-shot temporal breakdown rules; every timecode MUST stay within the generated clip duration \
         ({clip_dur}s — split it into 2-3 proportional segments, e.g. 0-3s, 3-6s for a 6s clip). Direct concrete physical action or \
         environmental movement in every temporal interval — NEVER rely on a passive slow push-in or zoom \
         onto a motionless object with nothing happening. Motivate camera movement from the action (tracking \
         shot, lateral dolly, pan following flashlight or subject, over-the-shoulder reveal, or in-camera \
         angle cut).\n\
         Do NOT add, remove, or change story events or character actions beyond the narrative beat and visual \
         description — you may choose pacing, camera work, and phrasing, not new story facts. Preserve the \
         specified shot/composition and the reference image's opening framing, character appearance, wardrobe, \
         and lighting; do not switch to a different shot type.\n\
         Write one final Veo 3.1 / Omni Flash image-to-video prompt in English. Match lighting and ambient \
         foley audio to the emotional beat (no speech or voiceover). Return only the prompt."
    )
}

fn load_veo_rules_doc() -> String {
    let candidates = [
        PathBuf::from("docs/veo-3.1-prompt-rules.md"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/veo-3.1-prompt-rules.md"),
    ];
    for c in candidates {
        if c.is_file() {
            if let Ok(text) = std::fs::read_to_string(&c) {
                return text;
            }
        }
    }
    String::new()
}

pub fn veo_video_prompt_messages(scene: &JsonValue) -> Vec<crate::contracts::ChatMessage> {
    let rules = load_veo_rules_doc();
    let system = format!(
        "{rules}\n\n\
         STRICT PRODUCTION REQUIREMENTS:\n\
         1. Output ONLY the raw prompt text in plain English.\n\
         2. Do NOT emit markdown fences (```text or ```), explanations, notes, or headings.\n\
         3. Follow the multi-shot temporal breakdown format (e.g., 0-3s: ... 3-6s: ... 6-8s: ...).\n\
         4. Keep the prompt dense, vivid, and concise (between 300 and 5000 characters).\n\
         5. Avoid real/celebrity names and policy-sensitive terms.\n\
         6. Audio MUST be ambient sound/foley ONLY — NEVER include speech, voiceover, spoken dialogue, whispering voices, or lip movement.\n\
         7. Every beat MUST show clear observable physical action or environmental movement (characters moving, turning, pulling doors, sweeping light, rippling water, shifting shadows) — NEVER produce a static shot that merely zooms or pushes in on a single still object.\n\
         8. Timecodes MUST stay within the generated clip duration given in SCENE INPUT.\n\
         9. Do NOT invent new story events or character actions beyond the narrative beat and visual description — only dramatize what is given.\n\
         10. Preserve the specified shot/framing and the reference image's continuity (composition, wardrobe, lighting); do not change the shot type."
    );
    vec![
        crate::contracts::ChatMessage::system(system),
        crate::contracts::ChatMessage::user(build_motion_prompt(scene)),
    ]
}

pub fn veo_video_prompt_plan_messages(scenes: &[JsonValue]) -> Vec<crate::contracts::ChatMessage> {
    let rules = load_veo_rules_doc();
    let system = format!(
        "{rules}\n\n\
         STRICT PRODUCTION REQUIREMENTS:\n\
         1. Output strictly a JSON object: {{\"scenes\": [{{\"number\": 1, \"motion_prompt\": \"...\"}}]}}.\n\
         2. Do NOT emit markdown fences (```json or ```), commentary, or notes.\n\
         3. Include every scene number provided in SCENES with a complete, production-ready motion prompt in English.\n\
         4. Follow the multi-shot temporal breakdown format (e.g. 0-3s, 3-6s, 6-8s or 0-4s, 4-8s).\n\
         5. Keep each prompt dense, atmospheric, and between 300 and 5000 characters. Avoid policy-sensitive terms.\n\
         6. Audio MUST be ambient sound/foley ONLY — NEVER include speech, voiceover, spoken dialogue, whispering voices, or lip movement.\n\
         7. Every beat MUST show clear observable physical action or environmental movement (characters moving, turning, pulling doors, sweeping light, rippling water, shifting shadows) — NEVER produce a static shot that merely zooms or pushes in on a single still object.\n\
         8. Timecodes MUST stay within each scene's generated clip duration given in SCENES.\n\
         9. Do NOT invent new story events or character actions beyond the narrative beat and visual description — only dramatize what is given.\n\
         10. Preserve each scene's specified shot/framing and the reference image's continuity (composition, wardrobe, lighting); do not change the shot type."
    );
    let inputs: Vec<JsonValue> = scenes
        .iter()
        .map(|s| {
            let take = |k: &str, max: usize| -> String {
                s.get(k)
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(max)
                    .collect()
            };
            let target = s
                .get("target_duration_seconds")
                .and_then(JsonValue::as_f64)
                .unwrap_or(6.0);
            let clip_dur = calc_flow_duration_s(Some(target));
            let mut input = json!({
                "number": s.get("number"),
                "shot": s.get("shot"),
                "shot_type": s.get("shot_type"),
                "subject": s.get("subject"),
                "environment": s.get("environment"),
                "mood": s.get("mood"),
                "visual_description": take("visual_description", 200),
                "story_beat": take("story_beat", 150),
                "narration": take("narration", 200),
                "emotional_direction": take("emotional_direction", 300),
                "blocking": take("blocking", 300),
                "start_state": take("start_state", 300),
                "end_state": take("end_state", 300),
                "lighting": take("lighting", 300),
                "audio_direction": take("audio_direction", 300),
                "starting_frame_reference": take("prompt", 1600),
                "target_duration_s": target,
                "generated_clip_duration_s": clip_dur,
                "transition": s.get("transition"),
            });
            if let Some(obj) = input.as_object_mut() {
                obj.retain(|_, v| !(v.is_null() || v.as_str().is_some_and(|t| t.is_empty())));
            }
            input
        })
        .collect();
    let user = format!(
        "Create every scene's Omni Flash / Veo 3.1 image-to-video prompt in one plan using FlowKit multi-shot \
         temporal breakdown rules (e.g., 0-3s, 3-6s, 6-8s). Return JSON only: \
         {{\"scenes\":[{{\"number\":1,\"motion_prompt\":\"...\"}}]}}. Include every supplied number exactly once.\n\nSCENES:\n{}",
        serde_json::to_string(&inputs).unwrap_or_else(|_| "[]".to_string())
    );
    vec![
        crate::contracts::ChatMessage::system(system),
        crate::contracts::ChatMessage::user(user),
    ]
}

/// Validate one-call LLM batch Veo prompt plan JSON.
pub fn parse_motion_prompt_plan(
    response: &str,
    scene_numbers: &HashSet<u32>,
) -> ProviderResult<BTreeMap<u32, String>> {
    let mut cleaned = response.trim();
    if let Some((_, rest)) = cleaned.split_once("```json") {
        cleaned = rest.split("```").next().unwrap_or(rest).trim();
    } else if let Some((_, rest)) = cleaned.split_once("```") {
        cleaned = rest.split("```").next().unwrap_or(rest).trim();
    }
    if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if end > start {
            cleaned = &cleaned[start..=end];
        }
    }
    let parsed: JsonValue = serde_json::from_str(cleaned).map_err(|_| {
        ProviderError::bad_output(
            "veo_plan",
            "LLM returned an invalid batch Veo prompt plan; no scene prompts were changed",
        )
    })?;
    let Some(items) = parsed.get("scenes").and_then(JsonValue::as_array) else {
        return Err(ProviderError::bad_output(
            "veo_plan",
            "LLM returned an invalid batch Veo prompt plan; missing 'scenes' array",
        ));
    };
    let mut prompts = BTreeMap::new();
    for item in items {
        let Some(num) = item
            .get("number")
            .and_then(JsonValue::as_u64)
            .map(|n| n as u32)
        else {
            return Err(ProviderError::bad_output(
                "veo_plan",
                "LLM batch Veo prompt plan contains invalid scene number",
            ));
        };
        let prompt = item
            .get("motion_prompt")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        prompts.insert(num, prompt);
    }
    let keys: HashSet<u32> = prompts.keys().copied().collect();
    if keys != *scene_numbers || prompts.values().any(|p| p.is_empty()) {
        return Err(ProviderError::bad_output(
            "veo_plan",
            "LLM batch Veo prompt plan must provide one non-empty prompt for every scene",
        ));
    }
    Ok(prompts)
}

/// Generate LLM-authored Veo 3.1 motion prompts in batches.
pub async fn generate_veo_prompt_plan(
    scenes: &[JsonValue],
    llm: &dyn LlmProvider,
    batch_size: usize,
    max_retries: usize,
) -> BTreeMap<u32, String> {
    let mut all_prompts = BTreeMap::new();
    if scenes.is_empty() {
        return all_prompts;
    }
    let mut sorted = scenes.to_vec();
    sorted.sort_by_key(|s| s.get("number").and_then(JsonValue::as_u64).unwrap_or(0));

    for batch in sorted.chunks(batch_size.max(1)) {
        let batch_nums: HashSet<u32> = batch
            .iter()
            .filter_map(|s| {
                s.get("number")
                    .and_then(JsonValue::as_u64)
                    .map(|n| n as u32)
            })
            .collect();
        let mut batch_prompts: Option<BTreeMap<u32, String>> = None;

        for attempt in 1..=max_retries.max(1) {
            let msgs = veo_video_prompt_plan_messages(batch);
            if let Ok(raw) = llm.generate(&msgs).await {
                if let Ok(parsed) = parse_motion_prompt_plan(&raw, &batch_nums) {
                    batch_prompts = Some(parsed);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis((1500 * attempt) as u64)).await;
        }

        let resolved = match batch_prompts {
            Some(p) => p,
            None => {
                let mut fallback = BTreeMap::new();
                for scene in batch {
                    let num = scene.get("number").and_then(JsonValue::as_u64).unwrap_or(0) as u32;
                    let single_msgs = veo_video_prompt_messages(scene);
                    let prompt = match llm.generate(&single_msgs).await {
                        Ok(raw) => raw
                            .trim()
                            .trim_start_matches("```text")
                            .trim_start_matches("```")
                            .trim_end_matches("```")
                            .trim()
                            .to_string(),
                        Err(_) => {
                            let shot = scene
                                .get("shot")
                                .and_then(JsonValue::as_str)
                                .unwrap_or("Medium close-up shot");
                            format!(
                                "{shot} with a slow cinematic push-in; the subject remains still, observing the dark surroundings \
                                 with subtle atmospheric dread; dim decaying interior enveloped in mist and shadow; \
                                 2.5D indie-horror dark-comic visual style, high contrast chiaroscuro lighting and desaturated tones; \
                                 ambient eerie drone, no speech; single continuous 8-second shot, no cuts, no text overlays, no subtitles, no morphing."
                            )
                        }
                    };
                    fallback.insert(num, prompt);
                }
                fallback
            }
        };
        all_prompts.extend(resolved);
    }
    all_prompts
}

/// Build a Nano Banana 2 image prompt using `studio_core`.
pub fn build_victor_kane_image_prompt(
    scene: &JsonValue,
    config: &studio_core::config_loader::StudioConfig,
) -> String {
    build_nanobanana_image_prompt(scene, None, config)
}

/// Generate a starting-frame PNG for one scene and return metadata JSON.
pub async fn generate_starting_frame(
    scene: &JsonValue,
    media: &dyn MediaProvider,
    output_dir: &Path,
    config: &studio_core::config_loader::StudioConfig,
) -> ProviderResult<JsonValue> {
    generate_starting_frame_with_refs(scene, media, &[], output_dir, config).await
}

/// Generate a starting-frame PNG with explicit multi-character reference images.
pub async fn generate_starting_frame_with_refs(
    scene: &JsonValue,
    media: &dyn MediaProvider,
    reference_images: &[PathBuf],
    output_dir: &Path,
    config: &studio_core::config_loader::StudioConfig,
) -> ProviderResult<JsonValue> {
    let in_frame = character_present(scene, config);
    let existing = scene
        .get("prompt")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let existing_valid = !existing.is_empty()
        && validate_image_prompt(existing)
            .map(|errs| errs.is_empty())
            .unwrap_or(false);

    let prompt = if existing_valid {
        existing.to_string()
    } else {
        build_nanobanana_image_prompt_for_mode(scene, None, config, "flow")
    };
    let _ = in_frame;

    let scene_num = scene.get("number").and_then(JsonValue::as_u64).unwrap_or(1) as u32;
    let frame_path = output_dir.join(format!("scene-{scene_num:03}.png"));
    std::fs::create_dir_all(output_dir)?;

    let result_path = if reference_images.is_empty() {
        media.generate_image(&prompt, &frame_path).await?
    } else {
        media
            .generate_image_with_references(&prompt, reference_images, &frame_path)
            .await?
    };
    let size = std::fs::metadata(&result_path)
        .map(|m| m.len())
        .unwrap_or(0);
    if !result_path.is_file() || size == 0 {
        return Err(ProviderError::bad_output(
            media.name(),
            format!(
                "Starting frame generation produced no file: {}",
                result_path.display()
            ),
        ));
    }

    let (model_used, fallback_from) = match media.last_model_info() {
        Some((model, fallback_from)) => (model, fallback_from),
        None => (String::new(), None),
    };
    Ok(json!({
        "path": result_path.to_string_lossy(),
        "prompt": prompt,
        "provider": media.name(),
        "model": model_used,
        "fallback_from": fallback_from,
        "scene_number": scene_num,
        "in_frame": in_frame,
        "reference_count": reference_images.len(),
    }))
}

// ---------------------------------------------------------------------------
// GoogleFlowCDPMediaProvider (spawns npx tsx scripts/google-flow-cdp-runner.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct GoogleFlowCDPMediaProvider {
    pub settings: CanvasCDPSettings,
}

impl GoogleFlowCDPMediaProvider {
    pub fn new(settings: CanvasCDPSettings) -> Self {
        Self { settings }
    }

    pub fn resolve_runner_path(&self) -> PathBuf {
        if !self.settings.flow_runner_path.is_empty() {
            PathBuf::from(&self.settings.flow_runner_path)
        } else {
            PathBuf::from("scripts/google-flow-cdp-runner.ts")
        }
    }

    pub fn build_runner_args(
        &self,
        media_kind: &str,
        prompt: &str,
        output_path: &Path,
        url: &str,
        upload_path: Option<&Path>,
        duration_s: Option<u32>,
    ) -> Vec<String> {
        let runner_path = self.resolve_runner_path();
        let sanitized_prompt = prompt
            .replace('"', "'")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut args = vec![
            "--yes".to_string(),
            "tsx".to_string(),
            runner_path.to_string_lossy().into_owned(),
            "--prompt".to_string(),
            sanitized_prompt,
            "--mode".to_string(),
            media_kind.to_string(),
            "--aspectRatio".to_string(),
            self.settings.flow_aspect_ratio.clone(),
            "--output".to_string(),
            output_path.to_string_lossy().into_owned(),
            "--cdp".to_string(),
            self.settings.cdp_url.clone(),
            "--projectUrl".to_string(),
            url.to_string(),
        ];
        if media_kind == "image" {
            args.push("--model".to_string());
            args.push(self.settings.flow_model_image.clone());
        } else {
            let clamped = clamp_video_duration(duration_s, self.settings.flow_video_duration);
            args.extend([
                "--model".to_string(),
                self.settings.flow_model_video.clone(),
                "--resolution".to_string(),
                self.settings.flow_video_resolution.clone(),
                "--duration".to_string(),
                clamped.to_string(),
                "--videoInputMode".to_string(),
                self.settings.flow_video_input_mode.clone(),
            ]);
        }
        if let Some(up) = upload_path {
            args.push("--media".to_string());
            args.push(up.to_string_lossy().into_owned());
        }
        args
    }

    async fn run_cdp_runner(
        &self,
        media_kind: &str,
        prompt: &str,
        output_path: &Path,
        url: &str,
        upload_path: Option<&Path>,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        let runner_path = self.resolve_runner_path();
        if !runner_path.is_file() {
            return Err(ProviderError::config(
                "google_flow_cdp",
                format!(
                    "Google Flow CDP runner script not found: {}",
                    runner_path.display()
                ),
            ));
        }
        let npx_bin = if cfg!(windows) {
            which::which("npx.cmd").or_else(|_| which::which("npx"))
        } else {
            which::which("npx")
        }
        .map_err(|_| {
            ProviderError::unavailable(
                "google_flow_cdp",
                "Google Flow CDP runner requires Node.js / npx, but 'npx' was not found on PATH",
            )
        })?;

        let args = self.build_runner_args(
            media_kind,
            prompt,
            output_path,
            url,
            upload_path,
            duration_s,
        );
        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let timeout_s = self.settings.timeout_seconds.max(600);
        let mut cmd = Command::new(npx_bin);
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(timeout_s), cmd.output())
            .await
            .map_err(|_| {
                ProviderError::unavailable(
                    "google_flow_cdp",
                    format!("Google Flow CDP runner timed out after {timeout_s}s"),
                )
            })?
            .map_err(|e| {
                ProviderError::unavailable(
                    "google_flow_cdp",
                    format!("Google Flow CDP runner spawn failed: {e}"),
                )
            })?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let tail: String = stderr
                .trim()
                .chars()
                .rev()
                .take(500)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(ProviderError::bad_output(
                "google_flow_cdp",
                format!(
                    "Google Flow CDP runner failed (exit {:?}): {tail}",
                    out.status.code()
                ),
            ));
        }
        let size = std::fs::metadata(output_path).map(|m| m.len()).unwrap_or(0);
        if !output_path.is_file() || size == 0 {
            return Err(ProviderError::bad_output(
                "google_flow_cdp",
                format!(
                    "Google Flow CDP runner completed but output artifact missing/empty: {}",
                    output_path.display()
                ),
            ));
        }
        Ok(output_path.to_path_buf())
    }
}

#[async_trait]
impl MediaProvider for GoogleFlowCDPMediaProvider {
    fn name(&self) -> &str {
        "google_flow_cdp"
    }

    async fn generate_image(&self, prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        if self.settings.image_url.is_empty() {
            return Err(ProviderError::config(
                "google_flow_cdp",
                "NIGHTMARE_CANVAS_IMAGE_URL must be configured for Google Flow image generation",
            ));
        }
        let ref_path = PathBuf::from(&self.settings.flow_character_reference_path);
        let ref_errs = validate_reference_image(&ref_path);
        if !ref_errs.is_empty() {
            return Err(ProviderError::invalid_input(
                "google_flow_cdp",
                format!(
                    "Character reference image validation failed: {}",
                    ref_errs.join("; ")
                ),
            ));
        }
        let result = self
            .run_cdp_runner(
                "image",
                prompt.trim(),
                output_path,
                &self.settings.image_url,
                Some(&ref_path),
                None,
            )
            .await?;
        let img_errs = validate_generated_image(&result, Some(&ref_path));
        if !img_errs.is_empty() {
            return Err(ProviderError::bad_output(
                "google_flow_cdp",
                format!(
                    "Generated scene image failed validation: {}",
                    img_errs.join("; ")
                ),
            ));
        }
        Ok(result)
    }

    async fn generate_video(
        &self,
        image_path: &Path,
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        if !image_path.is_file() {
            return Err(ProviderError::invalid_input(
                "google_flow_cdp",
                format!("Source image is missing: {}", image_path.display()),
            ));
        }
        if self.settings.video_url.is_empty() {
            return Err(ProviderError::config(
                "google_flow_cdp",
                "NIGHTMARE_CANVAS_VIDEO_URL must be configured for Google Flow video generation",
            ));
        }
        let clean = sanitize_veo_prompt(motion_prompt);
        let result = self
            .run_cdp_runner(
                "video",
                &clean,
                output_path,
                &self.settings.video_url,
                Some(image_path),
                duration_s,
            )
            .await?;
        let vid_errs = validate_generated_video(&result);
        if !vid_errs.is_empty() {
            return Err(ProviderError::bad_output(
                "google_flow_cdp",
                format!(
                    "Generated scene video failed validation: {}",
                    vid_errs.join("; ")
                ),
            ));
        }
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// KiraAIMediaProvider
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct KiraAIMediaProvider {
    pub settings: CanvasCDPSettings,
}

impl std::fmt::Debug for KiraAIMediaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KiraAIMediaProvider")
            .field("base", &safe_endpoint(&self.settings.kira_api_base))
            .finish()
    }
}

impl KiraAIMediaProvider {
    pub fn new(settings: CanvasCDPSettings) -> Self {
        Self { settings }
    }
}

#[async_trait]
impl MediaProvider for KiraAIMediaProvider {
    fn name(&self) -> &str {
        "kira_api"
    }

    async fn generate_image(&self, prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        let key = self.settings.kira_api_key.trim();
        if key.is_empty() {
            return Err(ProviderError::config(
                "kira_api",
                "KIRA_API_KEY must be configured for Kira AI media generation",
            ));
        }
        let base = self.settings.kira_api_base.trim_end_matches('/');
        let url = format!("{base}/images/generations");
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_string(), format!("Bearer {key}"));
        let client = build_http_client(self.settings.timeout_seconds.max(30) as f64)?;

        let mut last_err: Option<ProviderError> = None;
        for model in ["kira-3.0-image", "kira-2.0-image"] {
            let payload = json!({"model": model, "prompt": prompt, "n": 1, "size": "1024x1024"});
            for _ in 0..3 {
                match crate::adapters::base::http_post_json_value(
                    &url,
                    &payload,
                    &headers,
                    self.settings.timeout_seconds.max(30) as f64,
                    "kira_api",
                )
                .await
                {
                    Ok(data) => {
                        let first = data
                            .get("data")
                            .and_then(JsonValue::as_array)
                            .and_then(|a| a.first())
                            .ok_or_else(|| {
                                ProviderError::bad_output(
                                    "kira_api",
                                    format!("Kira image generation returned empty data: {data}"),
                                )
                            })?;
                        let bytes = if let Some(b64) =
                            first.get("b64_json").and_then(JsonValue::as_str)
                        {
                            base64::engine::general_purpose::STANDARD
                                .decode(b64.trim())
                                .map_err(|e| {
                                    ProviderError::bad_output(
                                        "kira_api",
                                        format!("Invalid b64_json: {e}"),
                                    )
                                })?
                        } else if let Some(img_url) = first.get("url").and_then(JsonValue::as_str) {
                            let resp = client.get(img_url).send().await.map_err(|e| {
                                ProviderError::unavailable(
                                    "kira_api",
                                    strip_url_credentials(&e.to_string()),
                                )
                            })?;
                            resp.bytes().await.map(|b| b.to_vec()).map_err(|e| {
                                ProviderError::unavailable("kira_api", e.to_string())
                            })?
                        } else {
                            return Err(ProviderError::bad_output(
                                "kira_api",
                                "Kira image response missing b64_json and url",
                            ));
                        };
                        if let Some(parent) =
                            output_path.parent().filter(|p| !p.as_os_str().is_empty())
                        {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(output_path, bytes)?;
                        return Ok(output_path.to_path_buf());
                    }
                    Err(err @ ProviderError::Throttled { .. }) => {
                        if err.message().contains("RESOURCE_EXHAUSTED") {
                            last_err = Some(err);
                            break;
                        }
                        last_err = Some(err);
                        tokio::time::sleep(Duration::from_secs(8)).await;
                    }
                    Err(err) => {
                        last_err = Some(err);
                        break;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            ProviderError::unavailable("kira_api", "Kira image generation failed across models")
        }))
    }

    async fn generate_video(
        &self,
        image_path: &Path,
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        if !image_path.is_file() {
            return Err(ProviderError::invalid_input(
                "kira_api",
                format!("Source image is missing: {}", image_path.display()),
            ));
        }
        let key = self.settings.kira_api_key.trim();
        if key.is_empty() {
            return Err(ProviderError::config(
                "kira_api",
                "KIRA_API_KEY must be configured for Kira AI video generation",
            ));
        }
        let img_b64 = base64::engine::general_purpose::STANDARD.encode(std::fs::read(image_path)?);
        let base = self.settings.kira_api_base.trim_end_matches('/');
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_string(), format!("Bearer {key}"));
        let dur = clamp_video_duration(duration_s, 6);
        let payload = json!({
            "model": "kira-3.0-video",
            "prompt": motion_prompt,
            "duration": dur,
            "aspect_ratio": "16:9",
            "reference_images": [{"data": img_b64, "mime_type": mime_for_image_path(image_path)}],
        });
        let init_data = crate::adapters::base::http_post_json_value(
            &format!("{base}/videos/generations"),
            &payload,
            &headers,
            self.settings.timeout_seconds.max(30) as f64,
            "kira_api",
        )
        .await?;
        let op_id = init_data
            .get("id")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        if op_id.is_empty() {
            return Err(ProviderError::bad_output(
                "kira_api",
                format!("Kira video generation returned no operation ID: {init_data}"),
            ));
        }
        let poll_url = format!("{base}/videos/operations/{op_id}");
        let deadline = Instant::now() + Duration::from_secs(self.settings.timeout_seconds.max(30));
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let poll_data =
                match crate::adapters::base::http_get_json(&poll_url, &headers, 30.0, "kira_api")
                    .await
                {
                    Ok(d) => d,
                    Err(_) => continue,
                };
            if poll_data
                .get("done")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false)
            {
                if poll_data.get("status").and_then(JsonValue::as_str) == Some("failed") {
                    let err_txt = poll_data
                        .get("error")
                        .map(JsonValue::to_string)
                        .unwrap_or_else(|| "unknown".to_string());
                    return Err(ProviderError::bad_output(
                        "kira_api",
                        format!("Kira video generation failed: {err_txt}"),
                    ));
                }
                if let Some(b64) = poll_data
                    .get("data")
                    .and_then(JsonValue::as_array)
                    .and_then(|a| a.first())
                    .and_then(|f| f.get("b64_json"))
                    .and_then(JsonValue::as_str)
                {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(b64.trim())
                        .map_err(|e| {
                            ProviderError::bad_output(
                                "kira_api",
                                format!("Invalid video b64_json: {e}"),
                            )
                        })?;
                    if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty())
                    {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(output_path, bytes)?;
                    return Ok(output_path.to_path_buf());
                }
                return Err(ProviderError::bad_output(
                    "kira_api",
                    "Kira video operation completed without video data",
                ));
            }
        }
        Err(ProviderError::unavailable(
            "kira_api",
            format!(
                "Kira video generation timed out after {}s for op {op_id}",
                self.settings.timeout_seconds
            ),
        ))
    }
}

// ---------------------------------------------------------------------------
// GoogleVeoMediaProvider — NO pink noise / still-image animation fallback!
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct GoogleVeoMediaProvider {
    pub settings: CanvasCDPSettings,
    pub models: Vec<String>,
}

impl std::fmt::Debug for GoogleVeoMediaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleVeoMediaProvider")
            .field("base_url", &safe_endpoint(&self.settings.veo_base_url))
            .field("models", &self.models)
            .finish()
    }
}

impl GoogleVeoMediaProvider {
    pub fn new(settings: CanvasCDPSettings) -> Self {
        Self {
            settings,
            models: vec![
                "veo-3.1-lite-generate-preview".to_string(),
                "veo-3.1-generate-preview".to_string(),
                "veo-3.1-fast-generate-preview".to_string(),
            ],
        }
    }
}

#[async_trait]
impl MediaProvider for GoogleVeoMediaProvider {
    fn name(&self) -> &str {
        "google_veo"
    }

    async fn generate_image(&self, prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        let key = self.settings.google_api_key.trim();
        if key.is_empty() {
            return Err(ProviderError::config(
                "google_veo",
                "GOOGLE_API_KEY / NIGHTMARE_VEO_API_KEY must be configured for Google Veo provider",
            ));
        }
        let base = self.settings.veo_base_url.trim_end_matches('/');
        let url = format!("{base}/v1beta/models/imagen-3.0-generate-002:predict?key={key}");
        let payload = json!({
            "instances": [{"prompt": prompt}],
            "parameters": {"sampleCount": 1, "aspectRatio": "16:9"},
        });
        let headers = BTreeMap::new();
        let data = crate::adapters::base::http_post_json_value(
            &url,
            &payload,
            &headers,
            self.settings.timeout_seconds.max(30) as f64,
            "google_veo",
        )
        .await?;
        let b64 = data
            .get("predictions")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .and_then(|p| p.get("bytesBase64Encoded"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                ProviderError::bad_output("google_veo", "Imagen 3 returned empty prediction")
            })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|e| {
                ProviderError::bad_output("google_veo", format!("Invalid Imagen 3 base64: {e}"))
            })?;
        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(output_path, bytes)?;
        Ok(output_path.to_path_buf())
    }

    async fn generate_video(
        &self,
        image_path: &Path,
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        if !image_path.is_file() {
            return Err(ProviderError::invalid_input(
                "google_veo",
                format!("Source image is missing: {}", image_path.display()),
            ));
        }
        let key = self.settings.google_api_key.trim();
        if key.is_empty() {
            return Err(ProviderError::config(
                "google_veo",
                "GOOGLE_API_KEY / NIGHTMARE_VEO_API_KEY must be configured for Google Veo provider",
            ));
        }

        let img_b64 = base64::engine::general_purpose::STANDARD.encode(std::fs::read(image_path)?);
        let sanitized = sanitize_veo_prompt(motion_prompt);
        let dur = clamp_video_duration(duration_s, 6);
        let base = self.settings.veo_base_url.trim_end_matches('/');
        let headers = BTreeMap::new();
        let client = build_http_client(60.0)?;
        let mut saw_quota = false;
        let mut last_err: Option<ProviderError> = None;

        for model in &self.models {
            let url = format!("{base}/v1beta/models/{model}:predictLongRunning?key={key}");
            let body = json!({
                "instances": [{
                    "prompt": sanitized,
                    "image": {"bytesBase64Encoded": img_b64, "mimeType": mime_for_image_path(image_path)},
                }],
                "parameters": {"aspectRatio": "16:9", "durationSeconds": dur},
            });
            let res = match crate::adapters::base::http_post_json_value(
                &url,
                &body,
                &headers,
                45.0,
                "google_veo",
            )
            .await
            {
                Ok(v) => v,
                Err(err @ ProviderError::Throttled { .. })
                | Err(err @ ProviderError::QuotaExceeded { .. }) => {
                    saw_quota = true;
                    last_err = Some(err);
                    continue;
                }
                Err(err) => return Err(err),
            };
            let op_name = res.get("name").and_then(JsonValue::as_str).unwrap_or("");
            if op_name.is_empty() {
                continue;
            }
            let deadline =
                Instant::now() + Duration::from_secs(self.settings.timeout_seconds.max(30));
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let poll_url = format!("{base}/v1beta/{op_name}?key={key}");
                let p_res =
                    crate::adapters::base::http_get_json(&poll_url, &headers, 30.0, "google_veo")
                        .await?;
                if p_res
                    .get("done")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false)
                {
                    let uri = p_res
                        .get("response")
                        .and_then(|r| r.get("generateVideoResponse"))
                        .and_then(|g| g.get("generatedSamples"))
                        .and_then(JsonValue::as_array)
                        .and_then(|a| a.first())
                        .and_then(|s| s.get("video"))
                        .and_then(|v| v.get("uri"))
                        .and_then(JsonValue::as_str)
                        .unwrap_or("");
                    if !uri.is_empty() {
                        let sep = if uri.contains('?') { '&' } else { '?' };
                        let dl_url = format!("{uri}{sep}key={key}");
                        let resp = client.get(&dl_url).send().await.map_err(|e| {
                            ProviderError::unavailable(
                                "google_veo",
                                format!(
                                    "Failed downloading Veo video from {}: {}",
                                    safe_endpoint(&dl_url),
                                    strip_url_credentials(&e.to_string())
                                ),
                            )
                        })?;
                        if !resp.status().is_success() {
                            return Err(classify_http_status(
                                resp.status().as_u16(),
                                &String::from_utf8_lossy(&resp.bytes().await.unwrap_or_default()),
                                "google_veo",
                                &dl_url,
                            ));
                        }
                        let bytes = resp
                            .bytes()
                            .await
                            .map_err(|e| ProviderError::unavailable("google_veo", e.to_string()))?;
                        if let Some(parent) =
                            output_path.parent().filter(|p| !p.as_os_str().is_empty())
                        {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(output_path, bytes)?;
                        return Ok(output_path.to_path_buf());
                    }
                    break;
                }
            }
        }

        // CRITICAL INVARIANT: NEVER fall back to still-image animation / pink noise!
        if saw_quota {
            let detail = last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "all Veo model tiers exhausted quota".to_string());
            return Err(ProviderError::quota_exceeded(
                "google_veo",
                format!("Google Veo quota exhausted across all model tiers (no pink-noise fallback): {detail}"),
            ));
        }
        Err(ProviderError::unavailable(
            "google_veo",
            "Google Veo video generation failed across all model tiers (no pink-noise fallback)",
        ))
    }
}

/// Resolve the configured `MediaProvider` from `config/providers.yaml`.
pub fn configured_media_provider(
    settings: &CanvasCDPSettings,
    config_root: Option<&Path>,
) -> ProviderResult<Arc<dyn MediaProvider>> {
    let reg = default_registry(config_root)?;
    reg.media_provider(&settings.media_mode, Some(settings.clone()))
}

/// Return safe readiness metadata without leaking URLs, keys, or browser state.
pub fn public_media_status(settings: &CanvasCDPSettings) -> JsonValue {
    let mode = settings.media_mode.as_str();
    let configured = match mode {
        "canvas_cdp" => {
            !settings.cdp_url.is_empty()
                && !settings.image_url.is_empty()
                && !settings.video_url.is_empty()
        }
        "google_flow_cdp" => {
            !settings.cdp_url.is_empty()
                && !settings.image_url.is_empty()
                && !settings.video_url.is_empty()
                && Path::new(&settings.flow_character_reference_path).is_file()
        }
        "kira_api" => !settings.kira_api_key.is_empty(),
        "google_veo" | "google_veo_api" => !settings.google_api_key.is_empty(),
        "muse2api" => !settings.muse2api_url.is_empty() && !settings.muse2api_api_key.is_empty(),
        _ => false,
    };
    json!({
        "mode": settings.media_mode,
        "configured": configured,
    })
}

// ---------------------------------------------------------------------------
// Muse2ApiMediaProvider (OpenAI-compatible Meta Muse gateway on :18610)
// ---------------------------------------------------------------------------

/// Return true when a `muse2api` model ID targets the built-in Google Flow bridge.
pub fn is_flow_bridge_model(model: &str) -> bool {
    model.trim().to_ascii_lowercase().starts_with("flow-")
}

/// Clamp video duration per `muse-flow2api/API.md` while keeping the hard `<= 10s` cap:
/// - `flow-video`: `3..=10` seconds
/// - `muse-video` / `muse-video-2.0`: `4..=10` seconds
pub fn clamp_muse2api_duration_for_model(
    model: &str,
    duration_s: Option<u32>,
    default: u32,
) -> u32 {
    let min_s = if is_flow_bridge_model(model) { 3 } else { 4 };
    duration_s
        .filter(|&d| d > 0)
        .unwrap_or(default.max(min_s))
        .clamp(min_s, MAX_VIDEO_DURATION_S)
}

/// Clamp video duration for default `muse-video` (`4..=MAX_VIDEO_DURATION_S`, preserving `5`s).
pub fn clamp_muse2api_duration(duration_s: Option<u32>, default: u32) -> u32 {
    clamp_muse2api_duration_for_model("muse-video", duration_s, default)
}

/// Maximum duration (seconds) supported by Muse Video 2.0 multi-shot clips.
pub const MUSE_MULTISHOT_MAX_DURATION_S: u32 = 30;

/// Clamp multi-shot video duration by model:
/// - `flow-video`: `3..=10` seconds (preserves AGENTS.md §4.7 Google Flow cap)
/// - `muse-video` / `muse-video-2.0`: `4..=30` seconds
pub fn clamp_multishot_duration_for_model(
    model: &str,
    duration_s: Option<u32>,
    default: u32,
) -> u32 {
    let (min_s, max_s) = if is_flow_bridge_model(model) {
        (3, MAX_VIDEO_DURATION_S)
    } else {
        (4, MUSE_MULTISHOT_MAX_DURATION_S)
    };
    duration_s
        .filter(|&d| d > 0)
        .unwrap_or(default.max(min_s))
        .clamp(min_s, max_s)
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

/// Encode an image file into a base64 data URI, sniffing real magic bytes first.
pub fn image_file_to_data_uri(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let mime = sniff_image_mime(&bytes).unwrap_or_else(|| mime_for_image_path(path));
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

fn is_same_origin(base_url: &str, target_url: &str) -> bool {
    let Ok(base) = url::Url::parse(base_url) else {
        return false;
    };
    let Ok(target) = url::Url::parse(target_url) else {
        return false;
    };
    base.scheme() == target.scheme()
        && base.host_str() == target.host_str()
        && base.port_or_known_default() == target.port_or_known_default()
}

fn resolve_media_url(base_url: &str, raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    let base = base_url.trim_end_matches('/');
    if trimmed.starts_with('/') {
        format!("{base}{trimmed}")
    } else {
        format!("{base}/{trimmed}")
    }
}

fn extract_muse2api_video_url(payload: &JsonValue) -> Option<String> {
    for ptr in [
        payload.get("video_url"),
        payload.get("url"),
        payload.get("video").and_then(|v| v.get("url")),
        payload.get("output").and_then(|v| v.get("url")),
        payload.get("output").and_then(|v| v.get("video_url")),
        payload.get("result").and_then(|v| v.get("url")),
        payload.get("result").and_then(|v| v.get("video_url")),
        payload
            .get("data")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .and_then(|v| v.get("url")),
        payload
            .get("urls")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first()),
    ] {
        if let Some(s) = ptr.and_then(JsonValue::as_str).map(str::trim) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn classify_muse2api_task_error(msg: &str) -> ProviderError {
    let low = msg.to_ascii_lowercase();
    if low.contains("quota") || low.contains("credit") || low.contains("limit reached") {
        ProviderError::quota_exceeded("muse2api", strip_url_credentials(msg))
    } else if low.contains("429") || low.contains("rate limit") || low.contains("throttle") {
        ProviderError::throttled("muse2api", strip_url_credentials(msg))
    } else {
        ProviderError::unavailable("muse2api", strip_url_credentials(msg))
    }
}

/// Media provider calling `muse2api` (`POST /v1/images/generations`, `POST /v1/videos`,
/// `GET /v1/videos/{task_id}`, and `GET /v1/videos/{task_id}/content` fallback).
#[derive(Debug, Clone)]
pub struct Muse2ApiMediaProvider {
    pub settings: CanvasCDPSettings,
    last_trace: Arc<Mutex<Option<(String, Option<String>)>>>,
}

impl Muse2ApiMediaProvider {
    pub fn new(settings: CanvasCDPSettings) -> Self {
        Self {
            settings,
            last_trace: Arc::new(Mutex::new(None)),
        }
    }

    fn record_trace(&self, model: &str, fallback_from: Option<&str>) {
        if let Ok(mut guard) = self.last_trace.lock() {
            *guard = Some((model.to_string(), fallback_from.map(str::to_string)));
        }
    }

    fn model_candidates(&self, is_video: bool) -> Vec<String> {
        let (primary, fallbacks) = if is_video {
            (
                self.settings.muse2api_video_model.trim().to_string(),
                self.settings.muse2api_video_fallback_models.clone(),
            )
        } else {
            (
                self.settings.muse2api_image_model.trim().to_string(),
                self.settings.muse2api_image_fallback_models.clone(),
            )
        };
        let primary = if primary.is_empty() {
            if is_video { "muse-video" } else { "muse-image" }.to_string()
        } else {
            primary
        };
        let mut out = vec![primary.clone()];
        out.extend(crate::models::normalize_model_list(Some(&primary), fallbacks));
        out
    }

    /// Skip a configured primary that the health snapshot marks dead when an alive fallback exists.
    async fn apply_health_skip(&self, is_video: bool, candidates: Vec<String>) -> Vec<String> {
        if candidates.len() < 2 {
            return candidates;
        }
        let primary = candidates[0].clone();
        let needed = flow_video_needed_credits(
            self.settings.muse2api_video_duration,
            &self.settings.muse2api_video_resolution,
        );
        let llm = ProviderSettings::from_environment();
        let snapshot =
            crate::models::models_snapshot_cached(&self.settings, &llm, needed, false).await;
        let Some(primary_alive) =
            crate::models::model_alive_in_snapshot(&snapshot, is_video, &primary)
        else {
            return candidates;
        };
        if primary_alive {
            return candidates;
        }
        if let Some(alive) = candidates[1..].iter().find(|m| {
            crate::models::model_alive_in_snapshot(&snapshot, is_video, m) == Some(true)
        }) {
            tracing::warn!(
                primary = %primary,
                fallback = %alive,
                "Primary model is not alive in health snapshot; skipping to alive fallback"
            );
            let mut out = vec![alive.clone()];
            out.extend(
                candidates
                    .iter()
                    .filter(|m| *m != alive && **m != primary)
                    .cloned(),
            );
            return out;
        }
        candidates
    }

    fn base_and_key(&self) -> ProviderResult<(String, String)> {
        let base = self.settings.muse2api_url.trim_end_matches('/').to_string();
        if base.is_empty() {
            return Err(ProviderError::config(
                "muse2api",
                "Chưa cấu hình NIGHTMARE_MUSE2API_URL.",
            ));
        }
        let key = self.settings.muse2api_api_key.trim().to_string();
        if key.is_empty() {
            return Err(ProviderError::config(
                "muse2api",
                "Chưa cấu hình MUSE2API_KEY. Đặt MUSE2API_KEY trong môi trường hoặc .env.",
            ));
        }
        Ok((base, key))
    }

    async fn download_bytes(
        &self,
        client: &reqwest::Client,
        base: &str,
        raw_url: &str,
        key: &str,
    ) -> ProviderResult<Vec<u8>> {
        let resolved = resolve_media_url(base, raw_url);
        let mut req = client.get(&resolved);
        // Never forward Bearer tokens to foreign hosts (e.g. signed CDN URLs).
        if is_same_origin(base, &resolved) {
            req = req.bearer_auth(key);
        }
        let resp = req.send().await.map_err(|e| {
            ProviderError::unavailable(
                "muse2api",
                format!(
                    "Failed downloading media from {}: {}",
                    safe_endpoint(&resolved),
                    strip_url_credentials(&e.to_string())
                ),
            )
        })?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| ProviderError::unavailable("muse2api", e.to_string()))?;
        if !(200..300).contains(&status) {
            let body = String::from_utf8_lossy(&bytes);
            return Err(classify_http_status(status, &body, "muse2api", &resolved));
        }
        if bytes.is_empty() {
            return Err(ProviderError::bad_output(
                "muse2api",
                format!("Downloaded empty media from {}", safe_endpoint(&resolved)),
            ));
        }
        Ok(bytes.to_vec())
    }

    fn write_artifact(output_path: &Path, bytes: &[u8]) -> ProviderResult<PathBuf> {
        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let wants_png = output_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("png"))
            .unwrap_or(false);
        let needs_transcode =
            wants_png && matches!(sniff_image_mime(bytes), Some("image/webp" | "image/jpeg"));
        if needs_transcode {
            let decoded = image::load_from_memory(bytes).map_err(|e| {
                ProviderError::bad_output(
                    "muse2api",
                    format!("Failed decoding non-PNG image bytes for PNG output: {e}"),
                )
            })?;
            let mut png_bytes = std::io::Cursor::new(Vec::new());
            decoded
                .write_to(&mut png_bytes, image::ImageFormat::Png)
                .map_err(|e| {
                    ProviderError::bad_output(
                        "muse2api",
                        format!("Failed encoding transcoded PNG image: {e}"),
                    )
                })?;
            std::fs::write(output_path, png_bytes.into_inner())?;
        } else {
            std::fs::write(output_path, bytes)?;
        }
        Ok(output_path.to_path_buf())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_video_task(
        &self,
        client: &reqwest::Client,
        base: &str,
        key: &str,
        create_url: &str,
        payload: &JsonValue,
        output_path: &Path,
        poll_interval: Duration,
        flow_mode: bool,
    ) -> ProviderResult<PathBuf> {
        let backoff_base = self
            .settings
            .muse2api_poll_interval_seconds
            .clamp(0.05, 5.0);
        let mut create_status = 0u16;
        let mut create_raw = Vec::new();
        let mut create_retry_after: Option<i64> = None;
        let mut last_create_err: Option<String> = None;
        for attempt in 1..=4u32 {
            match client
                .post(create_url)
                .bearer_auth(key)
                .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
                .json(payload)
                .send()
                .await
            {
                Ok(create_resp) => {
                    last_create_err = None;
                    create_status = create_resp.status().as_u16();
                    create_retry_after = parse_retry_after_secs(create_resp.headers());
                    create_raw = create_resp.bytes().await.unwrap_or_default().to_vec();
                    let retryable = if flow_mode {
                        matches!(create_status, 502 | 503 | 504) && attempt < 4
                    } else {
                        matches!(create_status, 429 | 502 | 503 | 504) && attempt < 4
                    };
                    if retryable {
                        tokio::time::sleep(Duration::from_secs_f64(backoff_base * attempt as f64))
                            .await;
                        continue;
                    }
                    break;
                }
                Err(e) => {
                    last_create_err = Some(strip_url_credentials(&e.to_string()));
                    if attempt < 4 {
                        tokio::time::sleep(Duration::from_secs_f64(backoff_base * attempt as f64))
                            .await;
                        continue;
                    }
                }
            }
        }
        if let Some(err_msg) = last_create_err {
            return Err(ProviderError::unavailable(
                "muse2api",
                format!(
                    "muse2api video request to {} failed: {err_msg}",
                    safe_endpoint(create_url)
                ),
            ));
        }
        if !(200..300).contains(&create_status) {
            let body = String::from_utf8_lossy(&create_raw).into_owned();
            if flow_mode {
                let trimmed = body.chars().take(400).collect::<String>();
                if create_status == 429 {
                    return Err(ProviderError::throttled_until(
                        "muse2api",
                        format!(
                            "Google Flow throttle creating video at {}: {}",
                            safe_endpoint(create_url),
                            strip_url_credentials(&trimmed)
                        ),
                        throttle_retry_at(create_retry_after, unix_now_secs()),
                    ));
                }
                if is_flow_quota_error(create_status, &body) {
                    return Err(ProviderError::quota_exceeded(
                        "muse2api",
                        strip_url_credentials(&trimmed),
                    ));
                }
            }
            return Err(classify_http_status(
                create_status,
                &body,
                "muse2api",
                create_url,
            ));
        }

        let created: JsonValue = serde_json::from_slice(&create_raw).map_err(|e| {
            ProviderError::bad_output("muse2api", format!("Invalid muse2api video JSON: {e}"))
        })?;
        let task_id = created
            .get("id")
            .or_else(|| created.get("task_id"))
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ProviderError::bad_output(
                    "muse2api",
                    "muse2api video response missing task id (`id` or `task_id`)",
                )
            })?
            .to_string();

        let poll_url = format!("{base}/v1/videos/{task_id}");
        let content_url = format!("{base}/v1/videos/{task_id}/content");
        let deadline = Instant::now()
            + Duration::from_secs(self.settings.muse2api_video_timeout_seconds.max(10));

        let mut latest = created;
        let mut consecutive_poll_errors = 0u32;
        loop {
            let state = latest
                .get("status")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();

            if matches!(
                state.as_str(),
                "completed" | "succeeded" | "success" | "done"
            ) {
                let video_bytes = match extract_muse2api_video_url(&latest) {
                    Some(raw_url) => self.download_bytes(client, base, &raw_url, key).await?,
                    None => {
                        self.download_bytes(client, base, &content_url, key)
                            .await?
                    }
                };
                return Self::write_artifact(output_path, &video_bytes);
            }
            if matches!(
                state.as_str(),
                "failed" | "error" | "cancelled" | "canceled"
            ) {
                let detail = latest
                    .get("error")
                    .map(|e| match e {
                        JsonValue::String(s) => s.clone(),
                        JsonValue::Object(map) => map
                            .get("message")
                            .and_then(JsonValue::as_str)
                            .map(ToString::to_string)
                            .unwrap_or_else(|| e.to_string()),
                        other => other.to_string(),
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        format!("muse2api video task {task_id} ended with status '{state}'")
                    });
                return Err(classify_muse2api_task_error(&detail));
            }
            if Instant::now() >= deadline {
                return Err(ProviderError::unavailable(
                    "muse2api",
                    format!(
                        "Timed out waiting for muse2api video task {task_id} (last status: '{state}')"
                    ),
                ));
            }

            tokio::time::sleep(poll_interval).await;
            let poll_resp = match client.get(&poll_url).bearer_auth(key).send().await {
                Ok(resp) => resp,
                Err(e) => {
                    consecutive_poll_errors += 1;
                    if consecutive_poll_errors <= 5 {
                        tokio::time::sleep(Duration::from_secs_f64(
                            (backoff_base * consecutive_poll_errors as f64).min(30.0),
                        ))
                        .await;
                        continue;
                    }
                    return Err(ProviderError::unavailable(
                        "muse2api",
                        format!(
                            "muse2api video poll to {} failed after {consecutive_poll_errors} consecutive errors: {}",
                            safe_endpoint(&poll_url),
                            strip_url_credentials(&e.to_string())
                        ),
                    ));
                }
            };
            let poll_status = poll_resp.status().as_u16();
            let poll_retry_after = parse_retry_after_secs(poll_resp.headers());
            let poll_raw = poll_resp.bytes().await.unwrap_or_default();
            if !(200..300).contains(&poll_status) {
                let body = String::from_utf8_lossy(&poll_raw).into_owned();
                if flow_mode {
                    let trimmed = body.chars().take(400).collect::<String>();
                    if poll_status == 429 {
                        return Err(ProviderError::throttled_until(
                            "muse2api",
                            format!(
                                "Google Flow throttle polling {}: {}",
                                safe_endpoint(&poll_url),
                                strip_url_credentials(&trimmed)
                            ),
                            throttle_retry_at(poll_retry_after, unix_now_secs()),
                        ));
                    }
                    if is_flow_quota_error(poll_status, &body) {
                        return Err(ProviderError::quota_exceeded(
                            "muse2api",
                            strip_url_credentials(&trimmed),
                        ));
                    }
                }
                if matches!(poll_status, 429 | 502 | 503 | 504) {
                    consecutive_poll_errors += 1;
                    if consecutive_poll_errors <= 5 {
                        tokio::time::sleep(Duration::from_secs_f64(
                            (backoff_base * consecutive_poll_errors as f64).min(30.0),
                        ))
                        .await;
                        continue;
                    }
                }
                return Err(classify_http_status(
                    poll_status,
                    &body,
                    "muse2api",
                    &poll_url,
                ));
            }
            consecutive_poll_errors = 0;
            latest = serde_json::from_slice(&poll_raw).map_err(|e| {
                ProviderError::bad_output(
                    "muse2api",
                    format!("Invalid muse2api video poll JSON: {e}"),
                )
            })?;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate_flow_video(
        &self,
        client: &reqwest::Client,
        base: &str,
        key: &str,
        create_url: &str,
        base_payload: &JsonValue,
        output_path: &Path,
        poll_interval: Duration,
        dur: u32,
        resolution: &str,
        send_profile: bool,
    ) -> ProviderResult<PathBuf> {
        if !send_profile {
            let mut payload = base_payload.clone();
            if let Some(obj) = payload.as_object_mut() {
                obj.remove("profile");
            }
            return self
                .execute_video_task(
                    client,
                    base,
                    key,
                    create_url,
                    &payload,
                    output_path,
                    poll_interval,
                    true,
                )
                .await;
        }
        let needed = flow_video_needed_credits(dur, resolution);
        let pinned_raw = self.settings.muse2api_profile.trim();
        let pinned_specific = !pinned_raw.is_empty() && !pinned_raw.eq_ignore_ascii_case("auto");

        if pinned_specific {
            let mut payload = base_payload.clone();
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("profile".to_string(), json!(pinned_raw));
            }
            return match self
                .execute_video_task(
                    client,
                    base,
                    key,
                    create_url,
                    &payload,
                    output_path,
                    poll_interval,
                    true,
                )
                .await
            {
                Ok(path) => Ok(path),
                Err(err) if err.is_quota_or_throttle() => {
                    let now = unix_now_secs();
                    let err_msg = err.to_string();
                    if matches!(err, ProviderError::Throttled { .. }) {
                        return Err(ProviderError::throttled_until(
                            "muse2api",
                            err_msg,
                            now + flow_throttle_wait_seconds(),
                        ));
                    }
                    let admin_profiles = fetch_admin_flow_profiles(client, base, key).await;
                    let until = profile_quota_until(admin_profiles.as_deref(), pinned_raw, now);
                    mark_flow_profile_exhausted_until(base, "video", pinned_raw, until);
                    let retry_at =
                        flow_profile_reset_until(admin_profiles.as_deref(), pinned_raw, now)
                            .unwrap_or(now + flow_quota_fallback_wait_seconds());
                    Err(ProviderError::quota_exceeded_until(
                        "muse2api",
                        err_msg,
                        retry_at,
                    ))
                }
                Err(err) => Err(err),
            };
        }

        // Default / auto mode: always delegate initial selection & rotation to muse2api
        // with `profile: "auto"` instead of pinning the first profile from /admin/flow/profiles.
        let mut auto_payload = base_payload.clone();
        if let Some(obj) = auto_payload.as_object_mut() {
            obj.insert("profile".to_string(), json!("auto"));
        }
        let first_err = match self
            .execute_video_task(
                client,
                base,
                key,
                create_url,
                &auto_payload,
                output_path,
                poll_interval,
                true,
            )
            .await
        {
            Ok(path) => return Ok(path),
            Err(err) if err.is_quota_or_throttle() => err,
            Err(err) => return Err(err),
        };

        let now = unix_now_secs();
        let mut last_err_msg = first_err.to_string();
        if matches!(first_err, ProviderError::Throttled { .. }) {
            return Err(ProviderError::throttled_until(
                "muse2api",
                last_err_msg,
                now + flow_throttle_wait_seconds(),
            ));
        }

        let admin_profiles = fetch_admin_flow_profiles(client, base, key).await;
        let Some(failed_name) = extract_flow_profile_from_error(&last_err_msg) else {
            let retry_at = compute_flow_quota_retry_at(admin_profiles.as_deref(), needed, now);
            return Err(ProviderError::quota_exceeded_until(
                "muse2api",
                last_err_msg,
                retry_at,
            ));
        };

        let mut attempted: HashSet<String> = HashSet::new();
        let until = profile_quota_until(admin_profiles.as_deref(), &failed_name, now);
        mark_flow_profile_exhausted_until(base, "video", &failed_name, until);
        attempted.insert(failed_name.to_ascii_lowercase());

        if let Some(profiles) = admin_profiles.as_deref() {
            loop {
                let mut eligible: Vec<&FlowProfile> = profiles
                    .iter()
                    .filter(|p| p.selected && !p.is_default && !p.missing)
                    .filter(|p| !attempted.contains(&p.name.to_ascii_lowercase()))
                    .filter(|p| !is_flow_profile_exhausted(base, "video", &p.name))
                    .filter(|p| p.credits.map(|c| c >= needed as i64).unwrap_or(true))
                    .collect();
                eligible.sort_by_key(|p| if p.credits.is_some() { 0u8 } else { 1u8 });
                let Some(next) = eligible.first() else {
                    break;
                };
                let profile = next.name.clone();
                attempted.insert(profile.to_ascii_lowercase());

                let mut payload = base_payload.clone();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("profile".to_string(), json!(profile));
                }
                match self
                    .execute_video_task(
                        client,
                        base,
                        key,
                        create_url,
                        &payload,
                        output_path,
                        poll_interval,
                        true,
                    )
                    .await
                {
                    Ok(path) => return Ok(path),
                    Err(err) if err.is_quota_or_throttle() => {
                        let now = unix_now_secs();
                        last_err_msg = err.to_string();
                        if matches!(err, ProviderError::Throttled { .. }) {
                            return Err(ProviderError::throttled_until(
                                "muse2api",
                                last_err_msg,
                                now + flow_throttle_wait_seconds(),
                            ));
                        }
                        if let Some(extracted) = extract_flow_profile_from_error(&last_err_msg) {
                            let until =
                                profile_quota_until(admin_profiles.as_deref(), &extracted, now);
                            mark_flow_profile_exhausted_until(base, "video", &extracted, until);
                            attempted.insert(extracted.to_ascii_lowercase());
                        }
                        let until = profile_quota_until(admin_profiles.as_deref(), &profile, now);
                        mark_flow_profile_exhausted_until(base, "video", &profile, until);
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        let retry_at =
            compute_flow_quota_retry_at(admin_profiles.as_deref(), needed, unix_now_secs());
        Err(ProviderError::quota_exceeded_until(
            "muse2api",
            last_err_msg,
            retry_at,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate_video_with_model(
        &self,
        model: &str,
        send_profile: bool,
        image_paths: &[PathBuf],
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
        multishot: bool,
    ) -> ProviderResult<PathBuf> {
        let (base, key) = self.base_and_key()?;
        let create_url = format!("{base}/v1/videos");
        let is_flow = is_flow_bridge_model(model);
        let dur = if multishot {
            clamp_multishot_duration_for_model(model, duration_s, self.settings.muse2api_video_duration)
        } else {
            clamp_muse2api_duration_for_model(model, duration_s, self.settings.muse2api_video_duration)
        };
        let client =
            build_http_client(self.settings.muse2api_video_timeout_seconds.max(60) as f64)?;
        let eff_prompt = if is_flow {
            motion_prompt.chars().take(20_000).collect::<String>()
        } else {
            motion_prompt.to_string()
        };
        let resolution = if self.settings.muse2api_video_resolution.trim() == "360p" {
            "360p"
        } else {
            "720p"
        };

        let mut payload = json!({
            "model": model,
            "prompt": eff_prompt,
            "duration": dur,
            "size": self.settings.muse2api_video_size,
        });
        if let Some(obj) = payload.as_object_mut() {
            if is_flow {
                obj.insert("resolution".to_string(), json!(resolution));
            }
            // Per updated muse-flow2api/API.md, `flow-video` accepts up to 4 images
            // and `muse-video*` accepts up to 10 reference images via `images`.
            let max_imgs = if is_flow { 4 } else { 10 };
            let data_uris: Vec<String> = image_paths
                .iter()
                .take(max_imgs)
                .filter_map(|p| image_file_to_data_uri(p))
                .collect();
            if !data_uris.is_empty() {
                obj.insert("images".to_string(), json!(data_uris));
            }
        }

        let poll_interval =
            Duration::from_secs_f64(self.settings.muse2api_poll_interval_seconds.max(0.05));
        if is_flow {
            self.generate_flow_video(
                &client,
                &base,
                &key,
                &create_url,
                &payload,
                output_path,
                poll_interval,
                dur,
                resolution,
                send_profile,
            )
            .await
        } else {
            self.execute_video_task(
                &client,
                &base,
                &key,
                &create_url,
                &payload,
                output_path,
                poll_interval,
                false,
            )
            .await
        }
    }

    async fn generate_video_with_images(
        &self,
        image_paths: &[PathBuf],
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
        multishot: bool,
    ) -> ProviderResult<PathBuf> {
        let candidates = self.apply_health_skip(true, self.model_candidates(true)).await;
        let Some(first_candidate) = candidates.first().cloned() else {
            return Err(ProviderError::invalid_input(
                "muse2api",
                "No video model configured",
            ));
        };
        let primary_configured = self.settings.muse2api_video_model.trim().to_string();
        let primary_is_flow = is_flow_bridge_model(&primary_configured);
        let primary_model = first_candidate;
        let mut last_err: Option<ProviderError> = None;
        for (idx, model) in candidates.iter().enumerate() {
            if idx > 0 {
                if idx == 1 {
                    let needed = flow_video_needed_credits(
                        self.settings.muse2api_video_duration,
                        &self.settings.muse2api_video_resolution,
                    );
                    let llm = ProviderSettings::from_environment();
                    let _ = crate::models::models_snapshot_cached(
                        &self.settings,
                        &llm,
                        needed,
                        true,
                    )
                    .await;
                }
                tracing::warn!(
                    primary = %primary_model,
                    fallback = %model,
                    "Video model fallback after quota/throttle/unavailable"
                );
            }
            // Fallback models never send a Flow profile.
            let send_profile = idx == 0;
            match self
                .generate_video_with_model(
                    model,
                    send_profile,
                    image_paths,
                    motion_prompt,
                    output_path,
                    duration_s,
                    multishot,
                )
                .await
            {
                Ok(path) => {
                    let fallback_from =
                        (model != &primary_model).then_some(primary_model.as_str());
                    self.record_trace(model, fallback_from);
                    return Ok(path);
                }
                Err(err) if is_model_fallback_error(&err) => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        let err = last_err.unwrap_or_else(|| {
            ProviderError::unavailable(
                "muse2api",
                format!("Video model '{}' failed without error detail", primary_model),
            )
        });
        Err(finalize_fallback_error(err, primary_is_flow))
    }

    async fn generate_image_with_model(
        &self,
        model: &str,
        allow_profile: bool,
        prompt: &str,
        reference_images: &[PathBuf],
        aspect_ratio: Option<&str>,
        background: Option<&str>,
        output_path: &Path,
    ) -> ProviderResult<PathBuf> {
        let (base, key) = self.base_and_key()?;
        let url = format!("{base}/v1/images/generations");
        let client =
            build_http_client(self.settings.muse2api_video_timeout_seconds.max(300) as f64)?;
        let is_flow = is_flow_bridge_model(model);
        let eff_prompt = if is_flow {
            prompt.chars().take(4000).collect::<String>()
        } else {
            prompt.to_string()
        };
        let eff_size = aspect_ratio
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.settings.muse2api_image_size);
        let eff_bg = background
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .filter(|b| matches!(b.as_str(), "transparent" | "opaque"));
        let wants_png = output_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
            || eff_bg.as_deref() == Some("transparent");

        let mut payload = json!({
            "model": model,
            "prompt": eff_prompt,
            "size": eff_size,
            "response_format": "url",
        });
        if let Some(obj) = payload.as_object_mut() {
            if wants_png {
                obj.insert("output_format".to_string(), json!("png"));
            }
            if let Some(ref bg) = eff_bg {
                obj.insert("background".to_string(), json!(bg));
            }
            if is_flow && allow_profile && !self.settings.muse2api_profile.trim().is_empty() {
                obj.insert(
                    "profile".to_string(),
                    json!(self.settings.muse2api_profile.trim()),
                );
            }
            if !reference_images.is_empty() {
                let max_imgs = if is_flow { 4 } else { 10 };
                let data_uris: Vec<String> = reference_images
                    .iter()
                    .take(max_imgs)
                    .filter_map(|p| image_file_to_data_uri(p))
                    .collect();
                if !data_uris.is_empty() {
                    obj.insert("images".to_string(), json!(data_uris));
                }
            } else if prompt.to_ascii_lowercase().contains("reference image")
                && !self
                    .settings
                    .flow_character_reference_path
                    .trim()
                    .is_empty()
            {
                let ref_path = Path::new(self.settings.flow_character_reference_path.trim());
                if let Some(data_uri) = image_file_to_data_uri(ref_path) {
                    obj.insert("images".to_string(), json!([data_uri]));
                }
            }
        }

        let backoff_base = self
            .settings
            .muse2api_poll_interval_seconds
            .clamp(0.05, 5.0);
        let auto_profile = self.settings.muse2api_profile.trim().is_empty()
            || self
                .settings
                .muse2api_profile
                .trim()
                .eq_ignore_ascii_case("auto");
        let admin_profiles = if is_flow && allow_profile {
            fetch_admin_flow_profiles(&client, &base, &key).await
        } else {
            None
        };
        let image_exhausted_until = |name: &str, now: i64| -> i64 {
            flow_profile_reset_until(admin_profiles.as_deref(), name, now)
                .unwrap_or(now + flow_image_quota_wait_seconds())
                .max(now + 1)
        };
        let mut cached_profiles: Option<Vec<String>> = None;
        let mut tried_profiles: HashSet<String> = HashSet::new();
        let mut sent_profile = self.settings.muse2api_profile.trim().to_string();
        let mut skip_initial_flow = false;
        let mut status = 0u16;
        let mut raw = Vec::new();
        let mut last_retry_after: Option<i64> = None;

        if is_flow && allow_profile && auto_profile && has_any_exhausted_flow_profile(&base, "image") {
            let profiles = fetch_flow_image_profiles(
                &client,
                &base,
                &key,
                admin_profiles.as_deref(),
            )
            .await;
            if let Some(next) = profiles
                .iter()
                .find(|p| !is_flow_profile_exhausted(&base, "image", p))
                .cloned()
            {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("profile".to_string(), json!(next));
                }
                sent_profile = next;
            } else if !profiles.is_empty() {
                skip_initial_flow = true;
                status = 402;
                raw = br#"{"error":{"message":"All Google Flow profiles are temporarily exhausted"}}"#.to_vec();
            }
            cached_profiles = Some(profiles);
        }

        if !skip_initial_flow {
            let (s, r, ra) =
                post_image_request(&client, &url, &key, &payload, backoff_base).await?;
            status = s;
            raw = r;
            last_retry_after = ra;
            if !sent_profile.is_empty() && !sent_profile.eq_ignore_ascii_case("auto") {
                tried_profiles.insert(sent_profile.to_ascii_lowercase());
            }
        }

        if is_flow && allow_profile && !(200..300).contains(&status) {
            let body = String::from_utf8_lossy(&raw).into_owned();
            if is_flow_quota_error(status, &body) || looks_like_flow_quota_message(&body) {
                let now = unix_now_secs();
                if let Some(extracted) = extract_flow_profile_from_error(&body) {
                    let until = image_exhausted_until(&extracted, now);
                    mark_flow_profile_exhausted_until(&base, "image", &extracted, until);
                    tried_profiles.insert(extracted.to_ascii_lowercase());
                } else if !sent_profile.is_empty() && !sent_profile.eq_ignore_ascii_case("auto") {
                    let until = image_exhausted_until(&sent_profile, now);
                    mark_flow_profile_exhausted_until(&base, "image", &sent_profile, until);
                }

                if auto_profile {
                    let profiles = match cached_profiles {
                        Some(p) => p,
                        None => {
                            fetch_flow_image_profiles(
                                &client,
                                &base,
                                &key,
                                admin_profiles.as_deref(),
                            )
                            .await
                        }
                    };
                    for next_profile in profiles {
                        let key_lower = next_profile.to_ascii_lowercase();
                        if tried_profiles.contains(&key_lower)
                            || is_flow_profile_exhausted(&base, "image", &next_profile)
                        {
                            continue;
                        }
                        tried_profiles.insert(key_lower);
                        tracing::warn!(
                            profile = %next_profile,
                            "Rotating Google Flow image request to next profile after quota error"
                        );
                        let mut retry_payload = payload.clone();
                        if let Some(obj) = retry_payload.as_object_mut() {
                            obj.insert("profile".to_string(), json!(next_profile));
                        }
                        let (s, r, ra) =
                            post_image_request(&client, &url, &key, &retry_payload, backoff_base)
                                .await?;
                        status = s;
                        raw = r;
                        last_retry_after = ra;
                        if (200..300).contains(&status) {
                            break;
                        }
                        let retry_body = String::from_utf8_lossy(&raw).into_owned();
                        if is_flow_quota_error(status, &retry_body)
                            || looks_like_flow_quota_message(&retry_body)
                        {
                            let until =
                                image_exhausted_until(&next_profile, unix_now_secs());
                            mark_flow_profile_exhausted_until(
                                &base,
                                "image",
                                &next_profile,
                                until,
                            );
                            if let Some(extracted) = extract_flow_profile_from_error(&retry_body) {
                                let until =
                                    image_exhausted_until(&extracted, unix_now_secs());
                                mark_flow_profile_exhausted_until(
                                    &base,
                                    "image",
                                    &extracted,
                                    until,
                                );
                                tried_profiles.insert(extracted.to_ascii_lowercase());
                            }
                            continue;
                        }
                        break;
                    }
                }
            }
        }
        if !(200..300).contains(&status) {
            let body = String::from_utf8_lossy(&raw).into_owned();
            if is_flow {
                let now = unix_now_secs();
                let trimmed = body.chars().take(400).collect::<String>();
                if status == 429 {
                    return Err(ProviderError::throttled_until(
                        "muse2api",
                        strip_url_credentials(&trimmed),
                        throttle_retry_at(last_retry_after, now),
                    ));
                }
                if status == 402
                    || is_flow_quota_error(status, &body)
                    || looks_like_flow_quota_message(&body)
                {
                    return Err(ProviderError::quota_exceeded_until(
                        "muse2api",
                        strip_url_credentials(&trimmed),
                        flow_image_retry_at(admin_profiles.as_deref(), now),
                    ));
                }
            }
            return Err(classify_http_status(status, &body, "muse2api", &url));
        }

        let parsed: JsonValue = serde_json::from_slice(&raw).map_err(|e| {
            ProviderError::bad_output("muse2api", format!("Invalid muse2api image JSON: {e}"))
        })?;
        let first = parsed
            .get("data")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first());

        let img_bytes = if let Some(b64) = first
            .and_then(|item| item.get("b64_json"))
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| {
                    ProviderError::bad_output(
                        "muse2api",
                        format!("Invalid base64 image payload from muse2api: {e}"),
                    )
                })?
        } else if let Some(img_url) = first
            .and_then(|item| item.get("url"))
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            self.download_bytes(&client, &base, img_url, &key).await?
        } else {
            return Err(ProviderError::bad_output(
                "muse2api",
                "muse2api image response missing data[0].url and data[0].b64_json",
            ));
        };

        let saved = Self::write_artifact(output_path, &img_bytes)?;
        if is_flow {
            if let Err(err) = studio_media::image_ops::remove_image_watermark(&saved) {
                tracing::warn!(
                    path = %saved.display(),
                    error = %err,
                    "Google Flow visible logo cleanup skipped"
                );
            }
        }
        Ok(saved)
    }
}

fn is_model_fallback_error(err: &ProviderError) -> bool {
    matches!(
        err,
        ProviderError::QuotaExceeded { .. }
            | ProviderError::Throttled { .. }
            | ProviderError::Unavailable { .. }
    )
}

/// Keep Flow `retry_at` only when the configured primary was Flow; otherwise clear it.
fn finalize_fallback_error(err: ProviderError, primary_is_flow: bool) -> ProviderError {
    if primary_is_flow {
        return err;
    }
    match err {
        ProviderError::QuotaExceeded {
            provider_id, message, ..
        } => ProviderError::quota_exceeded(provider_id, message),
        ProviderError::Throttled {
            provider_id, message, ..
        } => ProviderError::throttled(provider_id, message),
        other => other,
    }
}

const FLOW_PROFILE_COOLDOWN_SECS: u64 = 1800;
const FLOW_CREDIT_RATE_360P: u32 = 1;
const FLOW_CREDIT_RATE_720P: u32 = 3;

fn env_i64(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(default)
}

/// Extra seconds added on top of `credits_reset_at` so a resumed request does not race the reset.
pub fn flow_quota_margin_seconds() -> i64 {
    env_i64("NIGHTMARE_FLOW_QUOTA_MARGIN_SECONDS", 60).max(0)
}

/// Fallback wait when a Flow video quota error has no known reset time (default 1800s).
pub fn flow_quota_fallback_wait_seconds() -> i64 {
    env_i64("NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS", 1800).max(1)
}

/// Fallback wait when a Flow image quota error has no known reset time (default 1800s).
pub fn flow_image_quota_wait_seconds() -> i64 {
    env_i64("NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS", 1800).max(1)
}

/// Wait after a Flow 429 throttle/anti-abuse response (default 120s).
pub fn flow_throttle_wait_seconds() -> i64 {
    env_i64("NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS", 120).max(1)
}

/// Credits consumed by one `flow-video` request: 360p = 1 cr/s, 720p = 3 cr/s.
pub fn flow_video_needed_credits(duration_s: u32, resolution: &str) -> u32 {
    let rate = if resolution.trim().eq_ignore_ascii_case("360p") {
        FLOW_CREDIT_RATE_360P
    } else {
        FLOW_CREDIT_RATE_720P
    };
    duration_s.saturating_mul(rate)
}

fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowProfile {
    pub id: Option<String>,
    pub name: String,
    pub is_default: bool,
    pub selected: bool,
    pub missing: bool,
    pub credits: Option<i64>,
    pub credits_limit: Option<i64>,
    pub credits_reset_at: Option<i64>,
}

pub(crate) fn parse_flow_profiles_doc(doc: &JsonValue) -> Option<Vec<FlowProfile>> {
    let arr = doc.get("profiles")?.as_array()?;
    let mut out = Vec::new();
    for entry in arr {
        let name = entry
            .get("name")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(name) = name else { continue };
        let id = entry
            .get("id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let bool_field = |keys: &[&str]| -> bool {
            keys.iter()
                .find_map(|k| entry.get(*k).and_then(JsonValue::as_bool))
                .unwrap_or(false)
        };
        let i64_field = |keys: &[&str]| -> Option<i64> {
            keys.iter().find_map(|k| {
                entry.get(*k).and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_f64().map(|f| f as i64))
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                })
            })
        };
        out.push(FlowProfile {
            id,
            name: name.to_string(),
            is_default: bool_field(&["isDefault", "is_default"]),
            selected: bool_field(&["selected"]),
            missing: bool_field(&["missing"]),
            credits: i64_field(&["credits"]),
            credits_limit: i64_field(&["credits_limit", "creditsLimit"]),
            credits_reset_at: i64_field(&["credits_reset_at", "creditsResetAt"]),
        });
    }
    Some(out)
}

/// Fetch `GET /admin/flow/profiles` (Bearer MUSE2API_KEY). Returns `None` when the gateway is
/// older/unreachable so callers fall back to legacy behavior (no credit gating).
async fn fetch_admin_flow_profiles(
    client: &reqwest::Client,
    base: &str,
    key: &str,
) -> Option<Vec<FlowProfile>> {
    let url = format!("{}/admin/flow/profiles", base.trim_end_matches('/'));
    let resp = match client
        .get(&url)
        .bearer_auth(key)
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %strip_url_credentials(&e.to_string()), "flow admin profiles fetch failed; skipping credit gating");
            return None;
        }
    };
    if !resp.status().is_success() {
        return None;
    }
    let doc = resp.json::<JsonValue>().await.ok()?;
    parse_flow_profiles_doc(&doc)
}

fn flow_profile_reset_until(profiles: Option<&[FlowProfile]>, name: &str, now: i64) -> Option<i64> {
    let profiles = profiles?;
    let p = profiles
        .iter()
        .find(|p| p.name.trim().eq_ignore_ascii_case(name.trim()))?;
    let reset = p.credits_reset_at.filter(|r| *r > now)?;
    Some(reset + flow_quota_margin_seconds())
}

fn profile_quota_until(profiles: Option<&[FlowProfile]>, name: &str, now: i64) -> i64 {
    flow_profile_reset_until(profiles, name, now)
        .unwrap_or(now + FLOW_PROFILE_COOLDOWN_SECS as i64)
        .max(now + 1)
}

/// Earliest resume time for Flow video quota exhaustion:
/// `min(credits_reset_at among selected profiles with credits_limit >= needed) + margin`,
/// else `now + NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS`.
fn compute_flow_quota_retry_at(
    profiles: Option<&[FlowProfile]>,
    needed: u32,
    now: i64,
) -> i64 {
    if let Some(profiles) = profiles {
        let valid = || {
            profiles
                .iter()
                .filter(|p| p.selected && !p.is_default && !p.missing)
        };
        let mut best: Option<i64> = None;
        for p in valid() {
            let limit_ok = p
                .credits_limit
                .map(|l| l >= needed as i64)
                .unwrap_or(true);
            if !limit_ok {
                continue;
            }
            if let Some(reset) = p.credits_reset_at.filter(|r| *r > now) {
                best = Some(best.map_or(reset, |b| b.min(reset)));
            }
        }
        if best.is_none() {
            // No profile's plan limit can ever cover this request; still wake at the
            // earliest reset instead of a fixed blind wait.
            for p in valid() {
                if let Some(reset) = p.credits_reset_at.filter(|r| *r > now) {
                    best = Some(best.map_or(reset, |b| b.min(reset)));
                }
            }
        }
        if let Some(reset) = best {
            return reset + flow_quota_margin_seconds();
        }
    }
    now + flow_quota_fallback_wait_seconds()
}

fn flow_image_retry_at(profiles: Option<&[FlowProfile]>, now: i64) -> i64 {
    if let Some(profiles) = profiles {
        let mut best: Option<i64> = None;
        for p in profiles
            .iter()
            .filter(|p| p.selected && !p.is_default && !p.missing)
        {
            if let Some(reset) = p.credits_reset_at.filter(|r| *r > now) {
                best = Some(best.map_or(reset, |b| b.min(reset)));
            }
        }
        if let Some(reset) = best {
            return reset + flow_quota_margin_seconds();
        }
    }
    now + flow_image_quota_wait_seconds()
}

fn exhausted_flow_profiles() -> &'static Mutex<HashMap<String, i64>> {
    static CACHE: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn flow_profile_key(base: &str, kind: &str, profile: &str) -> String {
    format!(
        "{}|{}|{}",
        base.trim_end_matches('/'),
        kind,
        profile.trim().to_ascii_lowercase()
    )
}

fn mark_flow_profile_exhausted_until(base: &str, kind: &str, profile: &str, until_epoch: i64) {
    let trimmed = profile.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return;
    }
    let now = unix_now_secs();
    if let Ok(mut map) = exhausted_flow_profiles().lock() {
        // Drop stale entries while we are here.
        map.retain(|_, until| *until > now);
        map.insert(
            flow_profile_key(base, kind, trimmed),
            until_epoch.max(now + 1),
        );
    }
}

fn is_flow_profile_exhausted(base: &str, kind: &str, profile: &str) -> bool {
    let trimmed = profile.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return false;
    }
    let key = flow_profile_key(base, kind, trimmed);
    let Ok(mut map) = exhausted_flow_profiles().lock() else {
        return false;
    };
    if let Some(&until) = map.get(&key) {
        if until > unix_now_secs() {
            return true;
        }
        map.remove(&key);
    }
    false
}

fn has_any_exhausted_flow_profile(base: &str, kind: &str) -> bool {
    let prefix = format!("{}|{}|", base.trim_end_matches('/'), kind);
    let now = unix_now_secs();
    let Ok(mut map) = exhausted_flow_profiles().lock() else {
        return false;
    };
    map.retain(|_, until| *until > now);
    map.keys().any(|k| k.starts_with(&prefix))
}

fn extract_flow_profile_from_error(body: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)\bprofile\s+([^:,\n\r{}]{1,64}):").unwrap_or_else(|e| panic!("{e}"))
    });
    let caps = re.captures(body)?;
    let name = caps.get(1)?.as_str().trim();
    if name.is_empty() || name.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(name.to_string())
    }
}

fn is_flow_quota_error(status: u16, body: &str) -> bool {
    if status == 402 {
        return true;
    }
    let low = body.to_ascii_lowercase();
    low.contains("no_credits")
        || low.contains("no credits")
        || low.contains("flow model limit reached")
        || low.contains("hết lượt tạo")
        || low.contains("not enough flow credits")
        || low.contains("no flow credits")
        || low.contains("insufficient flow credits")
}

fn looks_like_flow_quota_message(body: &str) -> bool {
    let low = body.to_ascii_lowercase();
    low.contains("no_credits")
        || low.contains("no credits")
        || low.contains("quota")
        || low.contains("credit")
        || low.contains("limit reached")
        || low.contains("hết lượt")
}

fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<i64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
}

fn throttle_retry_at(retry_after_secs: Option<i64>, now: i64) -> i64 {
    let wait = retry_after_secs
        .map(|s| s.max(30))
        .unwrap_or_else(flow_throttle_wait_seconds);
    now + wait.max(1)
}

async fn fetch_flow_image_profiles_from_models(
    client: &reqwest::Client,
    base: &str,
    key: &str,
) -> Vec<String> {
    let url = format!("{}/v1/models", base.trim_end_matches('/'));
    let Ok(resp) = client.get(&url).bearer_auth(key).send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(doc) = resp.json::<JsonValue>().await else {
        return Vec::new();
    };
    doc.get("data")
        .and_then(JsonValue::as_array)
        .and_then(|arr| {
            arr.iter().find(|entry| {
                entry
                    .get("id")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|id| id.eq_ignore_ascii_case("flow-image"))
            })
        })
        .and_then(|entry| entry.get("profiles"))
        .and_then(JsonValue::as_array)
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

async fn fetch_flow_image_profiles(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    admin_profiles: Option<&[FlowProfile]>,
) -> Vec<String> {
    if let Some(profiles) = admin_profiles {
        let names: Vec<String> = profiles
            .iter()
            .filter(|p| p.selected && !p.is_default && !p.missing)
            .map(|p| p.name.clone())
            .collect();
        if !names.is_empty() {
            return names;
        }
    }
    fetch_flow_image_profiles_from_models(client, base, key).await
}

async fn post_image_request(
    client: &reqwest::Client,
    url: &str,
    key: &str,
    payload: &JsonValue,
    backoff_base: f64,
) -> ProviderResult<(u16, Vec<u8>, Option<i64>)> {
    let mut status = 0u16;
    let mut raw = Vec::new();
    let mut retry_after: Option<i64> = None;
    let mut last_net_err: Option<String> = None;
    for attempt in 1..=4u32 {
        match client
            .post(url)
            .bearer_auth(key)
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .json(payload)
            .send()
            .await
        {
            Ok(resp) => {
                last_net_err = None;
                status = resp.status().as_u16();
                retry_after = parse_retry_after_secs(resp.headers());
                raw = resp.bytes().await.unwrap_or_default().to_vec();
                if matches!(status, 429 | 502 | 503 | 504) && attempt < 4 {
                    tokio::time::sleep(Duration::from_secs_f64(backoff_base * attempt as f64)).await;
                    continue;
                }
                break;
            }
            Err(e) => {
                last_net_err = Some(strip_url_credentials(&e.to_string()));
                if attempt < 4 {
                    tokio::time::sleep(Duration::from_secs_f64(backoff_base * attempt as f64)).await;
                    continue;
                }
            }
        }
    }
    if let Some(err_msg) = last_net_err {
        return Err(ProviderError::unavailable(
            "muse2api",
            format!(
                "muse2api image request to {} failed: {err_msg}",
                safe_endpoint(url)
            ),
        ));
    }
    Ok((status, raw, retry_after))
}

#[async_trait]
impl MediaProvider for Muse2ApiMediaProvider {
    fn name(&self) -> &str {
        "muse2api"
    }

    fn video_model_name(&self) -> Option<&str> {
        Some(self.settings.muse2api_video_model.as_str())
    }

    async fn generate_image_with_references(
        &self,
        prompt: &str,
        reference_images: &[PathBuf],
        output_path: &Path,
    ) -> ProviderResult<PathBuf> {
        self.generate_image_with_options(prompt, reference_images, None, None, output_path)
            .await
    }

    async fn generate_image_with_options(
        &self,
        prompt: &str,
        reference_images: &[PathBuf],
        aspect_ratio: Option<&str>,
        background: Option<&str>,
        output_path: &Path,
    ) -> ProviderResult<PathBuf> {
        let candidates = self.apply_health_skip(false, self.model_candidates(false)).await;
        let primary_configured = self.settings.muse2api_image_model.trim().to_string();
        let primary_is_flow = is_flow_bridge_model(&primary_configured);
        let primary_model = candidates[0].clone();
        let mut last_err: Option<ProviderError> = None;
        for (idx, model) in candidates.iter().enumerate() {
            if idx > 0 {
                if idx == 1 {
                    let needed = flow_video_needed_credits(
                        self.settings.muse2api_video_duration,
                        &self.settings.muse2api_video_resolution,
                    );
                    let llm = ProviderSettings::from_environment();
                    let _ = crate::models::models_snapshot_cached(
                        &self.settings,
                        &llm,
                        needed,
                        true,
                    )
                    .await;
                }
                tracing::warn!(
                    primary = %primary_model,
                    fallback = %model,
                    "Image model fallback after quota/throttle/unavailable"
                );
            }
            match self
                .generate_image_with_model(
                    model,
                    idx == 0,
                    prompt,
                    reference_images,
                    aspect_ratio,
                    background,
                    output_path,
                )
                .await
            {
                Ok(path) => {
                    let fallback_from =
                        (model != &primary_model).then_some(primary_model.as_str());
                    self.record_trace(model, fallback_from);
                    return Ok(path);
                }
                Err(err) if is_model_fallback_error(&err) => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        let err = last_err.unwrap_or_else(|| {
            ProviderError::unavailable(
                "muse2api",
                format!("Image model '{}' failed without error detail", primary_model),
            )
        });
        Err(finalize_fallback_error(err, primary_is_flow))
    }

    fn last_model_info(&self) -> Option<(String, Option<String>)> {
        self.last_trace.lock().ok().and_then(|g| g.clone())
    }

    async fn generate_image(&self, prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        self.generate_image_with_references(prompt, &[], output_path)
            .await
    }

    async fn generate_video(
        &self,
        image_path: &Path,
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        self.generate_video_with_images(
            &[image_path.to_path_buf()],
            motion_prompt,
            output_path,
            duration_s,
            false,
        )
        .await
    }

    async fn generate_video_multishot(
        &self,
        image_paths: &[PathBuf],
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        if image_paths.is_empty() {
            return Err(ProviderError::invalid_input(
                "muse2api",
                "generate_video_multishot requires at least one reference image",
            ));
        }
        self.generate_video_with_images(image_paths, motion_prompt, output_path, duration_s, true)
            .await
    }

    fn multishot_max_duration_s(&self) -> u32 {
        if is_flow_bridge_model(&self.settings.muse2api_video_model) {
            MAX_VIDEO_DURATION_S
        } else {
            MUSE_MULTISHOT_MAX_DURATION_S
        }
    }

    fn multishot_max_images(&self) -> usize {
        if is_flow_bridge_model(&self.settings.muse2api_video_model) {
            4
        } else {
            10
        }
    }

    fn multishot_uses_at_image_tags(&self) -> bool {
        !is_flow_bridge_model(&self.settings.muse2api_video_model)
    }
}

#[cfg(test)]
mod flow_credit_retry_tests {
    use super::*;

    #[test]
    fn quota_retry_uses_earliest_reset_even_when_no_plan_covers_needed() {
        let now = 1_000_000;
        let profiles = vec![
            FlowProfile { id: None, name: "A".into(), is_default: false, selected: true, missing: false, credits: Some(8), credits_limit: Some(20), credits_reset_at: Some(now + 300) },
            FlowProfile { id: None, name: "B".into(), is_default: false, selected: true, missing: false, credits: Some(23), credits_limit: Some(50), credits_reset_at: Some(now + 100) },
            FlowProfile { id: None, name: "Unselected".into(), is_default: false, selected: false, missing: false, credits: Some(50), credits_limit: Some(50), credits_reset_at: Some(now + 10) },
        ];
        // needed=30: only B's limit covers it -> B's reset wins.
        assert_eq!(compute_flow_quota_retry_at(Some(&profiles), 30, now), now + 100 + flow_quota_margin_seconds());
        // needed=99: no limit covers it -> still wake at earliest valid reset (B), not fallback wait.
        assert_eq!(compute_flow_quota_retry_at(Some(&profiles), 99, now), now + 100 + flow_quota_margin_seconds());
    }

    #[test]
    fn quota_retry_falls_back_when_no_reset_known() {
        let now = 1_000_000;
        let profiles = vec![
            FlowProfile { id: None, name: "A".into(), is_default: false, selected: true, missing: false, credits: Some(0), credits_limit: Some(20), credits_reset_at: None },
        ];
        assert_eq!(
            compute_flow_quota_retry_at(Some(&profiles), 30, now),
            now + flow_quota_fallback_wait_seconds()
        );
    }
}
