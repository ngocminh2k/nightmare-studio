//! Acting direction policy loader and scene-level validator (D-96, D-124).
//!
//! Mirrors `app/acting_direction.py`.
//! Reads all rig modes, allowed joints, forbidden motions, camera motions,
//! tension levels, and default voice directions from `config/prompt/acting_direction.yaml`.

use crate::config_loader::{default_config_root, yaml_to_json};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use serde_yaml::Value as YamlValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const MAX_VOICE_DIRECTION_CHARS: usize = 260;

pub fn default_acting_policy_path() -> PathBuf {
    default_config_root()
        .join("prompt")
        .join("acting_direction.yaml")
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct ActingDirectionError(pub String);

impl ActingDirectionError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RigModeRule {
    pub name: String,
    pub description: String,
    pub requires_motivation: bool,
    pub requires_action_asset: bool,
    pub allowed_subjects: BTreeSet<String>,
    pub allowed_joints: BTreeSet<String>,
    pub forbidden_motions: BTreeSet<String>,
    pub forbidden_motions_for_human: BTreeSet<String>,
    pub default_joints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActingPolicy {
    pub subject_types: BTreeSet<String>,
    pub rig_modes: BTreeMap<String, RigModeRule>,
    pub reference_patterns: BTreeMap<String, JsonValue>,
    pub camera_motions: BTreeSet<String>,
    pub tension_levels: BTreeSet<String>,
    pub voice_directions: BTreeMap<String, JsonValue>,
}

fn str_set_from_json(val: Option<&JsonValue>, lowercase: bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(arr) = val.and_then(JsonValue::as_array) else {
        return out;
    };
    for item in arr {
        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(if lowercase {
                s.to_lowercase()
            } else {
                s.to_string()
            });
        }
    }
    out
}

pub fn load_acting_policy(path: Option<&Path>) -> Result<ActingPolicy, ActingDirectionError> {
    let target = path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_acting_policy_path);
    let text = fs::read_to_string(&target).map_err(|e| {
        ActingDirectionError::new(format!(
            "Invalid acting policy YAML at {}: {e}",
            target.display()
        ))
    })?;
    let yaml: YamlValue = serde_yaml::from_str(&text).map_err(|e| {
        ActingDirectionError::new(format!(
            "Invalid acting policy YAML at {}: {e}",
            target.display()
        ))
    })?;
    let raw = yaml_to_json(&yaml);
    let Some(map) = raw.as_object() else {
        return Err(ActingDirectionError::new(format!(
            "Invalid acting policy YAML at {}",
            target.display()
        )));
    };

    let subject_types = str_set_from_json(map.get("subject_types"), false);

    let default_cam: BTreeSet<String> = [
        "static",
        "slow_drift",
        "slow_push",
        "handheld_shake",
        "jolt",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let camera_motions = match map.get("camera_motions") {
        Some(JsonValue::Object(cm)) => {
            let s: BTreeSet<String> = cm
                .keys()
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect();
            if s.is_empty() {
                default_cam
            } else {
                s
            }
        }
        Some(v) => {
            let s = str_set_from_json(Some(v), false);
            if s.is_empty() {
                default_cam
            } else {
                s
            }
        }
        None => default_cam,
    };

    let default_tension: BTreeSet<String> = ["calm", "uneasy", "dread", "climax"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let tension_levels = {
        let s = str_set_from_json(map.get("tension_levels"), false);
        if s.is_empty() {
            default_tension
        } else {
            s
        }
    };

    let mut rig_modes = BTreeMap::new();
    if let Some(rm_map) = map.get("rig_modes").and_then(JsonValue::as_object) {
        for (name, cfg_val) in rm_map {
            let Some(cfg) = cfg_val.as_object() else {
                continue;
            };
            let default_joints = cfg
                .get("default_joints")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            rig_modes.insert(
                name.clone(),
                RigModeRule {
                    name: name.clone(),
                    description: cfg
                        .get("description")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_string(),
                    requires_motivation: cfg
                        .get("requires_motivation")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false),
                    requires_action_asset: cfg
                        .get("requires_action_asset")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false),
                    allowed_subjects: str_set_from_json(cfg.get("allowed_subjects"), false),
                    allowed_joints: str_set_from_json(cfg.get("allowed_joints"), false),
                    forbidden_motions: str_set_from_json(cfg.get("forbidden_motions"), true),
                    forbidden_motions_for_human: str_set_from_json(
                        cfg.get("forbidden_motions_for_human"),
                        true,
                    ),
                    default_joints,
                },
            );
        }
    }

    let mut reference_patterns = BTreeMap::new();
    if let Some(rp_map) = map.get("reference_patterns").and_then(JsonValue::as_object) {
        for (k, v) in rp_map {
            if v.is_object() {
                reference_patterns.insert(k.clone(), v.clone());
            }
        }
    }

    let mut voice_directions = BTreeMap::new();
    if let Some(vd_map) = map.get("voice_directions").and_then(JsonValue::as_object) {
        for (k, v) in vd_map {
            if v.is_object() {
                voice_directions.insert(k.trim().to_lowercase(), v.clone());
            }
        }
    }

    Ok(ActingPolicy {
        subject_types,
        rig_modes,
        reference_patterns,
        camera_motions,
        tension_levels,
        voice_directions,
    })
}

