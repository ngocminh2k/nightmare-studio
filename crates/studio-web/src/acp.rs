//! Client types and helpers for Nightmare Studio Mode B v2 + Orchestrator ACP Workspace.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    #[default]
    TrustedStudio,
    FullAuto,
    Strict,
}

impl ApprovalPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalPolicy::TrustedStudio => "trusted_studio",
            ApprovalPolicy::FullAuto => "full_auto",
            ApprovalPolicy::Strict => "strict",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpHealth {
    pub agy_installed: bool,
    pub agy_path: String,
    pub mcp_url: String,
    pub agents_discovered: Vec<String>,
    pub active_sessions: u64,
    pub live_session_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpSession {
    pub id: String,
    pub acp_session_id: String,
    pub project_id: Option<String>,
    pub episode_id: Option<String>,
    pub role: String,
    pub title: String,
    pub model: String,
    pub approval_policy: ApprovalPolicy,
    pub status: String,
    pub live: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpEvent {
    pub seq: i64,
    pub session_id: String,
    pub turn_id: String,
    pub ts: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: HashMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBEpisodeInfo {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub status: String,
    pub production_mode: String,
    pub blocked_reason: String,
    pub has_beats: bool,
    pub has_script: bool,
    pub scene_count: u64,
    pub clips_ready: u64,
    pub output_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBCastMember {
    pub name: String,
    pub role: Option<String>,
    pub profile: Option<String>,
    pub aliases: Option<Vec<String>>,
    pub reused_from_roster: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBActing {
    pub summary: Option<String>,
    pub scenes: Option<Vec<HashMap<String, Value>>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBAsset {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub path: String,
    pub status: String,
    pub metadata: Option<HashMap<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBSpecSample {
    pub scene_number: i64,
    pub template: Option<String>,
    pub spec: Option<HashMap<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBPackage {
    pub title: Option<String>,
    pub publish_status: Option<String>,
    pub scheduled_for: Option<String>,
    pub thumbnail_a_path: Option<String>,
    pub thumbnail_b_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBPackagingReview {
    pub verdict: Option<String>,
    pub violations: Option<Vec<String>>,
    pub warnings: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBQcVerdict {
    pub verdict: Option<String>,
    pub overall: Option<f64>,
    pub failing_scenes: Option<Vec<HashMap<String, Value>>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBJob {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub progress: Option<f64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBPendingTask {
    pub id: String,
    pub role: String,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBOverview {
    pub episode: ModeBEpisodeInfo,
    pub cast: Vec<ModeBCastMember>,
    pub acting: ModeBActing,
    pub assets: Vec<ModeBAsset>,
    pub specs_count: u64,
    pub specs_sample: Vec<ModeBSpecSample>,
    pub package: Option<ModeBPackage>,
    pub packaging_review: Option<ModeBPackagingReview>,
    pub qc_verdict: Option<ModeBQcVerdict>,
    pub jobs: Vec<ModeBJob>,
    pub pending_tasks: Vec<ModeBPendingTask>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeBatch {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub production_mode: String,
    pub series_mode: String,
    pub episode_ids: Vec<String>,
    pub status: String,
    pub created_at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubagentRole {
    pub id: &'static str,
    pub label: &'static str,
}

pub const SUBAGENT_ROLES: &[SubagentRole] = &[
    SubagentRole {
        id: "narrator",
        label: "Narrator",
    },
    SubagentRole {
        id: "director",
        label: "Director",
    },
    SubagentRole {
        id: "acting-director",
        label: "Acting",
    },
    SubagentRole {
        id: "artist",
        label: "Artist",
    },
    SubagentRole {
        id: "qc",
        label: "QC",
    },
    SubagentRole {
        id: "channel-manager",
        label: "ChannelMgr",
    },
    SubagentRole {
        id: "publisher",
        label: "Publisher",
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeBStep {
    pub label: &'static str,
    pub done: bool,
    pub active: bool,
}

pub fn derive_subagent_statuses(events: &[AcpEvent]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for ev in events {
        if ev.event_type == "subagent.update" {
            let role = ev
                .payload
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase()
                .replace('_', "-");
            if !role.is_empty() {
                let status = ev
                    .payload
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("running")
                    .to_string();
                map.insert(role, status);
            }
        }
    }
    map
}

pub fn compute_mode_b_steps(overview: Option<&ModeBOverview>) -> Vec<ModeBStep> {
    const LABELS: [&str; 12] = [
        "Beats",
        "Script",
        "Storyboard",
        "Cast",
        "Acting",
        "Art Set",
        "Specs",
        "Render",
        "Audio/Mix",
        "QC",
        "Packaging",
        "Publish",
    ];
    let Some(ov) = overview else {
        return LABELS
            .iter()
            .map(|&label| ModeBStep {
                label,
                done: false,
                active: false,
            })
            .collect();
    };
    let ep = &ov.episode;
    let acting_count = ov.acting.scenes.as_ref().map_or(0, Vec::len);
    let has_video = ep.clips_ready > 0
        || ov
            .jobs
            .iter()
            .any(|j| j.kind == "video" && j.status == "completed");
    let has_assemble = !ep.output_path.is_empty()
        || ov
            .jobs
            .iter()
            .any(|j| j.kind == "assemble" && j.status == "completed");
    let has_qc = ov
        .qc_verdict
        .as_ref()
        .and_then(|v| v.verdict.as_deref())
        .is_some_and(|s| !s.is_empty());
    let has_pack = ov
        .packaging_review
        .as_ref()
        .and_then(|p| p.verdict.as_deref())
        .is_some_and(|s| !s.is_empty())
        || ov
            .package
            .as_ref()
            .and_then(|p| p.title.as_deref())
            .is_some_and(|s| !s.is_empty());
    let has_pub = ov
        .package
        .as_ref()
        .and_then(|p| p.publish_status.as_deref())
        == Some("scheduled")
        || ep.status == "published";

    let flags = [
        ep.has_beats,
        ep.has_script,
        ep.scene_count > 0,
        !ov.cast.is_empty(),
        acting_count > 0,
        !ov.assets.is_empty(),
        ov.specs_count > 0,
        has_video,
        has_assemble,
        has_qc,
        has_pack,
        has_pub,
    ];

    let mut marked_active = false;
    LABELS
        .iter()
        .zip(flags)
        .map(|(&label, done)| {
            let active = if !done && !marked_active {
                marked_active = true;
                true
            } else {
                false
            };
            ModeBStep {
                label,
                done,
                active,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_subagent_statuses_from_events() {
        let mut p1 = HashMap::new();
        p1.insert("role".to_string(), Value::String("narrator".to_string()));
        p1.insert("status".to_string(), Value::String("completed".to_string()));
        let mut p2 = HashMap::new();
        p2.insert(
            "role".to_string(),
            Value::String("acting_director".to_string()),
        );
        p2.insert("status".to_string(), Value::String("running".to_string()));

        let events = vec![
            AcpEvent {
                seq: 1,
                event_type: "subagent.update".to_string(),
                payload: p1,
                ..Default::default()
            },
            AcpEvent {
                seq: 2,
                event_type: "subagent.update".to_string(),
                payload: p2,
                ..Default::default()
            },
        ];
        let map = derive_subagent_statuses(&events);
        assert_eq!(map.get("narrator").map(String::as_str), Some("completed"));
        assert_eq!(
            map.get("acting-director").map(String::as_str),
            Some("running")
        );
    }

    #[test]
    fn computes_twelve_mode_b_steps_and_active_marker() {
        let overview = ModeBOverview {
            episode: ModeBEpisodeInfo {
                id: "ep1".to_string(),
                project_id: "p1".to_string(),
                title: "Test".to_string(),
                status: "storyboarded".to_string(),
                production_mode: "code".to_string(),
                has_beats: true,
                has_script: true,
                scene_count: 10,
                ..Default::default()
            },
            cast: vec![ModeBCastMember {
                name: "Victor Kane".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let steps = compute_mode_b_steps(Some(&overview));
        assert_eq!(steps.len(), 12);
        assert!(steps[0].done);
        assert!(steps[3].done);
        assert_eq!(steps[4].label, "Acting");
        assert!(steps[4].active);
        assert!(!steps[5].active);
    }
}
