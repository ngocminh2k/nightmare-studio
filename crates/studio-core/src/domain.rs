//! Episode status state machine, review gates, production modes, and UTC timestamp helper.
//! Mirrors `app/domain.py` and `PRODUCTION_MODES` from `app/repository.py`.

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

pub const PRODUCTION_MODES: [&str; 3] = ["flow", "code", "gemini"];
pub const MAX_CLIP_DURATION_SECONDS: f64 = 10.0;

pub fn utc_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// UTC timestamp matching Python `datetime.now(timezone.utc).isoformat(timespec="seconds")`,
/// i.e. `2026-12-24T18:00:00+00:00`.
pub fn utc_now_py_iso() -> String {
    let s = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    if let Some(stripped) = s.strip_suffix('Z') {
        format!("{stripped}+00:00")
    } else {
        s
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpisodeStatus {
    Discovered,
    Selected,
    Rewritten,
    AwaitingScriptReview,
    ScriptApproved,
    Storyboarded,
    AwaitingAssetReview,
    AssetsApproved,
    AssetsReady,
    AudioReady,
    VideoReady,
    AwaitingFinalReview,
    FinalApproved,
    Published,
    Failed,
}

impl EpisodeStatus {
    pub const ALL: [EpisodeStatus; 15] = [
        Self::Discovered,
        Self::Selected,
        Self::Rewritten,
        Self::AwaitingScriptReview,
        Self::ScriptApproved,
        Self::Storyboarded,
        Self::AwaitingAssetReview,
        Self::AssetsApproved,
        Self::AssetsReady,
        Self::AudioReady,
        Self::VideoReady,
        Self::AwaitingFinalReview,
        Self::FinalApproved,
        Self::Published,
        Self::Failed,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Selected => "selected",
            Self::Rewritten => "rewritten",
            Self::AwaitingScriptReview => "awaiting_script_review",
            Self::ScriptApproved => "script_approved",
            Self::Storyboarded => "storyboarded",
            Self::AwaitingAssetReview => "awaiting_asset_review",
            Self::AssetsApproved => "assets_approved",
            Self::AssetsReady => "assets_ready",
            Self::AudioReady => "audio_ready",
            Self::VideoReady => "video_ready",
            Self::AwaitingFinalReview => "awaiting_final_review",
            Self::FinalApproved => "final_approved",
            Self::Published => "published",
            Self::Failed => "failed",
        }
    }

    pub fn label(&self) -> String {
        self.as_str()
            .split('_')
            .map(|part| {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn allowed_targets(&self) -> &'static [EpisodeStatus] {
        use EpisodeStatus::*;
        match self {
            Discovered => &[Failed, Rewritten, Selected],
            Selected => &[Failed, Rewritten],
            Rewritten => &[AwaitingScriptReview, Failed],
            AwaitingScriptReview => &[Failed, Rewritten, ScriptApproved],
            ScriptApproved => &[Failed, Storyboarded],
            Storyboarded => &[AwaitingAssetReview, Failed],
            AwaitingAssetReview => &[AssetsApproved, Failed, Storyboarded],
            AssetsApproved => &[AssetsReady, AudioReady, Failed],
            AssetsReady => &[AudioReady, Failed, VideoReady],
            AudioReady => &[AssetsApproved, AssetsReady, Failed, VideoReady],
            VideoReady => &[AssetsReady, AwaitingFinalReview, Failed],
            AwaitingFinalReview => &[AssetsReady, Failed, FinalApproved],
            FinalApproved => &[Failed, Published],
            Published => &[],
            Failed => &[Rewritten, Selected, Storyboarded],
        }
    }
}

impl fmt::Display for EpisodeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EpisodeStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "discovered" => Ok(Self::Discovered),
            "selected" => Ok(Self::Selected),
            "rewritten" => Ok(Self::Rewritten),
            "awaiting_script_review" => Ok(Self::AwaitingScriptReview),
            "script_approved" => Ok(Self::ScriptApproved),
            "storyboarded" => Ok(Self::Storyboarded),
            "awaiting_asset_review" => Ok(Self::AwaitingAssetReview),
            "assets_approved" => Ok(Self::AssetsApproved),
            "assets_ready" => Ok(Self::AssetsReady),
            "audio_ready" => Ok(Self::AudioReady),
            "video_ready" => Ok(Self::VideoReady),
            "awaiting_final_review" => Ok(Self::AwaitingFinalReview),
            "final_approved" => Ok(Self::FinalApproved),
            "published" => Ok(Self::Published),
            "failed" => Ok(Self::Failed),
            other => Err(format!("Unknown episode status: {other}")),
        }
    }
}