fn sorted_keys(set: &BTreeSet<String>) -> Vec<&str> {
    set.iter().map(String::as_str).collect()
}

/// Validate and return a normalized copy of a single scene's acting directive.
pub fn validate_scene_acting(
    scene: &JsonValue,
    policy: Option<&ActingPolicy>,
) -> Result<JsonValue, ActingDirectionError> {
    let owned_policy;
    let active_policy = match policy {
        Some(p) => p,
        None => {
            owned_policy = load_acting_policy(None)?;
            &owned_policy
        }
    };

    let Some(map) = scene.as_object() else {
        return Err(ActingDirectionError::new(
            "Each acting directive must be an object.",
        ));
    };

    let raw_num_val = map.get("scene_number");
    let scene_num = raw_num_val
        .and_then(|v| if v.is_boolean() { None } else { v.as_i64() })
        .filter(|&n| n >= 1)
        .ok_or_else(|| {
            ActingDirectionError::new(format!(
                "Invalid scene_number {raw_num_val:?}: expected integer >= 1."
            ))
        })?;

    let subject_type = map
        .get("subject_type")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    if !active_policy.subject_types.contains(subject_type) {
        return Err(ActingDirectionError::new(format!(
            "Scene {scene_num}: unknown subject_type '{subject_type}'. Allowed: {:?}",
            sorted_keys(&active_policy.subject_types)
        )));
    }

    let rig_mode = map
        .get("rig_mode")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    let Some(rule) = active_policy.rig_modes.get(rig_mode) else {
        let allowed: Vec<&str> = active_policy.rig_modes.keys().map(String::as_str).collect();
        return Err(ActingDirectionError::new(format!(
            "Scene {scene_num}: unknown rig_mode '{rig_mode}'. Allowed: {allowed:?}"
        )));
    };

    if !rule.allowed_subjects.contains(subject_type) {
        return Err(ActingDirectionError::new(format!(
            "Scene {scene_num}: rig_mode '{rig_mode}' is not allowed for subject_type '{subject_type}' (allowed subjects: {:?}).",
            sorted_keys(&rule.allowed_subjects)
        )));
    }

    let motivation = map
        .get("motivation")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    if rule.requires_motivation && motivation.is_empty() {
        return Err(ActingDirectionError::new(format!(
            "Scene {scene_num}: rig_mode '{rig_mode}' requires a non-empty story 'motivation' (never rig without clear narrative purpose)."
        )));
    }

    let required_asset = map
        .get("required_action_asset")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    if rule.requires_action_asset && required_asset.is_empty() {
        return Err(ActingDirectionError::new(format!(
            "Scene {scene_num}: rig_mode '{rig_mode}' requires 'required_action_asset' describing the bespoke prop/pose Artist must create."
        )));
    }

    let joints: Vec<String> = map
        .get("active_joints")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if rule.requires_action_asset && joints.is_empty() {
        return Err(ActingDirectionError::new(format!(
            "Scene {scene_num}: rig_mode '{rig_mode}' must specify 'active_joints' to animate."
        )));
    }
    if !rule.allowed_joints.is_empty() {
        let invalid: Vec<&str> = joints
            .iter()
            .filter(|j| !rule.allowed_joints.contains(j.as_str()))
            .map(String::as_str)
            .collect();
        if !invalid.is_empty() {
            return Err(ActingDirectionError::new(format!(
                "Scene {scene_num}: invalid joints {invalid:?} for rig_mode '{rig_mode}' (allowed: {:?}).",
                sorted_keys(&rule.allowed_joints)
            )));
        }
    }

    let motions: Vec<String> = map
        .get("motions")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut forbidden = rule.forbidden_motions.clone();
    if subject_type == "human" {
        forbidden.extend(rule.forbidden_motions_for_human.iter().cloned());
    }
    let violating: Vec<&str> = motions
        .iter()
        .filter(|m| forbidden.contains(m.as_str()))
        .map(String::as_str)
        .collect();
    if !violating.is_empty() {
        return Err(ActingDirectionError::new(format!(
            "Scene {scene_num}: motion(s) {violating:?} forbidden for subject_type '{subject_type}' in rig_mode '{rig_mode}'."
        )));
    }

    let mut normalized = JsonMap::new();
    normalized.insert(
        "scene_number".to_string(),
        JsonValue::Number(scene_num.into()),
    );
    normalized.insert(
        "subject_type".to_string(),
        JsonValue::String(subject_type.to_string()),
    );
    normalized.insert(
        "rig_mode".to_string(),
        JsonValue::String(rig_mode.to_string()),
    );
    normalized.insert(
        "motivation".to_string(),
        JsonValue::String(motivation.to_string()),
    );
    normalized.insert(
        "active_joints".to_string(),
        JsonValue::Array(joints.into_iter().map(JsonValue::String).collect()),
    );
    normalized.insert(
        "motions".to_string(),
        JsonValue::Array(motions.into_iter().map(JsonValue::String).collect()),
    );
    normalized.insert(
        "required_action_asset".to_string(),
        JsonValue::String(required_asset.to_string()),
    );

    if let Some(hint) = map
        .get("template_hint")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        normalized.insert(
            "template_hint".to_string(),
            JsonValue::String(hint.to_string()),
        );
    }
    if let Some(notes) = map
        .get("notes")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        normalized.insert("notes".to_string(), JsonValue::String(notes.to_string()));
    }
    if let Some(raw_cam) = map
        .get("camera_motion")
        .and_then(JsonValue::as_str)
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
    {
        if !active_policy.camera_motions.is_empty()
            && !active_policy.camera_motions.contains(&raw_cam)
        {
            return Err(ActingDirectionError::new(format!(
                "Scene {scene_num}: unknown camera_motion '{raw_cam}'. Allowed: {:?}",
                sorted_keys(&active_policy.camera_motions)
            )));
        }
        normalized.insert("camera_motion".to_string(), JsonValue::String(raw_cam));
    }
    if let Some(raw_tension) = map
        .get("tension_level")
        .and_then(JsonValue::as_str)
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
    {
        if !active_policy.tension_levels.is_empty()
            && !active_policy.tension_levels.contains(&raw_tension)
        {
            return Err(ActingDirectionError::new(format!(
                "Scene {scene_num}: unknown tension_level '{raw_tension}'. Allowed: {:?}",
                sorted_keys(&active_policy.tension_levels)
            )));
        }
        normalized.insert("tension_level".to_string(), JsonValue::String(raw_tension));
    }
    if let Some(raw_voice) = map
        .get("voice_direction")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let capped: String = raw_voice.chars().take(MAX_VOICE_DIRECTION_CHARS).collect();
        normalized.insert("voice_direction".to_string(), JsonValue::String(capped));
    }

    Ok(JsonValue::Object(normalized))
}

