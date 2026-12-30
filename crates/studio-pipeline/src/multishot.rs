//! Multi-shot clip packing and prompt construction for Mode A video generation.
//!
//! Default Mode A behavior groups contiguous scenes into a single multi-shot request aligned
//! to immutable VoiceStudio audio durations (`@Image1..@ImageN` on Muse Video 2.0, `Image 1..N`
//! on Google Flow), cutting provider quota calls by ~3-4x while preserving exact scene boundaries
//! through frame-accurate FFmpeg slicing.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use studio_providers::contracts::MediaProvider;

pub const MULTISHOT_MAX_SECONDS_ENV: &str = "NIGHTMARE_MULTISHOT_MAX_SECONDS";
pub const MULTISHOT_MAX_SCENES_ENV: &str = "NIGHTMARE_MULTISHOT_MAX_SCENES";
const DEFAULT_MAX_SECONDS: f64 = 24.0;
const DEFAULT_MAX_SCENES: usize = 4;

/// Effective multi-shot grouping limits resolved from env -> project strategy -> provider caps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultishotConfig {
    pub max_duration_s: f64,
    pub max_scenes: usize,
    pub max_images: usize,
    pub use_at_image_tags: bool,
}

impl MultishotConfig {
    pub fn for_provider(
        provider: &dyn MediaProvider,
        strategy_max_s: Option<f64>,
        strategy_max_scenes: Option<usize>,
    ) -> Self {
        let provider_max_s = (provider.multishot_max_duration_s().max(4)) as f64;
        let provider_max_imgs = provider.multishot_max_images().max(1);
        let is_short_flow = provider_max_s <= 10.0;
        let min_floor = if is_short_flow { 3.0 } else { 8.0 };
        let default_max = if is_short_flow {
            provider_max_s.min(10.0)
        } else {
            DEFAULT_MAX_SECONDS
        };

        let raw_max_s = std::env::var(MULTISHOT_MAX_SECONDS_ENV)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .or(strategy_max_s.filter(|v| v.is_finite() && *v > 0.0))
            .unwrap_or(default_max);
        let max_duration_s = raw_max_s.clamp(min_floor, provider_max_s);

        let raw_max_scenes = std::env::var(MULTISHOT_MAX_SCENES_ENV)
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|v| *v > 0)
            .or(strategy_max_scenes.filter(|v| *v > 0))
            .unwrap_or(DEFAULT_MAX_SCENES);
        let upper_scenes = provider_max_imgs.min(6).max(2);
        let max_scenes = raw_max_scenes.clamp(2, upper_scenes);

        Self {
            max_duration_s,
            max_scenes,
            max_images: provider_max_imgs,
            use_at_image_tags: provider.multishot_uses_at_image_tags(),
        }
    }
}

/// One pending Mode A scene eligible for multi-shot grouping.
#[derive(Debug, Clone, Serialize)]
pub struct PendingVideoScene {
    pub scene_idx: usize,
    pub scene_number: i64,
    pub image_path: PathBuf,
    pub video_path: PathBuf,
    pub visual_description: String,
    pub motion_prompt: String,
    pub audio_duration_s: f64,
    pub target_duration_s: f64,
}

/// A single scene's time slot inside one multi-shot clip.
#[derive(Debug, Clone, Serialize)]
pub struct MultishotSlot {
    pub scene_idx: usize,
    pub scene_number: i64,
    pub image_path: PathBuf,
    pub video_path: PathBuf,
    pub visual_description: String,
    pub motion_prompt: String,
    pub start_s: f64,
    pub end_s: f64,
    pub duration_s: f64,
}

/// One multi-shot (or singleton fallback) render unit.
#[derive(Debug, Clone, Serialize)]
pub struct MultishotGroup {
    pub slots: Vec<MultishotSlot>,
    pub group_clip_path: PathBuf,
    pub prompt: String,
    pub total_duration_s: f64,
    pub request_duration_s: u32,
}

fn slot_duration(scene: &PendingVideoScene) -> f64 {
    if scene.audio_duration_s.is_finite() && scene.audio_duration_s > 0.0 {
        scene.audio_duration_s
    } else {
        scene.target_duration_s.max(2.0)
    }
}

