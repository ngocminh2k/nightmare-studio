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

/// Task created by `POST .../mode-a-manual/scenes/{n}`; server returns `id`, some shapes use `task_id`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManualTaskAck {
    #[serde(alias = "task_id")]
    pub id: String,
}

/// Role + accept filter for the media a human helper uploads for a scene.
pub fn manual_role(video_missing: bool) -> (&'static str, &'static str) {
    if video_missing {
        ("output_video", "video/*")
    } else {
        ("output_image", "image/*")
    }
}

/// Copyable brief shown to the human helper for one scene.
pub fn scene_brief(image_prompt: &str, video_prompt: &str) -> String {
    format!(
        "IMAGE PROMPT:\n{}\n\nVIDEO PROMPT:\n{}",
        image_prompt.trim(),
        video_prompt.trim()
    )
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
    fn manual_task_ack_accepts_id_or_task_id_and_role_matches_missing_media() {
        let a: ManualTaskAck = serde_json::from_str(r#"{"id":"t1"}"#).unwrap();
        let b: ManualTaskAck = serde_json::from_str(r#"{"task_id":"t2"}"#).unwrap();
        assert_eq!(a.id, "t1");
        assert_eq!(b.id, "t2");
        assert_eq!(manual_role(true), ("output_video", "video/*"));
        assert_eq!(manual_role(false), ("output_image", "image/*"));
        let brief = scene_brief(" A dark station ", " Slow push in ");
        assert!(brief.contains("IMAGE PROMPT:\nA dark station"));
        assert!(brief.contains("VIDEO PROMPT:\nSlow push in"));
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

// ── Storyboard view (docs/product/STORYBOARD_VIEW_SPEC.md + MODE_BC_PARITY_AND_CONCURRENCY_SPEC.md) ─────────────────

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoryboardArtAsset {
    pub kind: String,
    pub label: String,
    pub filename: String,
    pub image_url: String,
}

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
    pub character_image_url: Option<String>,
    pub image_prompt: String,
    pub video_url: Option<String>,
    pub video_missing: bool,
    pub video_prompt: String,
    pub audio_url: Option<String>,
    pub audio_missing: bool,
    pub template: String,
    pub environment: String,
    pub subject: String,
    pub manual_task: Option<StoryboardManualTask>,
    pub needs_manual: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoryboardView {
    pub episode_id: String,
    pub title: String,
    pub production_mode: String,
    pub total_scenes: u64,
    pub complete_scenes: u64,
    pub missing_image_count: u64,
    pub missing_video_count: u64,
    pub missing_audio_count: u64,
    pub master_audio_url: Option<String>,
    pub master_video_url: Option<String>,
    pub art_assets: Vec<StoryboardArtAsset>,
    pub scenes: Vec<StoryboardScene>,
}
