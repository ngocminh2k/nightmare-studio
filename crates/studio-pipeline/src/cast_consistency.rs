//! Episode cast sheet extraction, group-inclusion detection, and multi-reference binding.
//!
//! Ensures the protagonist (Victor Kane) is never dropped or replaced by strangers in `"we"` /
//! group scenes, and locks recurring companions to dedicated reference portraits rendered in the
//! exact same 2.5D Western dark graphic-novel comic ink style.

use crate::error::PipelineResult;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use studio_core::config_loader::{contains_whole_token, StudioConfig};
use studio_providers::contracts::{ChatMessage, LlmProvider, MediaProvider};

pub const CAST_SHEET_FILENAME: &str = "cast_sheet.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastMember {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub role: String,
    #[serde(default)]
    pub age_gender: String,
    #[serde(default)]
    pub appearance: String,
    #[serde(default)]
    pub outfit: String,
    #[serde(default)]
    pub reference_path: String,
}

impl CastMember {
    pub fn matches_text(&self, text: &str) -> bool {
        if !self.name.trim().is_empty() && contains_whole_token(text, self.name.trim()) {
            return true;
        }
        self.aliases
            .iter()
            .any(|a| !a.trim().is_empty() && contains_whole_token(text, a.trim()))
    }

    pub fn summary_line(&self) -> String {
        let mut details = Vec::new();
        if !self.age_gender.trim().is_empty() {
            details.push(self.age_gender.trim().to_string());
        }
        if !self.appearance.trim().is_empty() {
            details.push(self.appearance.trim().to_string());
        }
        if !self.outfit.trim().is_empty() {
            details.push(self.outfit.trim().to_string());
        }
        format!("{} ({}): {}", self.name, self.role, details.join(", "))
    }

    pub fn existing_ref(&self) -> Option<PathBuf> {
        let trimmed = self.reference_path.trim();
        if trimmed.is_empty() {
            return None;
        }
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            Some(p)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeCastSheet {
    pub protagonist: CastMember,
    #[serde(default)]
    pub companions: Vec<CastMember>,
}

impl EpisodeCastSheet {
    pub fn protagonist_only(protagonist_ref: &Path, config: &StudioConfig) -> Self {
        Self {
            protagonist: CastMember {
                name: "Victor Kane".to_string(),
                aliases: vec!["Victor".to_string(), "investigator".to_string()],
                role: "protagonist".to_string(),
                age_gender: "late-30s man".to_string(),
                appearance: "gaunt sharp-featured face, messy tousled dark hair, intense wide staring eyes".to_string(),
                outfit: "dark charcoal wool coat with shaggy black fur collar over deep red collared shirt and dark vest, silver ring".to_string(),
                reference_path: if protagonist_ref.as_os_str().is_empty() {
                    let fallback = Path::new("assets/mrkane-flow-reference.png");
                    if fallback.is_file() {
                        fallback.to_string_lossy().into_owned()
                    } else {
                        String::new()
                    }
                } else {
                    protagonist_ref.to_string_lossy().into_owned()
                },
            },
            companions: Vec::new(),
        }
        .with_config_spec(config)
    }

    fn with_config_spec(mut self, config: &StudioConfig) -> Self {
        let spec = config.image_rules.character_spec.trim();
        if !spec.is_empty() && self.protagonist.appearance.is_empty() {
            self.protagonist.appearance = spec.to_string();
        }
        self
    }

    pub fn load_from_dir(output_dir: &Path) -> Option<Self> {
        let path = output_dir.join(CAST_SHEET_FILENAME);
        let raw = fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save_to_dir(&self, output_dir: &Path) -> PipelineResult<PathBuf> {
        fs::create_dir_all(output_dir)?;
        let path = output_dir.join(CAST_SHEET_FILENAME);
        fs::write(&path, serde_json::to_string_pretty(self)?)?;
        Ok(path)
    }

    pub fn format_for_prompt(&self) -> String {
        let mut lines = vec!["EPISODE CAST SHEET (use EXACT names & outfits — never invent strangers or swap genders):".to_string()];
        lines.push(format!("- {}", self.protagonist.summary_line()));
        for comp in &self.companions {
            lines.push(format!("- {}", comp.summary_line()));
        }
        lines.join("\n")
    }
}

fn arch_false_positive_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:two|three|four|five)[- ](?:story|storey|walls?|corners?|sides?|floors?|levels?|doors?|windows?|rooms?|beds?)\b")
            .unwrap_or_else(|e| panic!("invalid arch regex: {e}"))
    })
}

