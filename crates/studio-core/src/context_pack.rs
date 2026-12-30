//! ContextPack — single shared context bundle across every LLM step (D-149).
//!
//! Mirrors `app/context_pack.py`.
//! Combines `guide` (full for script step, brief <= ~900 chars for others),
//! `brand_bible`, project-resolved `art_direction`, and optional `acting_rules`.

use crate::art_direction::{resolve_art_direction, ArtDirection};
use crate::authoring_guide::{default_prompt_dir, load_authoring_guide};
use crate::config_loader::{yaml_to_json, ConfigError, ImageRulesConfig};
use serde_json::Value as JsonValue;
use serde_yaml::Value as YamlValue;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const GUIDE_FILENAME: &str = "victor_kane_authoring_guide.md";
pub const NARRATOR_FILENAME: &str = "narrator_victor_kane.yaml";
pub const BRIEF_GUIDE_CHARS: usize = 900;

#[derive(Debug, Clone)]
pub struct ContextPack {
    pub guide_full: String,
    pub guide_brief: String,
    pub brand_bible: String,
    pub art_direction: ArtDirection,
    pub acting_rules: String,
    pub extras: BTreeMap<String, String>,
}

impl ContextPack {
    /// Combined system instruction for a pipeline step.
    /// Pass `include_guide = true` for the script authoring step.
    pub fn system_for(&self, step: &str, include_guide: bool) -> String {
        let mut parts: Vec<String> = Vec::new();
        if include_guide {
            if !self.guide_full.is_empty() {
                parts.push(self.guide_full.clone());
            }
        } else if !self.guide_brief.is_empty() {
            parts.push(format!(
                "--- NHÂN VẬT & GIỌNG (tóm tắt) ---\n{}",
                self.guide_brief
            ));
        }
        if !self.brand_bible.is_empty() {
            parts.push(format!(
                "--- CHANNEL CANON & LORE (cùng nhân vật; quan hệ + tác dụng vật phẩm) ---\n{}",
                self.brand_bible
            ));
        }
        if !self.art_direction.style_lock.is_empty() {
            parts.push(format!(
                "--- PHONG CÁCH HÌNH ẢNH CỦA PROJECT (bắt buộc) ---\nSTYLE LOCK: {}\nNgười mẫu: {}",
                self.art_direction.style_lock, self.art_direction.character_spec
            ));
        }
        if !self.acting_rules.is_empty() {
            parts.push(format!("--- LUẬT DIỄN XUẤT ---\n{}", self.acting_rules));
        }
        parts.push(format!(
            "--- YÊU CẦU CHUNG ---\nBước hiện tại: {step}. Trả về đúng định dạng được yêu cầu, không thêm chú thích."
        ));
        parts.join("\n\n")
    }

    /// Full image prompt rules block of the project (style lock + image rules).
    pub fn image_rules_block(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if !self.art_direction.style_lock.is_empty() {
            parts.push(&self.art_direction.style_lock);
        }
        if !self.art_direction.image_rules.is_empty() {
            parts.push(&self.art_direction.image_rules);
        }
        parts.join("\n")
    }
}

fn software_image_rules(prompt_dir: &Path) -> ImageRulesConfig {
    let path = prompt_dir.join("image_rules.yaml");
    let Ok(text) = fs::read_to_string(&path) else {
        return ImageRulesConfig::default();
    };
    let Ok(yaml) = serde_yaml::from_str::<YamlValue>(&text) else {
        return ImageRulesConfig::default();
    };
    let json = yaml_to_json(&yaml);
    ImageRulesConfig {
        image_rules: json
            .get("image_rules")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string(),
        style_lock: json
            .get("style_lock")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string(),
        character_spec: json
            .get("character_spec")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string(),
        ..Default::default()
    }
}

fn brief(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut total_chars = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            continue;
        }
        kept.push(trimmed);
        total_chars += trimmed.chars().count();
        if total_chars >= BRIEF_GUIDE_CHARS {
            break;
        }
    }
    kept.join("\n")
}

/// Build a [`ContextPack`] from resolved project fields (repository-free for layering).
pub fn build_context_pack(
    brand_bible: &str,
    strategy: Option<&JsonValue>,
    title: &str,
    prompt_dir: Option<&Path>,
    acting_rules: &str,
) -> Result<ContextPack, ConfigError> {
    let root = prompt_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_prompt_dir);
    let guide = load_authoring_guide(Some(&root))?;
    let blocks = guide.blocks();
    let defaults = software_image_rules(&root);
    let art = resolve_art_direction(strategy, &defaults);

    let mut extras = BTreeMap::new();
    extras.insert("title".to_string(), title.to_string());

    Ok(ContextPack {
        guide_full: blocks.get(2).cloned().unwrap_or_default(),
        guide_brief: brief(blocks.first().map(String::as_str).unwrap_or("")),
        brand_bible: brand_bible.trim().to_string(),
        art_direction: art,
        acting_rules: acting_rules.to_string(),
        extras,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn real_prompt_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config/prompt")
    }

    #[test]
    fn builds_context_pack_from_real_prompt_dir() {
        let strategy = json!({
            "art_direction": {"style_lock": "inked gothic noir"}
        });
        let pack = build_context_pack(
            "Victor owns an antique gallery.",
            Some(&strategy),
            "The Bell Tower",
            Some(&real_prompt_dir()),
            "human=subtle_human",
        )
        .unwrap();

        assert!(pack.guide_full.len() > 500);
        assert!(pack.guide_brief.len() >= BRIEF_GUIDE_CHARS);
        assert_eq!(pack.art_direction.style_lock, "inked gothic noir");
        assert_eq!(
            pack.extras.get("title").map(String::as_str),
            Some("The Bell Tower")
        );

        let sys_brief = pack.system_for("storyboard", false);
        assert!(sys_brief.contains("tóm tắt"));
        assert!(sys_brief.contains("Victor owns an antique gallery."));
        assert!(sys_brief.contains("STYLE LOCK: inked gothic noir"));
        assert!(sys_brief.contains("human=subtle_human"));
        assert!(sys_brief.contains("Bước hiện tại: storyboard"));

        let sys_full = pack.system_for("write_script", true);
        assert!(sys_full.contains(&pack.guide_full));
        assert!(!sys_full.contains("tóm tắt"));

        let rules_block = pack.image_rules_block();
        assert!(rules_block.starts_with("inked gothic noir\n"));
    }
}
