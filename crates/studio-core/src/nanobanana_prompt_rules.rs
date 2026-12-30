//! Shared image-prompt rules for Nano Banana 2 and Nano Banana 3 (D-96, D-149, D-150, D-151).
//!
//! Mirrors `app/nanobanana_prompt_rules.py`.
//! Positive framing ONLY — no negative prompt field or "Never photorealistic" suffix (D-150).

use crate::art_direction::ArtDirection;
use crate::config_loader::{load_config, ConfigError, StudioConfig};
use regex::Regex;
use serde_json::Value as JsonValue;
use std::sync::OnceLock;

fn quotes_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"["']"#).unwrap_or_else(|e| panic!("invalid quotes regex: {e}")))
}

fn sentence_split_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[.!?]\s+").unwrap_or_else(|e| panic!("invalid sentence regex: {e}"))
    })
}

fn multi_space_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s{2,}").unwrap_or_else(|e| panic!("invalid whitespace regex: {e}"))
    })
}

/// Detect dominant emotional beat: `[BEAT:xxx]` tag in `visual` -> keyword scan -> default.
pub fn detect_beat(text: &str, visual: &str, config: &StudioConfig) -> String {
    if let Some(tagged) = config.beat_keywords.tagged_beat(visual) {
        if config.beat_lighting.beats.contains_key(&tagged) {
            return tagged;
        }
    }
    config
        .beat_keywords
        .matched_keyword(text)
        .map(|kw| kw.beat.clone())
        .unwrap_or_else(|| config.beat_keywords.default_beat.clone())
}

pub fn detect_beat_default(text: &str, visual: &str) -> Result<String, ConfigError> {
    let cfg = load_config(None)?;
    Ok(detect_beat(text, visual, &cfg))
}

pub fn is_environment_only(visual: &str, shot: &str, action: &str, config: &StudioConfig) -> bool {
    let combined = format!("{visual} {shot} {action}").to_lowercase();
    let id = &config.character_identity;
    let has_env = id
        .environment_signals
        .iter()
        .any(|k| combined.contains(&k.to_lowercase()));
    let has_subject = id
        .subject_signals
        .iter()
        .any(|k| combined.contains(&k.to_lowercase()));
    has_env && !has_subject
}

pub fn extract_action_desc(scene: &JsonValue) -> String {
    let visual = scene
        .get("visual_description")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let story_beat = scene
        .get("story_beat")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let narration = scene
        .get("narration")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();

    if visual.chars().count() > 15 {
        return visual.chars().take(300).collect();
    }
    if story_beat.chars().count() > 15 {
        return story_beat.chars().take(250).collect();
    }
    if narration.chars().count() > 15 {
        let cleaned = quotes_regex().replace_all(narration, "");
        let mut out_parts = Vec::new();
        let mut last = 0;
        for m in sentence_split_regex().find_iter(&cleaned) {
            out_parts.push(cleaned[last..m.start() + 1].to_string());
            last = m.end();
            if out_parts.len() == 2 {
                break;
            }
        }
        if out_parts.len() < 2 && last < cleaned.len() {
            out_parts.push(cleaned[last..].to_string());
        }
        return out_parts.join(" ").chars().take(200).collect();
    }
    "An ominous investigation unfolds in shadows.".to_string()
}

/// Decide whether the protagonist is actually in frame based on SystemOne `shot_type`.
pub fn character_present(scene: &JsonValue, config: &StudioConfig) -> bool {
    let shot_type = scene
        .get("shot_type")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let visual = scene
        .get("visual_description")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let shot = scene
        .get("shot")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let action = extract_action_desc(scene);

    if shot_type == "character_portrait" {
        return true;
    }
    if shot_type == "wide_establishing" {
        return false;
    }
    if shot_type == "close_up_detail" {
        let detail_text = format!("{visual} {action}").to_lowercase();
        let id = &config.character_identity;
        if id.mentions_character(&detail_text) {
            return true;
        }
        return id
            .detail_attribution_tokens
            .iter()
            .any(|k| detail_text.contains(&k.to_lowercase()));
    }

    !is_environment_only(visual, shot, &action, config)
}