fn group_phrase_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:four\s+(?:young\s+|bored\s+|silent\s+|pale\s+|terrified\s+|panicked\s+)?(?:men|friends|figures|guys|boys)|three\s+(?:young\s+|pale\s+|terrified\s+|frightened\s+)?(?:men|friends|figures|guys|boys)|all\s+four|group\s+of\s+(?:friends|men|young\s+men)|all\s+of\s+us)\b",
        )
        .unwrap_or_else(|e| panic!("invalid group phrase regex: {e}"))
    })
}

fn unnamed_friends_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:four|three|friends|group\s+of|all\s+four|all\s+of\s+us)\b")
            .unwrap_or_else(|e| panic!("invalid friends regex: {e}"))
    })
}

fn first_person_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:we|us|our|ourselves|i|my|me)\b")
            .unwrap_or_else(|e| panic!("invalid first-person regex: {e}"))
    })
}

fn multi_named_companion_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\band\b|,").unwrap_or_else(|e| panic!("invalid conjunction regex: {e}"))
    })
}

fn explicit_trio_without_victor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:three\s+(?:men|friends|figures|guys|boys))\b")
            .unwrap_or_else(|e| panic!("invalid trio regex: {e}"))
    })
}

/// True when a scene depicts the narrator's group together (excluding architectural phrases like
/// `"four-story pale stone hospital"` or `"four walls"`).
pub fn scene_depicts_protagonist_group(narration: &str, visual: &str) -> bool {
    let sanitized_vis = arch_false_positive_re().replace_all(visual, " ");
    let vis_clean = sanitized_vis.as_ref();
    if group_phrase_re().is_match(vis_clean) {
        return true;
    }
    if first_person_re().is_match(narration)
        && explicit_trio_without_victor_re().is_match(vis_clean)
    {
        return true;
    }
    if first_person_re().is_match(narration)
        && multi_named_companion_re().is_match(vis_clean)
        && contains_whole_token(vis_clean, "friends")
    {
        return true;
    }
    false
}

/// Resolve ordered reference image paths and an explicit `@ImageN` / `Image N` binding clause
/// for one Mode A scene.
pub fn resolve_scene_cast_references(
    scene: &Value,
    sheet: &EpisodeCastSheet,
    use_at_tags: bool,
) -> (Vec<PathBuf>, String) {
    let str_of = |k: &str| scene.get(k).and_then(Value::as_str).unwrap_or("").trim();
    let narration = str_of("narration");
    let visual = str_of("visual_description");

    let protagonist_hit = sheet.protagonist.matches_text(visual)
        || contains_whole_token(visual, "coat")
        || contains_whole_token(visual, "fur collar")
        || contains_whole_token(visual, "vest")
        || contains_whole_token(visual, "ring")
        || scene_depicts_protagonist_group(narration, visual);

    let named_companions: Vec<&CastMember> = sheet
        .companions
        .iter()
        .filter(|c| c.matches_text(visual))
        .collect();

    let include_group_companions =
        scene_depicts_protagonist_group(narration, visual) || unnamed_friends_re().is_match(visual);

    let mut chosen: Vec<&CastMember> = Vec::new();
    if protagonist_hit {
        chosen.push(&sheet.protagonist);
    }
    for comp in named_companions {
        if chosen.len() >= 4 {
            break;
        }
        if !chosen
            .iter()
            .any(|m| m.name.eq_ignore_ascii_case(&comp.name))
        {
            chosen.push(comp);
        }
    }
    if include_group_companions && chosen.len() < 4 {
        for comp in &sheet.companions {
            if chosen.len() >= 4 {
                break;
            }
            if !chosen
                .iter()
                .any(|m| m.name.eq_ignore_ascii_case(&comp.name))
            {
                chosen.push(comp);
            }
        }
    }

    let mut ref_paths = Vec::new();
    let mut bindings = Vec::new();
    for member in chosen {
        if let Some(path) = member.existing_ref() {
            ref_paths.push(path);
            let tag = if use_at_tags {
                format!("@Image{}", ref_paths.len())
            } else {
                format!("Image {}", ref_paths.len())
            };
            bindings.push(format!("{tag} is {}", member.summary_line()));
        }
    }

    if bindings.is_empty() {
        (Vec::new(), String::new())
    } else {
        (
            ref_paths,
            format!("Character identity locks: {}.", bindings.join("; ")),
        )
    }
}