/// Validate a full episode acting direction plan and return normalized scene objects sorted by `scene_number`.
pub fn validate_acting_plan(
    scenes: &[JsonValue],
    policy: Option<&ActingPolicy>,
) -> Result<Vec<JsonValue>, ActingDirectionError> {
    if scenes.is_empty() {
        return Err(ActingDirectionError::new(
            "Acting direction plan must contain at least one scene.",
        ));
    }
    let owned_policy;
    let active_policy = match policy {
        Some(p) => p,
        None => {
            owned_policy = load_acting_policy(None)?;
            &owned_policy
        }
    };
    let mut seen = BTreeSet::new();
    let mut validated = Vec::with_capacity(scenes.len());
    for item in scenes {
        let clean = validate_scene_acting(item, Some(active_policy))?;
        let num = clean
            .get("scene_number")
            .and_then(JsonValue::as_i64)
            .unwrap_or(0);
        if !seen.insert(num) {
            return Err(ActingDirectionError::new(format!(
                "Duplicate scene_number {num} in acting direction plan."
            )));
        }
        validated.push(clean);
    }
    validated.sort_by_key(|row| {
        row.get("scene_number")
            .and_then(JsonValue::as_i64)
            .unwrap_or(0)
    });
    Ok(validated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn real_policy() -> ActingPolicy {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../config/prompt/acting_direction.yaml");
        load_acting_policy(Some(&p)).unwrap()
    }

    #[test]
    fn validates_allowed_modes_and_caps_voice_direction() {
        let policy = real_policy();
        let long_dir = "Speak slowly ".repeat(30);
        let plan = vec![
            json!({
                "scene_number": 2,
                "subject_type": "entity",
                "rig_mode": "uncanny_horror_rig",
                "motivation": "Monster leans unnaturally into frame",
                "active_joints": ["neck_twist", "arm_left"],
                "motions": ["twitch"],
                "camera_motion": "jolt",
                "tension_level": "climax",
                "voice_direction": long_dir,
            }),
            json!({
                "scene_number": 1,
                "subject_type": "human",
                "rig_mode": "subtle_human",
                "motivation": "Cold deduction",
                "active_joints": ["head", "mouth", "eyes"],
                "motions": [],
            }),
        ];
        let clean = validate_acting_plan(&plan, Some(&policy)).unwrap();
        assert_eq!(clean[0]["scene_number"], 1);
        assert_eq!(clean[1]["scene_number"], 2);
        assert_eq!(
            clean[1]["voice_direction"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            MAX_VOICE_DIRECTION_CHARS
        );
    }

    #[test]
    fn rejects_forbidden_human_walk_and_missing_action_asset() {
        let policy = real_policy();
        let bad_walk = json!({
            "scene_number": 1,
            "subject_type": "human",
            "rig_mode": "subtle_human",
            "motivation": "test",
            "active_joints": ["head"],
            "motions": ["walk"],
        });
        assert!(validate_scene_acting(&bad_walk, Some(&policy))
            .unwrap_err()
            .0
            .contains("forbidden"));

        let missing_asset = json!({
            "scene_number": 2,
            "subject_type": "human",
            "rig_mode": "purposeful_prop_action",
            "motivation": "shines flashlight",
            "active_joints": ["arm_left"],
        });
        assert!(validate_scene_acting(&missing_asset, Some(&policy))
            .unwrap_err()
            .0
            .contains("required_action_asset"));

        let dup_plan = vec![
            json!({"scene_number": 1, "subject_type": "environment", "rig_mode": "none"}),
            json!({"scene_number": 1, "subject_type": "environment", "rig_mode": "none"}),
        ];
        assert!(validate_acting_plan(&dup_plan, Some(&policy))
            .unwrap_err()
            .0
            .contains("Duplicate"));
    }
}