fn finalize_group(
    raw_items: Vec<(PendingVideoScene, f64)>,
    clips_dir: &Path,
    cfg: &MultishotConfig,
) -> MultishotGroup {
    let mut cursor = 0.0_f64;
    let mut slots = Vec::with_capacity(raw_items.len());
    for (item, dur) in raw_items {
        let start_s = cursor;
        let end_s = cursor + dur;
        cursor = end_s;
        slots.push(MultishotSlot {
            scene_idx: item.scene_idx,
            scene_number: item.scene_number,
            image_path: item.image_path,
            video_path: item.video_path,
            visual_description: item.visual_description,
            motion_prompt: item.motion_prompt,
            start_s,
            end_s,
            duration_s: dur,
        });
    }

    let first_num = slots.first().map(|s| s.scene_number).unwrap_or(0);
    let last_num = slots.last().map(|s| s.scene_number).unwrap_or(first_num);
    let group_clip_path = if slots.len() > 1 {
        clips_dir.join(format!("group-{first_num:03}-{last_num:03}.mp4"))
    } else {
        slots
            .first()
            .map(|s| s.video_path.clone())
            .unwrap_or_else(|| clips_dir.join(format!("scene-{first_num:03}.mp4")))
    };

    let min_dur = if !cfg.use_at_image_tags || cfg.max_duration_s <= 10.0 {
        3
    } else {
        4
    };
    let max_dur = cfg.max_duration_s.round().max(min_dur as f64) as u32;
    let request_duration_s = (cursor.ceil() as u32).clamp(min_dur, max_dur);
    let prompt = if slots.len() == 1 {
        slots[0].motion_prompt.clone()
    } else {
        build_multishot_prompt(&slots, request_duration_s, cfg.use_at_image_tags)
    };

    MultishotGroup {
        slots,
        group_clip_path,
        prompt,
        total_duration_s: cursor,
        request_duration_s,
    }
}

/// Group contiguous pending scenes into multi-shot clips bounded by `cfg.max_duration_s` and
/// `cfg.max_scenes`. Gaps around already-rendered clips never merge across skipped scenes.
pub fn pack_multishot_groups(
    pending: &[PendingVideoScene],
    clips_dir: &Path,
    cfg: &MultishotConfig,
) -> Vec<MultishotGroup> {
    if pending.is_empty() {
        return Vec::new();
    }
    let mut groups = Vec::new();
    let mut current: Vec<(PendingVideoScene, f64)> = Vec::new();
    let mut current_dur = 0.0_f64;

    for scene in pending {
        let dur = slot_duration(scene);
        let is_contiguous = current
            .last()
            .map(|(prev, _)| scene.scene_number == prev.scene_number + 1)
            .unwrap_or(true);
        let would_exceed_dur = !current.is_empty() && (current_dur + dur) > cfg.max_duration_s;
        let would_exceed_count = !current.is_empty() && current.len() >= cfg.max_scenes;

        if !current.is_empty() && (!is_contiguous || would_exceed_dur || would_exceed_count) {
            groups.push(finalize_group(std::mem::take(&mut current), clips_dir, cfg));
            current_dur = 0.0;
        }
        current.push((scene.clone(), dur));
        current_dur += dur;

        if current.len() == 1 && dur >= cfg.max_duration_s {
            groups.push(finalize_group(std::mem::take(&mut current), clips_dir, cfg));
            current_dur = 0.0;
        }
    }

    if !current.is_empty() {
        groups.push(finalize_group(current, clips_dir, cfg));
    }
    groups
}

fn compact_shot_action(slot: &MultishotSlot) -> String {
    let base = if !slot.visual_description.trim().is_empty() {
        slot.visual_description.trim()
    } else {
        slot.motion_prompt.trim()
    };
    base.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches('.')
        .chars()
        .take(260)
        .collect()
}