pub fn strip_character_names(text: &str, config: &StudioConfig) -> String {
    let id = &config.character_identity;
    if id.name_pattern.is_empty() {
        return text.trim().to_string();
    }
    let Ok(re) = Regex::new(&format!("(?i){}", id.name_pattern)) else {
        return text.trim().to_string();
    };
    let replaced = re.replace_all(text, id.name_replacement.as_str());
    multi_space_regex()
        .replace_all(&replaced, " ")
        .trim()
        .to_string()
}

/// Unified positive-framing image prompt builder shared across Mode A and Mode C (D-150, D-151).
#[allow(clippy::too_many_arguments)]
pub fn build_asset_image_prompt(
    subject: &str,
    kind: &str,
    art_direction: Option<&ArtDirection>,
    lighting: &str,
    palette: &str,
    camera: &str,
    empty_frame: bool,
    config: &StudioConfig,
) -> String {
    let mut style_lock = config.image_rules.style_lock.trim();
    let mut character_spec = config.image_rules.character_spec.trim();
    if let Some(ad) = art_direction {
        if !ad.style_lock.trim().is_empty() {
            style_lock = ad.style_lock.trim();
        }
        if !ad.character_spec.trim().is_empty() {
            character_spec = ad.character_spec.trim();
        }
    }

    let subject_text = {
        let trimmed = subject.trim();
        if trimmed.is_empty() {
            "an empty interior, moody and dimly lit"
        } else {
            trimmed
        }
    };

    let mut parts = vec!["16:9 full-bleed single continuous still frame.".to_string()];
    if !camera.is_empty() {
        parts.push(format!("Camera framing: {camera}."));
    }
    if kind == "character" && !character_spec.is_empty() {
        parts.push(format!(
            "Subject: {character_spec}, matching reference image identity."
        ));
        parts.push(
            "Maintain character identity across all frames using the matching reference image character identity (coat, fur collar, vest, ring)."
                .to_string(),
        );
    }
    parts.push(format!("Subject and environment: {subject_text}."));
    if empty_frame {
        parts.push("No person in frame.".to_string());
    }
    let lit_text = if lighting.is_empty() {
        "cinematic chiaroscuro, deep shadow, cold blue-grey with restrained amber highlight"
    } else {
        lighting
    };
    parts.push(format!("Lighting: {lit_text}."));

    let pal_text = if palette.is_empty() {
        "charcoal black, cold slate blue, restrained amber highlight, deep-red accent"
    } else {
        palette
    };
    parts.push(format!("Color palette: {pal_text}."));

    if !style_lock.is_empty() && !subject_text.to_lowercase().contains("style lock") {
        parts.push(format!("STYLE LOCK: {style_lock}."));
    }

    parts.join(" ")
}

