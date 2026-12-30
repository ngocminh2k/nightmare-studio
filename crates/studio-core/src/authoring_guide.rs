//! Channel authoring guide loader — source of truth for Victor Kane's voice (D-145).
//!
//! Mirrors `app/authoring_guide.py`.
//! Loads the 4 verbatim fenced prompt blocks from `config/prompt/victor_kane_authoring_guide.md`
//! alongside the machine-readable `config/prompt/narrator_victor_kane.yaml`.

use crate::config_loader::{default_config_root, yaml_to_json, ConfigError};
use regex::Regex;
use serde_json::Value as JsonValue;
use serde_yaml::Value as YamlValue;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const GUIDE_FILENAME: &str = "victor_kane_authoring_guide.md";
pub const NARRATOR_FILENAME: &str = "narrator_victor_kane.yaml";

fn fenced_block_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)```\r?\n(.*?)\r?\n```")
            .unwrap_or_else(|e| panic!("invalid fenced block regex: {e}"))
    })
}

pub fn default_prompt_dir() -> PathBuf {
    default_config_root().join("prompt")
}

#[derive(Debug, Clone)]
pub struct AuthoringGuide {
    pub guide_text: String,
    pub config: JsonValue,
}

impl AuthoringGuide {
    /// Extract the verbatim prompt blocks fenced with ```` ``` ```` in the guide markdown.
    pub fn blocks(&self) -> Vec<String> {
        fenced_block_regex()
            .captures_iter(&self.guide_text)
            .filter_map(|caps| {
                let text = caps.get(1)?.as_str().trim();
                if text.is_empty() {
                    None
                } else {
                    Some(text.to_string())
                }
            })
            .collect()
    }

    pub fn block(&self, index: usize) -> Result<String, ConfigError> {
        let blocks = self.blocks();
        blocks.get(index).cloned().ok_or_else(|| {
            ConfigError::new(format!(
                "Authoring guide has {} block(s); index {index} out of range.",
                blocks.len()
            ))
        })
    }

    pub fn performance_of_superiority(&self) -> String {
        self.config
            .get("performance_of_superiority")
            .and_then(|v| v.get("statement"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    }

    pub fn toolkit(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if let Some(map) = self
            .config
            .get("creative_toolkit")
            .and_then(JsonValue::as_object)
        {
            for (k, v) in map {
                let text = v
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string());
                out.insert(k.clone(), text);
            }
        }
        out
    }

    pub fn ai_proofing_rule(&self) -> String {
        self.config
            .get("ai_proofing")
            .and_then(|v| v.get("rule"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    }

    pub fn length_range(&self) -> (usize, usize) {
        let tech = self.config.get("technical");
        let low = tech
            .and_then(|t| t.get("length_words_min"))
            .and_then(JsonValue::as_u64)
            .unwrap_or(2500) as usize;
        let high = tech
            .and_then(|t| t.get("length_words_max"))
            .and_then(JsonValue::as_u64)
            .unwrap_or(3500) as usize;
        (low, high)
    }

    pub fn length_unit(&self) -> &'static str {
        if self
            .config
            .get("technical")
            .and_then(JsonValue::as_object)
            .is_some_and(|t| t.contains_key("length_words_min"))
        {
            "words"
        } else {
            "characters"
        }
    }

    pub fn character_signature(&self) -> Vec<String> {
        self.config
            .get("persona")
            .and_then(|p| p.get("natural_signature_motifs"))
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub fn load_authoring_guide(prompt_dir: Option<&Path>) -> Result<AuthoringGuide, ConfigError> {
    let root = prompt_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_prompt_dir);
    let guide_path = root.join(GUIDE_FILENAME);
    if !guide_path.is_file() {
        return Err(ConfigError::new(format!(
            "Thiếu hướng dẫn viết gốc: {}. Đây là nguồn sự thật về giọng của Victor Kane (D-145) — không có nó thì pipeline viết sai nhân vật.",
            guide_path.display()
        )));
    }
    let guide_text = fs::read_to_string(&guide_path)
        .map_err(|e| ConfigError::new(format!("Cannot read {}: {e}", guide_path.display())))?;

    let narrator_path = root.join(NARRATOR_FILENAME);
    let config = if narrator_path.is_file() {
        let yaml_text = fs::read_to_string(&narrator_path).map_err(|e| {
            ConfigError::new(format!("Cannot read {}: {e}", narrator_path.display()))
        })?;
        let parsed: YamlValue = serde_yaml::from_str(&yaml_text).map_err(|e| {
            ConfigError::new(format!("Invalid YAML {}: {e}", narrator_path.display()))
        })?;
        let json = yaml_to_json(&parsed);
        if json.is_object() {
            json
        } else {
            JsonValue::Object(serde_json::Map::new())
        }
    } else {
        JsonValue::Object(serde_json::Map::new())
    };

    Ok(AuthoringGuide { guide_text, config })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn real_prompt_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config/prompt")
    }

    #[test]
    fn loads_four_fenced_blocks_and_narrator_yaml() {
        let guide = load_authoring_guide(Some(&real_prompt_dir())).unwrap();
        let blocks = guide.blocks();
        assert_eq!(
            blocks.len(),
            4,
            "expected 4 fenced blocks in authoring guide"
        );
        assert!(guide.block(0).unwrap().len() > 100);
        assert!(guide.block(2).unwrap().len() > 500);
        assert!(guide.block(4).is_err());
        assert!(!guide.performance_of_superiority().is_empty());
        assert!(guide.toolkit().contains_key("forensic_dwell"));
        assert!(!guide.ai_proofing_rule().is_empty());
        assert_eq!(guide.length_range(), (2500, 3500));
        assert_eq!(guide.length_unit(), "words");
        assert!(!guide.character_signature().is_empty());
    }

    #[test]
    fn missing_guide_returns_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let err = load_authoring_guide(Some(tmp.path())).unwrap_err();
        assert!(err.0.contains(GUIDE_FILENAME));
    }
}
