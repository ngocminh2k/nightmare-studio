//! Declarative pipeline branch toggles (`PipelineBranch`).
//!
//! Every capability calls one single hub (`StudioCapabilities`); differences between Mode A
//! (`flow` / `muse2api`), Mode B (`code` / HyperFrames), and Mode C (`gemini` / HyperFrames)
//! are expressed strictly as boolean switches here.

use serde::{Deserialize, Serialize};

pub const VIDEO_SHOT_MODE_ENV: &str = "NIGHTMARE_VIDEO_SHOT_MODE";

/// Mode A video generation shot grouping mode (`MultiShot` is default; `OneShot` is optional).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoShotMode {
    #[default]
    MultiShot,
    OneShot,
}

impl VideoShotMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "oneshot" | "one_shot" | "one-shot" | "single" | "single_shot" => Self::OneShot,
            _ => Self::MultiShot,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_explicit().unwrap_or_default()
    }

    pub fn from_env_explicit() -> Option<Self> {
        let raw = std::env::var(VIDEO_SHOT_MODE_ENV).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(Self::parse(trimmed))
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::MultiShot => "multishot",
            Self::OneShot => "oneshot",
        }
    }
}

/// Canonical production branch enum parsed from `episode.production_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductionBranch {
    ModeA,
    ModeB,
    ModeC,
}

impl ProductionBranch {
    pub fn parse(production_mode: &str) -> Self {
        match production_mode.trim().to_ascii_lowercase().as_str() {
            "code" => Self::ModeB,
            "gemini" => Self::ModeC,
            _ => Self::ModeA,
        }
    }

    pub fn as_mode_str(self) -> &'static str {
        match self {
            Self::ModeA => "flow",
            Self::ModeB => "code",
            Self::ModeC => "gemini",
        }
    }
}

/// Feature switches driving one pipeline execution branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineBranch {
    pub branch: ProductionBranch,
    /// Step ① uses structured beat extraction -> full script (Mode C).
    pub use_structured_beats_rewrite: bool,
    /// Emit `"No person in frame."` ONLY on Mode B/C empty background plates.
    pub use_empty_background_plates: bool,
    /// Attach single-frame character reference image on Mode A scenes.
    pub attach_character_reference: bool,
    /// Build RGBA layered Mode C art-set (backgrounds + characters + specs).
    pub use_mode_c_art_set: bool,
    /// Render clips through HyperFrames templates instead of AI I2V.
    pub use_hyperframes_video: bool,
    /// Multi-shot grouping vs optional single-shot video generation (Mode A).
    pub video_shot_mode: VideoShotMode,
    /// Immutable ground-truth audio policy (ON across every branch).
    pub preserve_immutable_audio: bool,
    /// Stage-by-stage input/output quality audit (ON across every branch).
    pub run_stage_io_audit: bool,
}

impl PipelineBranch {
    /// Resolve declarative branch toggles for a raw `production_mode` string.
    pub fn for_mode(production_mode: &str) -> Self {
        let branch = ProductionBranch::parse(production_mode);
        match branch {
            ProductionBranch::ModeA => Self {
                branch,
                use_structured_beats_rewrite: false,
                use_empty_background_plates: false,
                attach_character_reference: true,
                use_mode_c_art_set: false,
                use_hyperframes_video: false,
                video_shot_mode: VideoShotMode::from_env(),
                preserve_immutable_audio: true,
                run_stage_io_audit: true,
            },
            ProductionBranch::ModeB => Self {
                branch,
                use_structured_beats_rewrite: false,
                use_empty_background_plates: true,
                attach_character_reference: false,
                use_mode_c_art_set: false,
                use_hyperframes_video: true,
                video_shot_mode: VideoShotMode::OneShot,
                preserve_immutable_audio: true,
                run_stage_io_audit: true,
            },
            ProductionBranch::ModeC => Self {
                branch,
                use_structured_beats_rewrite: true,
                use_empty_background_plates: true,
                attach_character_reference: false,
                use_mode_c_art_set: true,
                use_hyperframes_video: true,
                video_shot_mode: VideoShotMode::OneShot,
                preserve_immutable_audio: true,
                run_stage_io_audit: true,
            },
        }
    }

    pub fn with_video_shot_mode(self, mode: VideoShotMode) -> Self {
        Self {
            video_shot_mode: mode,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_toggles_keep_empty_plates_exclusive_to_mode_b_and_c_and_audio_immutable() {
        let a = PipelineBranch::for_mode("flow");
        assert_eq!(a.branch, ProductionBranch::ModeA);
        assert!(!a.use_empty_background_plates);
        assert!(a.attach_character_reference);
        assert!(!a.use_hyperframes_video);
        assert_eq!(a.video_shot_mode, VideoShotMode::from_env());
        assert_eq!(
            a.with_video_shot_mode(VideoShotMode::OneShot)
                .video_shot_mode,
            VideoShotMode::OneShot
        );
        assert_eq!(VideoShotMode::parse("oneshot"), VideoShotMode::OneShot);
        assert_eq!(VideoShotMode::parse("one-shot"), VideoShotMode::OneShot);
        assert_eq!(VideoShotMode::parse("multishot"), VideoShotMode::MultiShot);
        assert_eq!(VideoShotMode::default(), VideoShotMode::MultiShot);
        assert!(a.preserve_immutable_audio);
        assert!(a.run_stage_io_audit);

        let b = PipelineBranch::for_mode("code");
        assert_eq!(b.branch, ProductionBranch::ModeB);
        assert!(b.use_empty_background_plates);
        assert!(b.use_hyperframes_video);
        assert_eq!(b.video_shot_mode, VideoShotMode::OneShot);
        assert!(b.preserve_immutable_audio);

        let c = PipelineBranch::for_mode("gemini");
        assert_eq!(c.branch, ProductionBranch::ModeC);
        assert!(c.use_structured_beats_rewrite);
        assert!(c.use_empty_background_plates);
        assert!(c.use_mode_c_art_set);
        assert!(c.use_hyperframes_video);
        assert_eq!(c.video_shot_mode, VideoShotMode::OneShot);
        assert!(c.preserve_immutable_audio);
    }
}