pub fn is_valid_production_mode(mode: &str) -> bool {
    PRODUCTION_MODES.contains(&mode)
}

pub fn can_transition(current: &str, target: &str) -> bool {
    let Ok(curr) = EpisodeStatus::from_str(current) else {
        return false;
    };
    let Ok(tgt) = EpisodeStatus::from_str(target) else {
        return false;
    };
    curr.allowed_targets().contains(&tgt)
}

pub fn transitions(current: &str) -> Result<Vec<String>, String> {
    let curr = EpisodeStatus::from_str(current)?;
    Ok(curr
        .allowed_targets()
        .iter()
        .map(|s| s.as_str().to_string())
        .collect())
}

pub fn review_gate_status(gate: &str) -> Option<EpisodeStatus> {
    match gate {
        "script" => Some(EpisodeStatus::AwaitingScriptReview),
        "assets" => Some(EpisodeStatus::AwaitingAssetReview),
        "final" => Some(EpisodeStatus::AwaitingFinalReview),
        _ => None,
    }
}

pub fn next_review_status(gate: &str) -> Result<EpisodeStatus, String> {
    review_gate_status(gate).ok_or_else(|| format!("Unknown review gate: {gate}"))
}

pub fn approved_status(gate: &str) -> Result<EpisodeStatus, String> {
    match gate {
        "script" => Ok(EpisodeStatus::ScriptApproved),
        "assets" => Ok(EpisodeStatus::AssetsApproved),
        "final" => Ok(EpisodeStatus::FinalApproved),
        other => Err(format!("Unknown review gate: {other}")),
    }
}

pub fn rejected_status(gate: &str) -> Result<EpisodeStatus, String> {
    match gate {
        "script" => Ok(EpisodeStatus::Rewritten),
        "assets" => Ok(EpisodeStatus::Storyboarded),
        "final" => Ok(EpisodeStatus::AssetsReady),
        other => Err(format!("Unknown review gate: {other}")),
    }
}

pub fn status_label(status: &str) -> Result<String, String> {
    Ok(EpisodeStatus::from_str(status)?.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions_are_sorted_and_match_python() {
        assert!(can_transition("discovered", "selected"));
        assert!(can_transition("discovered", "rewritten"));
        assert!(!can_transition("discovered", "published"));
        assert_eq!(transitions("published").unwrap(), Vec::<String>::new());
        assert_eq!(
            transitions("awaiting_final_review").unwrap(),
            vec!["assets_ready", "failed", "final_approved"]
        );
        assert_eq!(
            approved_status("script").unwrap(),
            EpisodeStatus::ScriptApproved
        );
        assert_eq!(
            rejected_status("final").unwrap(),
            EpisodeStatus::AssetsReady
        );
        assert_eq!(review_gate_status("operator_feedback"), None);
        assert_eq!(
            status_label("awaiting_script_review").unwrap(),
            "Awaiting Script Review"
        );
    }

    #[test]
    fn utc_now_py_iso_has_plus_00_00() {
        let s = utc_now_py_iso();
        assert!(s.ends_with("+00:00"), "got {s}");
    }
}