fn slug_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == ' ' || ch == '-' || ch == '_') && !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "companion".to_string()
    } else {
        trimmed
    }
}

/// Generate clean waist-up Western 2.5D dark graphic-novel reference portraits for companions
/// missing a `reference_path` (WITHOUT attaching Victor's face ref, so faces stay distinct).
pub async fn ensure_companion_reference_images(
    media: &dyn MediaProvider,
    sheet: &mut EpisodeCastSheet,
    cast_refs_dir: &Path,
    style_lock: &str,
) -> PipelineResult<usize> {
    let mut generated = 0usize;
    let lock = if style_lock.trim().is_empty() {
        "2.5D Western dark graphic-novel comic illustration, tightly inked gritty linework, heavy ink cross-hatching, painterly cel shading, grounded adult facial proportions, cinematic chiaroscuro, volumetric haze"
    } else {
        style_lock.trim()
    };

    for comp in &mut sheet.companions {
        if comp.existing_ref().is_some() {
            continue;
        }
        fs::create_dir_all(cast_refs_dir)?;
        let out_path = cast_refs_dir.join(format!("{}.png", slug_name(&comp.name)));
        let prompt = format!(
            "16:9 single waist-up character portrait centered against a plain dark charcoal studio background. \
             Subject: {} ({}), {}, wearing {}. Natural neutral tense expression, sharp distinct facial structure. \
             Clean unmarked edges, consistent single figure. \
             Lighting: soft cold slate-blue directional key light with crisp rim highlight. \
             Color palette: charcoal black, cold slate blue, muted olive-grey. \
             STYLE LOCK: {lock}.",
            comp.name, comp.age_gender, comp.appearance, comp.outfit
        );
        if let Ok(saved) = media.generate_image(&prompt, &out_path).await {
            if saved.is_file() {
                comp.reference_path = saved.to_string_lossy().into_owned();
                generated += 1;
            }
        }
    }
    Ok(generated)
}

