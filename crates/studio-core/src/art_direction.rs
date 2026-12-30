//! Project-scoped art direction resolver (D-149, D-150).
//!
//! Mirrors `app/art_direction.py`.
//! Each key (`style_lock`, `character_spec`, `image_rules`) falls back independently
//! from `project_strategy.strategy_json.art_direction` to `config/prompt/image_rules.yaml`.
//! Positive framing only — no `negative_prompt` field (D-150).

use crate::config_loader::ImageRulesConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;

pub const STRATEGY_KEY: &str = "art_direction";
pub const OVERRIDABLE_KEYS: [&str; 3] = ["style_lock", "character_spec", "image_rules"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtDirection {
    pub style_lock: String,
    pub character_spec: String,
    pub image_rules: String,
    /// `"project"` if any key was overridden by the project strategy, else `"software"`.
    pub source: String,
}

impl ArtDirection {
    pub fn is_project_override(&self) -> bool {
        self.source == "project"
    }
}

fn override_value<'a>(strategy: Option<&'a JsonValue>, key: &str) -> Option<&'a str> {
    let raw = strategy?.as_object()?.get(STRATEGY_KEY)?.as_object()?;
    raw.get(key)
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Merge project `art_direction` overrides with software defaults per key.
pub fn resolve_art_direction(
    strategy: Option<&JsonValue>,
    defaults: &ImageRulesConfig,
) -> ArtDirection {
    let style_override = override_value(strategy, "style_lock");
    let char_override = override_value(strategy, "character_spec");
    let rules_override = override_value(strategy, "image_rules");
    let has_override =
        style_override.is_some() || char_override.is_some() || rules_override.is_some();

    ArtDirection {
        style_lock: style_override
            .map(str::to_string)
            .unwrap_or_else(|| defaults.style_lock.trim().to_string()),
        character_spec: char_override
            .map(str::to_string)
            .unwrap_or_else(|| defaults.character_spec.trim().to_string()),
        image_rules: rules_override
            .map(str::to_string)
            .unwrap_or_else(|| defaults.image_rules.trim().to_string()),
        source: if has_override {
            "project".to_string()
        } else {
            "software".to_string()
        },
    }
}

/// Extract only the valid non-empty `art_direction` keys from a strategy object.
pub fn art_direction_from_strategy(strategy: Option<&JsonValue>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(raw) = strategy
        .and_then(JsonValue::as_object)
        .and_then(|m| m.get(STRATEGY_KEY))
        .and_then(JsonValue::as_object)
    else {
        return out;
    };
    for key in OVERRIDABLE_KEYS {
        if let Some(val) = raw.get(key).and_then(JsonValue::as_str) {
            if !val.trim().is_empty() {
                out.insert(key.to_string(), val.to_string());
            }
        }
    }
    out
}

/// Immutably return a new `strategy_json` with updated `art_direction` entries merged in.
pub fn merge_art_direction(
    strategy: Option<&JsonValue>,
    art_direction: &BTreeMap<String, String>,
) -> JsonValue {
    let mut merged = strategy
        .and_then(JsonValue::as_object)
        .cloned()
        .unwrap_or_else(JsonMap::new);
    let mut existing = art_direction_from_strategy(strategy);
    for (k, v) in art_direction {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            existing.insert(k.clone(), trimmed.to_string());
        }
    }
    let ad_map: JsonMap<String, JsonValue> = existing
        .into_iter()
        .map(|(k, v)| (k, JsonValue::String(v)))
        .collect();
    merged.insert(STRATEGY_KEY.to_string(), JsonValue::Object(ad_map));
    JsonValue::Object(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_defaults() -> ImageRulesConfig {
        ImageRulesConfig {
            style_lock: "default style".to_string(),
            character_spec: "default character".to_string(),
            image_rules: "default rules".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn resolves_software_defaults_when_no_override() {
        let ad = resolve_art_direction(None, &sample_defaults());
        assert!(!ad.is_project_override());
        assert_eq!(ad.source, "software");
        assert_eq!(ad.style_lock, "default style");
        assert_eq!(ad.character_spec, "default character");
        assert_eq!(ad.image_rules, "default rules");
    }

    #[test]
    fn resolves_per_key_override() {
        let strategy = json!({
            "art_direction": {
                "style_lock": "  watercolor dread  ",
                "character_spec": "   "
            },
            "other_key": 42
        });
        let ad = resolve_art_direction(Some(&strategy), &sample_defaults());
        assert!(ad.is_project_override());
        assert_eq!(ad.style_lock, "watercolor dread");
        assert_eq!(ad.character_spec, "default character");
        assert_eq!(ad.image_rules, "default rules");
    }

    #[test]
    fn merge_art_direction_is_immutable() {
        let orig = json!({
            "keep": true,
            "art_direction": {"style_lock": "old"}
        });
        let mut patch = BTreeMap::new();
        patch.insert("character_spec".to_string(), "new char".to_string());
        let merged = merge_art_direction(Some(&orig), &patch);
        assert_eq!(orig["art_direction"]["character_spec"], JsonValue::Null);
        assert_eq!(merged["keep"], true);
        assert_eq!(merged["art_direction"]["style_lock"], "old");
        assert_eq!(merged["art_direction"]["character_spec"], "new char");
    }
}