/// Build a scene-adaptive positive Nano Banana image prompt from a storyboard scene JSON object.
pub fn build_nanobanana_image_prompt(
    scene: &JsonValue,
    art_direction: Option<&ArtDirection>,
    config: &StudioConfig,
) -> String {
    let shot = scene
        .get("shot")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Cinematic horror medium shot");
    let action_desc = extract_action_desc(scene);
    let visual = scene
        .get("visual_description")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let beat_source = format!(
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
    let beat = detect_beat(&beat_source, visual, config);
    let (lighting, palette) = config.beat_lighting.for_beat(&beat);

    let in_frame = character_present(scene, config);
    let subject = if in_frame {
        format!("Action and context: {action_desc}.")
    } else {
        strip_character_names(&action_desc, config)
    };

    let mut prompt = build_asset_image_prompt(
        &subject,
        if in_frame { "character" } else { "background" },
        art_direction,
        lighting,
        palette,
        shot,
        !in_frame,
        config,
    );

    let p_lower = prompt.to_lowercase();
    let id = &config.character_identity;
    if in_frame && id.mentions_character(&p_lower) {
        if !id.has_reference(&p_lower) {
            prompt.push_str(&id.reference_clause);
        }
        if !id.has_costume(&p_lower) {
            prompt.push_str(&id.costume_clause);
        }
    }
    prompt
}

/// Mode-aware image prompt builder:
/// - Mode B (`"code"`) and Mode C (`"gemini"`) keep `"No person in frame."` for empty background plates.
/// - Mode A (`"flow"` / `muse2api`) renders single full scenes directly and NEVER emits `"No person in frame."`.
pub fn build_nanobanana_image_prompt_for_mode(
    scene: &JsonValue,
    art_direction: Option<&ArtDirection>,
    config: &StudioConfig,
    production_mode: &str,
) -> String {
    let mode = production_mode.trim().to_ascii_lowercase();
    if matches!(mode.as_str(), "code" | "gemini") {
        return build_nanobanana_image_prompt(scene, art_direction, config);
    }

    let shot = scene
        .get("shot")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Cinematic horror medium shot");
    let action_desc = extract_action_desc(scene);
    let visual = scene
        .get("visual_description")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let beat_source = format!(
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
    let beat = detect_beat(&beat_source, visual, config);
    let (lighting, palette) = config.beat_lighting.for_beat(&beat);

    let id = &config.character_identity;
    let combined_lower = format!("{action_desc} {visual}").to_lowercase();
    let mentions_protagonist = id.mentions_character(&combined_lower);
    let in_frame = if !visual.is_empty() {
        mentions_protagonist || id.has_costume(&combined_lower)
    } else {
        character_present(scene, config) || mentions_protagonist || id.has_costume(&combined_lower)
    };

    let subject = if in_frame {
        format!("Action and context: {action_desc}.")
    } else {
        action_desc.clone()
    };

    let mut prompt = build_asset_image_prompt(
        &subject,
        if in_frame { "character" } else { "background" },
        art_direction,
        lighting,
        palette,
        shot,
        false,
        config,
    );

    let p_lower = prompt.to_lowercase();
    if in_frame && id.mentions_character(&p_lower) {
        if !id.has_reference(&p_lower) {
            prompt.push_str(&id.reference_clause);
        }
        if !id.has_costume(&p_lower) {
            prompt.push_str(&id.costume_clause);
        }
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn real_config() -> StudioConfig {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config");
        load_config(Some(&dir)).unwrap()
    }

    #[test]
    fn detects_beat_by_tag_then_priority() {
        let cfg = real_config();
        assert_eq!(
            detect_beat("blood everywhere", "[BEAT:memory] hall", &cfg),
            "memory"
        );
        // revelation (priority 140) precedes violence (priority 210)
        assert_eq!(
            detect_beat("Victor discovers the blood-soaked letter", "", &cfg),
            "revelation"
        );
        assert_eq!(detect_beat("ordinary afternoon tea", "", &cfg), "default");
    }

    #[test]
    fn framing_controls_character_presence_and_positive_prompt() {
        let cfg = real_config();
        let portrait = json!({
            "shot_type": "character_portrait",
            "shot": "Character portrait shot",
            "narration": "I could not look away from him."
        });
        let wide = json!({
            "shot_type": "wide_establishing",
            "shot": "Wide establishing shot",
            "visual_description": "wide establishing shot of the drowned manor, no figures",
            "narration": "Victor watched the manor sink into the fog."
        });
        let detail = json!({
            "shot_type": "close_up_detail",
            "shot": "Close-up detail shot",
            "visual_description": "a rusted iron key on a Victorian desk"
        });
        let detail_hand = json!({
            "shot_type": "close_up_detail",
            "shot": "Close-up detail shot",
            "visual_description": "his hand trembles over the iron key"
        });

        assert!(character_present(&portrait, &cfg));
        assert!(!character_present(&wide, &cfg));
        assert!(!character_present(&detail, &cfg));
        assert!(character_present(&detail_hand, &cfg));

        let wide_prompt = build_nanobanana_image_prompt(&wide, None, &cfg);
        assert!(wide_prompt.contains("16:9"));
        assert!(wide_prompt.contains("STYLE LOCK:"));
        assert!(wide_prompt.contains("No person in frame."));
        assert!(!wide_prompt.contains("Victor"));
        assert!(!wide_prompt.to_lowercase().contains("never photorealistic"));

        let portrait_prompt = build_nanobanana_image_prompt(&portrait, None, &cfg);
        assert!(portrait_prompt.to_lowercase().contains("reference image"));
        assert!(portrait_prompt.to_lowercase().contains("coat"));
        assert!(portrait_prompt.contains("STYLE LOCK:"));
        assert!(!portrait_prompt
            .to_lowercase()
            .contains("never photorealistic"));
    }

    #[test]
    fn mode_a_never_emits_no_person_in_frame_while_mode_b_and_c_keep_it() {
        let cfg = real_config();
        let wide_guard = json!({
            "shot_type": "wide_establishing",
            "shot": "Wide establishing shot",
            "visual_description": "a weary guard watches luggage crawl through an X-ray belt in an empty airport terminal",
            "narration": "For five years I worked graveyard security at a small airport."
        });

        let flow_prompt = build_nanobanana_image_prompt_for_mode(&wide_guard, None, &cfg, "flow");
        assert!(!flow_prompt.to_lowercase().contains("no person in frame"));
        assert!(flow_prompt.contains("weary guard"));

        let mode_b_prompt = build_nanobanana_image_prompt_for_mode(&wide_guard, None, &cfg, "code");
        assert!(mode_b_prompt.contains("No person in frame."));

        let mode_c_prompt =
            build_nanobanana_image_prompt_for_mode(&wide_guard, None, &cfg, "gemini");
        assert!(mode_c_prompt.contains("No person in frame."));
    }

    #[test]
    fn mode_a_costume_match_attaches_reference_identity_without_no_person() {
        let cfg = real_config();
        let wide_costumed = json!({
            "shot_type": "wide_establishing",
            "shot": "Wide establishing shot",
            "visual_description": "Lean man in fur-collared coat and a woman wait under dim fortress lamps in a winding queue",
            "narration": "We stayed in the queue past midnight."
        });

        let flow_prompt =
            build_nanobanana_image_prompt_for_mode(&wide_costumed, None, &cfg, "flow");
        assert!(
            flow_prompt.to_lowercase().contains("reference image"),
            "expected reference image identity clause, got: {flow_prompt}"
        );
        assert!(!flow_prompt.to_lowercase().contains("no person in frame"));
    }

    #[test]
    fn mode_a_other_character_portrait_and_detail_do_not_force_protagonist() {
        let cfg = real_config();
        let alex_portrait = json!({
            "shot_type": "character_portrait",
            "shot": "Character portrait shot",
            "visual_description": "Alex turns sharply in the concrete corridor wearing a mud-stained hoodie, wide panicked eyes caught in flashlight beam",
            "narration": "Alex turned back toward the stairwell in panic."
        });
        let alex_hand = json!({
            "shot_type": "close_up_detail",
            "shot": "Close-up detail shot",
            "visual_description": "Alex grips the broken door frame as his hand trembles in the sweeping flashlight beam inside the damp stairwell",
            "narration": "His hand shook against the concrete."
        });
        let lone_phone = json!({
            "shot_type": "character_portrait",
            "shot": "Character portrait shot",
            "visual_description": "A ringing smartphone vibrates and spins across cracked dusty corridor tiles as cold rain mist drifts through a shattered doorway",
            "narration": "His phone rang somewhere down the corridor."
        });

        for scene in [&alex_portrait, &alex_hand, &lone_phone] {
            let prompt = build_nanobanana_image_prompt_for_mode(scene, None, &cfg, "flow");
            let lower = prompt.to_lowercase();
            assert!(
                !lower.contains("reference image"),
                "must not inject Victor ref into non-Victor Mode A scene: {prompt}"
            );
            assert!(
                !lower.contains("fur collar"),
                "must not inject Victor costume into non-Victor Mode A scene: {prompt}"
            );
            assert!(
                !lower.contains("no person in frame"),
                "Mode A must never emit No person in frame: {prompt}"
            );
        }
        let alex_prompt =
            build_nanobanana_image_prompt_for_mode(&alex_portrait, None, &cfg, "flow");
        assert!(alex_prompt.contains("Alex"));
    }
}