/// Extract recurring named companions from a Mode A script in one concise JSON LLM call.
pub async fn extract_mode_a_cast_sheet(
    llm: &dyn LlmProvider,
    script: &str,
    protagonist_ref: &Path,
    config: &StudioConfig,
) -> EpisodeCastSheet {
    let mut sheet = EpisodeCastSheet::protagonist_only(protagonist_ref, config);
    if script.trim().is_empty() {
        return sheet;
    }
    let excerpt: String = script.chars().take(6000).collect();
    let system = "Extract up to 4 recurring human companions (EXCLUDING Victor Kane, the narrator) from the story script. \
                  Return strict JSON only: {\"companions\":[{\"name\":\"Mark\",\"aliases\":[],\"age_gender\":\"mid-20s man\",\"appearance\":\"...\",\"outfit\":\"...\"}]}. \
                  Use grounded, distinct adult appearances and practical outfits matching the story setting. No commentary.";
    let Ok(raw) = llm
        .generate(&[ChatMessage::system(system), ChatMessage::user(excerpt)])
        .await
    else {
        return sheet;
    };
    let mut cleaned = raw.trim();
    if let Some((_, rest)) = cleaned.split_once("```json") {
        cleaned = rest.split("```").next().unwrap_or(rest).trim();
    } else if let Some((_, rest)) = cleaned.split_once("```") {
        cleaned = rest.split("```").next().unwrap_or(rest).trim();
    }
    let Some(start) = cleaned.find('{') else {
        return sheet;
    };
    let Some(end) = cleaned.rfind('}') else {
        return sheet;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&cleaned[start..=end]) else {
        return sheet;
    };
    let Some(items) = parsed.get("companions").and_then(Value::as_array) else {
        return sheet;
    };
    for item in items.iter().take(4) {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if name.is_empty() || sheet.protagonist.matches_text(name) {
            continue;
        }
        let aliases = item
            .get("aliases")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        sheet.companions.push(CastMember {
            name: name.to_string(),
            aliases,
            role: "companion".to_string(),
            age_gender: item
                .get("age_gender")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            appearance: item
                .get("appearance")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            outfit: item
                .get("outfit")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            reference_path: String::new(),
        });
    }
    let _ = json!(null);
    sheet
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn mk_sheet(tmp: &TempDir) -> EpisodeCastSheet {
        let mk_file = |name: &str| {
            let p = tmp.path().join(name);
            fs::write(&p, b"PNG").unwrap();
            p.to_string_lossy().into_owned()
        };
        EpisodeCastSheet {
            protagonist: CastMember {
                name: "Victor Kane".to_string(),
                aliases: vec!["Victor".to_string()],
                role: "protagonist".to_string(),
                age_gender: "late-30s man".to_string(),
                appearance: "gaunt face, messy dark hair".to_string(),
                outfit: "black fur-collared coat, red vest".to_string(),
                reference_path: mk_file("victor.png"),
            },
            companions: vec![
                CastMember {
                    name: "Mark".to_string(),
                    aliases: vec![],
                    role: "companion".to_string(),
                    age_gender: "mid-20s man".to_string(),
                    appearance: "tousled brown hair".to_string(),
                    outfit: "charcoal zip jacket".to_string(),
                    reference_path: mk_file("mark.png"),
                },
                CastMember {
                    name: "Dan".to_string(),
                    aliases: vec![],
                    role: "companion".to_string(),
                    age_gender: "mid-20s man".to_string(),
                    appearance: "dark beanie".to_string(),
                    outfit: "olive utility jacket".to_string(),
                    reference_path: mk_file("dan.png"),
                },
                CastMember {
                    name: "Alex".to_string(),
                    aliases: vec![],
                    role: "companion".to_string(),
                    age_gender: "early-20s man".to_string(),
                    appearance: "curly dark hair".to_string(),
                    outfit: "olive-grey hoodie".to_string(),
                    reference_path: mk_file("alex.png"),
                },
            ],
        }
    }

    #[test]
    fn excludes_architectural_false_positives_and_detects_real_groups() {
        assert!(!scene_depicts_protagonist_group(
            "When the hospital finally appeared through the windshield.",
            "Rusted gate before four-story pale stone hospital with black windows."
        ));
        assert!(!scene_depicts_protagonist_group(
            "We stood inside.",
            "Empty ward with four walls and cracked concrete tiles."
        ));
        assert!(scene_depicts_protagonist_group(
            "We laughed nervously.",
            "Four young men laugh nervously inside a dark car."
        ));
        assert!(scene_depicts_protagonist_group(
            "Not because we were brave.",
            "Four bored friends loiter outside the dark hospital."
        ));
        assert!(scene_depicts_protagonist_group(
            "We stepped into the dark ward.",
            "Three men sweep flashlights across cracked tiles."
        ));
    }

    #[test]
    fn binds_victor_in_groups_isolates_companions_and_leaves_pure_env_empty() {
        let tmp = TempDir::new().unwrap();
        let sheet = mk_sheet(&tmp);

        let group_scene = json!({
            "narration": "Not because we were brave.",
            "visual_description": "Four bored friends loiter outside the dark hospital."
        });
        let (refs, clause) = resolve_scene_cast_references(&group_scene, &sheet, true);
        assert_eq!(refs.len(), 4);
        assert!(refs[0].ends_with("victor.png"));
        assert!(clause.contains("@Image1 is Victor Kane"));
        assert!(clause.contains("@Image2 is Mark"));
        assert!(clause.contains("@Image4 is Alex"));

        let alex_solo = json!({
            "narration": "Alex reached into the wall hole.",
            "visual_description": "Alex reaches into the jagged wall hole and recoils in shock."
        });
        let (alex_refs, alex_clause) = resolve_scene_cast_references(&alex_solo, &sheet, true);
        assert_eq!(alex_refs.len(), 1);
        assert!(alex_refs[0].ends_with("alex.png"));
        assert!(alex_clause.contains("@Image1 is Alex"));
        assert!(!alex_clause.contains("Victor"));

        let pure_env = json!({
            "narration": "An empty room is never only a room.",
            "visual_description": "Empty concrete ward with peeling paint, door swinging slowly."
        });
        let (env_refs, env_clause) = resolve_scene_cast_references(&pure_env, &sheet, true);
        assert!(env_refs.is_empty());
        assert!(env_clause.is_empty());
    }
}