/// Build an action-driven multi-shot prompt anchored to exact audio timestamps and reference images.
pub fn build_multishot_prompt(
    slots: &[MultishotSlot],
    request_duration_s: u32,
    use_at_image_tags: bool,
) -> String {
    let mut lines = vec![format!(
        "Create a {request_duration_s}-second 16:9 2.5D dark comic-book horror sequence with {} distinct hard-cut shots anchored strictly to the uploaded reference images:",
        slots.len()
    )];
    for (idx, slot) in slots.iter().enumerate() {
        let img_ref = if use_at_image_tags {
            format!("@Image{}", idx + 1)
        } else {
            format!("Image {}", idx + 1)
        };
        let cut_prefix = if idx == 0 { "" } else { "[Hard cut] " };
        let desc = compact_shot_action(slot);
        lines.push(format!(
            "{cut_prefix}{:.1}-{:.1}s [Shot {}, anchored to {img_ref}]: {desc}. Show active physical motion and action-motivated camera movement (tracking, dolly, pan, or angle shift) — no passive static zoom.",
            slot.start_s,
            slot.end_s,
            idx + 1
        ));
    }
    lines.push(
        "Maintain consistent tightly inked 2.5D dark comic-book linework, painterly cel shading, high-contrast chiaroscuro lighting, and desaturated cold slate-blue horror tones across every cut. Ambient sound and foley only, strictly no speech, no voiceover, no text overlays."
            .to_string(),
    );
    lines.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_scene(num: i64, audio_s: f64) -> PendingVideoScene {
        PendingVideoScene {
            scene_idx: (num - 1).max(0) as usize,
            scene_number: num,
            image_path: PathBuf::from(format!("frames/scene-{num:03}.png")),
            video_path: PathBuf::from(format!("clips/scene-{num:03}.mp4")),
            visual_description: format!("Scene {num} character sprints past a swinging steel door"),
            motion_prompt: format!("0-4s: Scene {num} handheld tracking shot follows movement."),
            audio_duration_s: audio_s,
            target_duration_s: audio_s,
        }
    }

    #[test]
    fn packs_contiguous_scenes_and_splits_on_gaps_duration_and_count() {
        let cfg = MultishotConfig {
            max_duration_s: 24.0,
            max_scenes: 4,
            max_images: 10,
            use_at_image_tags: true,
        };
        let pending = vec![
            mk_scene(1, 5.0),
            mk_scene(2, 6.0),
            mk_scene(3, 7.0),
            mk_scene(4, 5.5),
            mk_scene(5, 8.0),
            mk_scene(8, 6.0),
            mk_scene(9, 12.0),
            mk_scene(10, 14.0),
        ];
        let groups = pack_multishot_groups(&pending, Path::new("clips"), &cfg);
        assert_eq!(groups.len(), 4);
        assert_eq!(
            groups[0]
                .slots
                .iter()
                .map(|s| s.scene_number)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            groups[0].group_clip_path,
            PathBuf::from("clips/group-001-004.mp4")
        );
        assert_eq!(groups[0].request_duration_s, 24);
        assert!(groups[0].prompt.contains("@Image1"));
        assert!(groups[0].prompt.contains("@Image4"));
        assert!(groups[0].prompt.contains("[Hard cut]"));
        assert!(groups[0].prompt.to_lowercase().contains("no speech"));
        assert!(groups[0]
            .prompt
            .to_lowercase()
            .contains("no passive static zoom"));

        // Gap between scene 5 and 8 splits cleanly.
        assert_eq!(groups[1].slots.len(), 1);
        assert_eq!(
            groups[1].group_clip_path,
            PathBuf::from("clips/scene-005.mp4")
        );

        // Scenes 8+9 (18s) fit; scene 10 (14s) starts a new group.
        assert_eq!(
            groups[2]
                .slots
                .iter()
                .map(|s| s.scene_number)
                .collect::<Vec<_>>(),
            vec![8, 9]
        );
        assert_eq!(groups[2].request_duration_s, 18);
        assert_eq!(
            groups[3]
                .slots
                .iter()
                .map(|s| s.scene_number)
                .collect::<Vec<_>>(),
            vec![10]
        );
    }

    #[test]
    fn flow_cap_uses_10s_and_plain_image_tags() {
        let cfg = MultishotConfig {
            max_duration_s: 10.0,
            max_scenes: 4,
            max_images: 4,
            use_at_image_tags: false,
        };
        let pending = vec![mk_scene(1, 3.2), mk_scene(2, 3.4), mk_scene(3, 3.1)];
        let groups = pack_multishot_groups(&pending, Path::new("clips"), &cfg);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].request_duration_s, 10);
        assert!(groups[0].prompt.contains("Image 1"));
        assert!(groups[0].prompt.contains("Image 3"));
        assert!(!groups[0].prompt.contains("@Image1"));
        assert!(groups[0].prompt.contains("0.0-3.2s"));
        assert!(groups[0].prompt.contains("3.2-6.6s"));
        assert!(groups[0].prompt.contains("6.6-9.7s"));
    }
}
