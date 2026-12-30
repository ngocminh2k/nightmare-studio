use serde::{Deserialize, Serialize};

pub const MODE_A_CREATE_ENDPOINT: &str = "episodes/mode-a";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeAStartedEpisode {
    pub id: String,
    pub title: String,
    pub status: String,
    pub production_mode: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeAManualWorkspace {
    pub episode: ModeAStartedEpisode,
    pub tasks: Vec<ModeAManualTask>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeAManualTask {
    pub id: String,
    pub scene_number: i64,
    #[serde(alias = "shot_id")]
    pub shot: String,
    #[serde(alias = "fallback_reason")]
    pub reason: String,
    pub status: String,
    #[serde(alias = "image_prompt_snapshot")]
    pub image_prompt: String,
    #[serde(alias = "video_prompt_snapshot")]
    pub video_prompt: String,
    #[serde(alias = "expected_references")]
    pub references: Vec<ModeAReference>,
    pub artifacts: Vec<ModeAArtifact>,
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeAReference {
    #[serde(alias = "id")]
    pub artifact_id: String,
    pub role: String,
    #[serde(alias = "filename")]
    pub label: String,
    #[serde(alias = "preview")]
    pub preview_url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeAArtifact {
    pub id: String,
    pub role: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub preview_url: String,
}

pub fn validate_create(title: &str, source_text: &str) -> &'static str {
    if title.trim().is_empty() {
        return "Cần nhập tiêu đề tập.";
    }
    if source_text.trim().is_empty() {
        return "Cần dán nội dung truyện để tạo tập Mode A.";
    }
    ""
}

pub fn copy_brief(task: &ModeAManualTask) -> String {
    let refs = task
        .references
        .iter()
        .map(|item| format!("- {}: {} ({})", item.role, item.label, item.preview_url))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Scene {}\n\nIMAGE PROMPT:\n{}\n\nVIDEO PROMPT:\n{}\n\nREFERENCES:\n{}",
        task.scene_number, task.image_prompt, task.video_prompt, refs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_required_creation_input() {
        assert!(!validate_create("", "story").is_empty());
        assert!(!validate_create("title", "").is_empty());
        assert!(validate_create("title", "story").is_empty());
    }

    #[test]
    fn builds_copyable_brief_with_reference_mapping() {
        let task = ModeAManualTask {
            scene_number: 7,
            image_prompt: "A dark station".to_string(),
            video_prompt: "Slow push in".to_string(),
            references: vec![ModeAReference {
                role: "background".to_string(),
                label: "station.png".to_string(),
                preview_url: "/media/station.png".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let brief = copy_brief(&task);
        assert!(brief.contains("IMAGE PROMPT:"));
        assert!(brief.contains("VIDEO PROMPT:"));
        assert!(brief.contains("background: station.png"));
    }
}

// ── Storyboard view (docs/product/STORYBOARD_VIEW_SPEC.md) ─────────────────

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoryboardManualTask {
    pub task_id: String,
    pub status: String,
    pub missing: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoryboardScene {
    pub scene_number: i64,
    pub shot: String,
    pub narration: String,
    pub duration_seconds: Option<f64>,
    pub image_url: Option<String>,
    pub image_missing: bool,
    pub image_prompt: String,
    pub video_url: Option<String>,
    pub video_missing: bool,
    pub video_prompt: String,
    pub manual_task: Option<StoryboardManualTask>,
    pub needs_manual: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoryboardView {
    pub episode_id: String,
    pub title: String,
    pub total_scenes: u64,
    pub complete_scenes: u64,
    pub missing_image_count: u64,
    pub missing_video_count: u64,
    pub scenes: Vec<StoryboardScene>,
}
