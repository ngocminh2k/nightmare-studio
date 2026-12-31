use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Accepts booleans, 0/1 integers, or null as `bool`.
fn deserialize_bool_or_int<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(Value::Bool(b)) => b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.as_str(), "1" | "true" | "TRUE" | "yes"),
        _ => false,
    })
}

fn default_true() -> bool {
    true
}

fn default_mode_b_templates() -> u64 {
    16
}

fn default_action_templates() -> u64 {
    9
}

fn default_agent_roles() -> u64 {
    8
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unavailable {
    pub state: String,
    pub detail: Option<String>,
    pub items: Option<Vec<Value>>,
    pub next_step: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metrics30d {
    pub state: String,
    pub detail: Option<String>,
    pub items: Option<Vec<Value>>,
    pub next_step: Option<String>,
    pub published_count: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleBlock {
    pub state: String,
    pub detail: Option<String>,
    pub items: Option<Vec<Value>>,
    pub next_step: Option<String>,
    pub publish_hour_vn: Option<u32>,
    pub production_cron_local: Option<String>,
    pub production_schedules: Option<ProductionSchedules>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scene {
    pub number: i64,
    pub narration: Option<String>,
    pub shot: Option<String>,
    pub prompt: Option<String>,
    pub motion_prompt: Option<String>,
    pub target_duration_seconds: Option<f64>,
    pub asset_path: Option<String>,
    pub video_path: Option<String>,
    pub asset_status: Option<String>,
    pub video_status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Episode {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub source_url: Option<String>,
    pub source_text: Option<String>,
    pub status: String,
    pub script_draft: Option<String>,
    pub script_final: Option<String>,
    pub storyboard: Option<Vec<Scene>>,
    pub output_path: Option<String>,
    pub cost_total: Option<f64>,
    pub updated_at: Option<String>,
    pub created_at: Option<String>,
    pub production_mode: Option<String>,
    pub blocked_reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub episode_id: Option<String>,
    pub episode_title: Option<String>,
    pub episode_status: Option<String>,
    pub kind: String,
    pub status: String,
    pub progress: Option<f64>,
    pub error: Option<String>,
    pub created_at: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub claimed_by: Option<String>,
    pub resource: Option<String>,
    pub attempts: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobEvent {
    pub seq: Option<i64>,
    pub id: String,
    pub job_id: String,
    pub level: String,
    pub message: String,
    pub created_at: String,
    pub episode_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderState {
    pub configured: Option<bool>,
    pub mode: Option<String>,
    pub warning: Option<String>,
    pub voice: Option<String>,
    pub model: Option<String>,
    pub language: Option<String>,
    pub speed: Option<f64>,
    pub num_step: Option<u32>,
    pub guidance_scale: Option<f64>,
}

pub type Providers = HashMap<String, ProviderState>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YoutubeLinkMeta {
    pub youtube_video_id: Option<String>,
    pub watch_url: Option<String>,
    pub studio_url: Option<String>,
    pub privacy: Option<String>,
    pub publish_at: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeBrief {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub status: String,
    pub updated_at: String,
    pub source_url: String,
    pub scene_count: u64,
    pub cost_total: f64,
    pub open_jobs: u64,
    pub latest_job: Option<Job>,
    pub blocked_reason: String,
    pub production_mode: Option<String>,
    pub thumbnail_url: Option<String>,
    pub master_video_url: Option<String>,
    pub duration_seconds: Option<f64>,
    pub size_mb: Option<f64>,
    pub youtube: Option<YoutubeLinkMeta>,
    pub qc_overall: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlCounts {
    pub projects: u64,
    pub episodes: u64,
    pub published: u64,
    pub rendered_masters: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StudioAssets {
    #[serde(default = "default_mode_b_templates")]
    pub templates_total: u64,
    #[serde(default = "default_action_templates")]
    pub action_templates: u64,
    pub bgm_tracks: u64,
    pub mode_b_gpu: bool,
    #[serde(default = "default_agent_roles")]
    pub agent_roles: u64,
}

impl Default for StudioAssets {
    fn default() -> Self {
        Self {
            templates_total: default_mode_b_templates(),
            action_templates: default_action_templates(),
            bgm_tracks: 0,
            mode_b_gpu: false,
            agent_roles: default_agent_roles(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlPayload {
    pub generated_at: String,
    pub episodes: Vec<EpisodeBrief>,
    pub queue: HashMap<String, u64>,
    pub active_jobs: Vec<Job>,
    pub blocked: Vec<EpisodeBrief>,
    pub providers: Providers,
    pub counts: ControlCounts,
    pub studio_assets: Option<StudioAssets>,
    pub credit: Option<Unavailable>,
    pub metrics_30d: Option<Metrics30d>,
    pub schedule: Option<ScheduleBlock>,
    pub production_schedules: Option<ProductionSchedules>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Review {
    pub id: String,
    pub gate: String,
    pub decision: String,
    pub note: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Decision {
    pub id: String,
    pub decision_type: String,
    pub rationale: String,
    pub evidence: HashMap<String, Value>,
    pub evidence_strength: String,
    pub episode_id: Option<String>,
    pub project_id: Option<String>,
    pub created_at: String,
    pub scope: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QcVerdict {
    pub id: Option<String>,
    pub episode_id: Option<String>,
    pub overall: Option<f64>,
    pub verdict: Option<String>,
    pub scores: Option<HashMap<String, Value>>,
    pub failing_scenes: Option<Vec<HashMap<String, Value>>>,
    pub evidence: Option<Vec<Value>>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub state: Option<String>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeMediaSummary {
    pub master_video_url: Option<String>,
    pub master_audio_url: Option<String>,
    pub thumbnail_url: Option<String>,
    pub backup_thumbnail_url: Option<String>,
    pub qc_frames: Vec<String>,
    pub youtube: Option<YoutubeLinkMeta>,
    pub scene_count: Option<u64>,
    pub duration_seconds: Option<f64>,
    pub size_mb: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActingDirection {
    pub summary: String,
    pub scene_count: u64,
    pub rig_counts: HashMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PackagingViolation {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PackagingReview {
    pub verdict: String,
    pub score: f64,
    pub critique_notes: String,
    pub violations: Option<Vec<PackagingViolation>>,
    pub warnings: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckpointDiagnosis {
    pub health: Option<String>,
    pub recommended_action: Option<String>,
    pub learning_summary: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewCheckpoint {
    pub id: String,
    pub video_id: String,
    pub checkpoint_hours: f64,
    pub metrics: HashMap<String, Value>,
    pub diagnosis: CheckpointDiagnosis,
    pub captured_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewAgentTask {
    pub id: String,
    pub role: String,
    pub kind: String,
    pub status: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivityEntry {
    pub id: String,
    pub level: String,
    pub message: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedbackMeta {
    pub endpoint: String,
    pub method: String,
    pub available: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentReplies {
    pub state: String,
    pub detail: Option<String>,
    pub count: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewPayload {
    pub generated_at: String,
    pub episode: Episode,
    pub media: Option<EpisodeMediaSummary>,
    pub acting_direction: Option<ActingDirection>,
    pub packaging_review: Option<PackagingReview>,
    pub checkpoints: Option<Vec<ReviewCheckpoint>>,
    pub agent_tasks: Option<Vec<ReviewAgentTask>>,
    pub verdict: Option<QcVerdict>,
    pub decisions: Vec<Decision>,
    pub reviews: Vec<Review>,
    pub jobs: Vec<Job>,
    pub activity: Vec<ActivityEntry>,
    pub feedback: Option<FeedbackMeta>,
    pub agent_replies: Option<AgentReplies>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub description: String,
    pub episode_count: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BibleProject {
    pub id: String,
    pub name: String,
    pub description: String,
    pub brand_bible: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BibleRoster {
    pub total: u64,
    pub protagonists: u64,
    pub antagonists: u64,
    pub supporting: u64,
    pub target_total: u64,
    pub meets_target: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Character {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub profile: Option<String>,
    pub role: Option<String>,
    pub relationships: Option<HashMap<String, String>>,
    pub relationships_json: Option<String>,
    #[serde(deserialize_with = "deserialize_bool_or_int")]
    pub is_protagonist: bool,
    #[serde(deserialize_with = "deserialize_bool_or_int")]
    pub is_primary_antagonist: bool,
    pub appearance: Option<String>,
    pub personality: Option<String>,
    pub voice_profile: Option<String>,
    pub reference_asset_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelationshipEdge {
    pub source: String,
    pub target: String,
    pub relation: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DigestEntry {
    pub id: String,
    pub character_id: String,
    pub episode_id: String,
    pub status: String,
    pub event: Option<String>,
    pub cause: Option<String>,
    pub met: Option<String>,
    pub why: Option<String>,
    pub outcome: Option<String>,
    #[serde(rename = "where")]
    pub where_place: Option<String>,
    pub where_text: Option<String>,
    pub source_scene_numbers: Option<Vec<i64>>,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BibleDigest {
    pub current: Vec<DigestEntry>,
    pub superseded_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvironmentAsset {
    pub name: String,
    pub file: String,
    pub episode_id: String,
    pub episode_title: String,
    pub image_url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BibleEnvironments {
    pub state: String,
    pub detail: Option<String>,
    pub locations: Option<Vec<EnvironmentAsset>>,
    pub props: Option<Vec<EnvironmentAsset>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeAFlowDirection {
    pub summary: String,
    pub video_model: String,
    pub image_model: String,
    pub resolution: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeBCodeDirection {
    pub summary: String,
    pub rig_modes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NarratorVoiceDirection {
    pub preset: String,
    pub speed: f64,
    pub perspective: String,
    pub stages: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BibleArtDirection {
    pub state: String,
    pub detail: Option<String>,
    pub mode_a_flow: Option<ModeAFlowDirection>,
    pub mode_b_code: Option<ModeBCodeDirection>,
    pub thumbnail_style: Option<HashMap<String, Value>>,
    pub narrator_voice: Option<NarratorVoiceDirection>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BiblePayload {
    pub generated_at: String,
    pub project: BibleProject,
    pub roster: BibleRoster,
    pub characters: Vec<Character>,
    pub relationships: Option<Vec<RelationshipEdge>>,
    pub digest: BibleDigest,
    pub environments: Option<BibleEnvironments>,
    pub art_direction: Option<BibleArtDirection>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTask {
    pub id: String,
    pub role: String,
    pub kind: String,
    pub status: String,
    pub episode_id: Option<String>,
    pub project_id: Option<String>,
    pub created_at: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTasksPayload {
    pub roles: Vec<String>,
    pub pending: Vec<AgentTask>,
    pub pending_total: u64,
    pub by_role: HashMap<String, u64>,
    pub detail: String,
}

/// One LLM call recorded by Mode C (`llm_call_traces`).
/// Payload columns are JSON **strings** as returned by the API.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmCallTrace {
    pub id: String,
    pub episode_id: String,
    pub project_id: String,
    pub step: String,
    pub provider: String,
    pub model: String,
    pub modality: String,
    pub request_json: String,
    pub response_json: String,
    pub parsed_json: String,
    pub error: String,
    pub duration_ms: f64,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YouTubePackageMeta {
    pub title_a: Option<String>,
    pub title_b: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub schedule_utc: Option<String>,
    pub schedule_vn: Option<String>,
    pub thumb_a_hook_lines: Option<Vec<String>>,
    pub thumb_b_hook_lines: Option<Vec<String>>,
    pub seo_evidence_generated_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleActiveTask {
    pub state: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub youtube_video_id: Option<String>,
    pub studio_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleItem {
    pub id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub status: String,
    pub updated_at: String,
    pub youtube_video_id: Option<String>,
    pub watch_url: Option<String>,
    pub studio_url: Option<String>,
    pub privacy: Option<String>,
    pub publish_at: Option<String>,
    pub thumbnail_url: Option<String>,
    pub backup_thumbnail_url: Option<String>,
    pub master_video_url: Option<String>,
    pub subtitles_url: Option<String>,
    pub duration_seconds: Option<f64>,
    pub size_mb: Option<f64>,
    pub youtube_package: Option<YouTubePackageMeta>,
    pub active_task: Option<ScheduleActiveTask>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleCadence {
    pub enabled: Option<bool>,
    pub cadence: Option<String>,
    pub publish_hour_vn: Option<u32>,
    pub timezone: Option<String>,
    pub production_cron_local: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeoEvidence {
    pub available: bool,
    pub generated_at: Option<String>,
    pub videos_analyzed: u64,
    pub top_tags_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleListBlock {
    pub state: String,
    pub detail: Option<String>,
    pub next_step: Option<String>,
    pub items: Vec<ScheduleItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SchedulePlannedBlock {
    pub state: String,
    pub detail: Option<String>,
    pub next_step: Option<String>,
    pub cadence: Option<HashMap<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationGate {
    pub code: Option<String>,
    pub detail: Option<String>,
    pub retry_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationLastRun {
    pub status: Option<String>,
    pub trigger: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub episode_id: Option<String>,
    pub episode_title: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationProgress {
    pub completed_jobs: Option<u64>,
    pub total_steps: Option<u64>,
    pub current_step: Option<String>,
    pub percent: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationStageStep {
    pub step: String,
    pub label: Option<String>,
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationCurrentEpisode {
    pub id: String,
    pub title: String,
    pub status: String,
    pub status_label: Option<String>,
    pub blocked_reason: Option<String>,
    pub progress: Option<AutomationProgress>,
    pub stage_timeline: Vec<AutomationStageStep>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationStalledEpisode {
    pub id: String,
    pub title: String,
    pub status: String,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationMode {
    pub mode: String,
    pub label: Option<String>,
    #[serde(default, deserialize_with = "deserialize_bool_or_int")]
    pub enabled: bool,
    pub cron_local: String,
    pub timezone: Option<String>,
    pub next_run_at: Option<String>,
    pub state: String,
    pub gate: Option<AutomationGate>,
    pub last_run: Option<AutomationLastRun>,
    pub active_run: Value,
    pub current_episode: Option<AutomationCurrentEpisode>,
    pub stalled_episodes: Vec<AutomationStalledEpisode>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationRecovery {
    #[serde(default, deserialize_with = "deserialize_bool_or_int")]
    pub enabled: bool,
    pub interval_seconds: Option<u64>,
    pub last_scan_at: Option<String>,
    pub last_action: Option<Value>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationBlock {
    pub modes: Vec<AutomationMode>,
    pub recovery: Option<AutomationRecovery>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SchedulePayload {
    pub generated_at: String,
    pub cadence: Option<ScheduleCadence>,
    pub seo_evidence: Option<SeoEvidence>,
    pub ready: Option<ScheduleListBlock>,
    pub due: Option<ScheduleListBlock>,
    pub published: ScheduleListBlock,
    pub planned: Option<SchedulePlannedBlock>,
    pub automation: Option<AutomationBlock>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BenchmarkVideo {
    pub video_id: String,
    pub title: String,
    pub views: u64,
    pub published_at: Option<String>,
    pub thumbnail_url: Option<String>,
    pub watch_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BenchmarkChannel {
    pub handle: String,
    pub focus: String,
    pub channel_url: Option<String>,
    pub title: Option<String>,
    pub subscribers: Option<u64>,
    pub total_views: Option<u64>,
    pub video_count: Option<u64>,
    pub top_videos: Option<Vec<BenchmarkVideo>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsMetricRow {
    pub id: String,
    pub episode_id: String,
    pub platform: String,
    pub video_id: String,
    pub metrics: HashMap<String, Value>,
    pub captured_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsPublishedVideo {
    pub episode_id: String,
    pub episode_title: String,
    pub youtube_video_id: Option<String>,
    pub watch_url: Option<String>,
    pub studio_url: Option<String>,
    pub privacy: Option<String>,
    pub publish_at: Option<String>,
    pub title: Option<String>,
    pub thumbnail_url: Option<String>,
    pub thumbnail_variant: Option<String>,
    pub title_variant: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsCheckpoint {
    pub id: String,
    pub episode_id: String,
    pub episode_title: Option<String>,
    pub video_id: String,
    pub checkpoint_hours: f64,
    pub metrics: HashMap<String, Value>,
    pub diagnosis: CheckpointDiagnosis,
    pub captured_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsLearning {
    pub id: String,
    pub episode_id: String,
    pub category: String,
    pub lesson: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsPackagingReview {
    pub episode_id: String,
    pub episode_title: String,
    pub verdict: String,
    pub score: f64,
    pub critique_notes: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsWatchdog {
    pub auto_enabled: Option<bool>,
    pub interval_minutes: Option<u64>,
    pub last_scan_at: Option<String>,
    pub last_checked_count: Option<u64>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionDropScene {
    pub scene_number: i64,
    pub timestamp_seconds: f64,
    pub drop_pct: f64,
    pub template: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionDirective {
    pub target_role: String,
    pub priority: String,
    pub instruction: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionFeedback {
    pub last_episode_id: Option<String>,
    pub last_video_id: Option<String>,
    pub hook_30s_retention: Option<f64>,
    pub drop_scenes: Option<Vec<RetentionDropScene>>,
    pub content_directives: Option<Vec<RetentionDirective>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsRetention {
    pub state: String,
    pub detail: Option<String>,
    pub next_step: Option<String>,
    pub feedback: Option<RetentionFeedback>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsCompetitors {
    pub state: String,
    pub detail: Option<String>,
    pub next_step: Option<String>,
    pub channels: Option<Vec<BenchmarkChannel>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsPayload {
    pub generated_at: String,
    pub metrics: Vec<AnalyticsMetricRow>,
    pub metrics_state: String,
    pub published_videos: Option<Vec<AnalyticsPublishedVideo>>,
    pub checkpoints: Option<Vec<AnalyticsCheckpoint>>,
    pub learnings: Option<Vec<AnalyticsLearning>>,
    pub packaging_reviews: Option<Vec<AnalyticsPackagingReview>>,
    pub benchmarks: Option<Vec<BenchmarkChannel>>,
    pub benchmarks_generated_at: Option<String>,
    pub strategy: Option<HashMap<String, Value>>,
    pub strategy_loop_wired: Option<bool>,
    pub watchdog: Option<AnalyticsWatchdog>,
    pub retention: Option<AnalyticsRetention>,
    pub competitors: Option<AnalyticsCompetitors>,
    pub decisions: Vec<Decision>,
    pub youtube: ProviderState,
}

fn default_shot_mode() -> String {
    "multishot".to_string()
}

fn default_multishot_max_seconds() -> u32 {
    24
}

fn default_multishot_max_scenes() -> u32 {
    4
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditableSettingsConfig {
    pub project_id: String,
    pub default_production_mode: String,
    pub mode_b_gpu: bool,
    pub mode_a_video_model: String,
    pub mode_a_image_model: String,
    pub mode_a_video_duration: u32,
    #[serde(default = "default_shot_mode")]
    pub mode_a_shot_mode: String,
    #[serde(default = "default_multishot_max_seconds")]
    pub mode_a_multishot_max_seconds: u32,
    #[serde(default = "default_multishot_max_scenes")]
    pub mode_a_multishot_max_scenes: u32,
    pub bgm_volume: f64,
    #[serde(default = "default_true")]
    pub daily_publish_enabled: bool,
    pub publish_hour_vn: u32,
    pub production_cron_local: String,
    pub min_ctr_pct: f64,
    pub min_avg_view_pct: f64,
    #[serde(default = "default_llm_model")]
    pub mode_a_llm_model: String,
    #[serde(default)]
    pub mode_a_llm_fallback_models: Vec<String>,
    #[serde(default)]
    pub mode_a_image_fallback_models: Vec<String>,
    #[serde(default)]
    pub mode_a_video_fallback_models: Vec<String>,
    #[serde(default = "default_video_resolution")]
    pub mode_a_video_resolution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production_schedules: Option<ProductionSchedules>,
}

fn default_llm_model() -> String {
    "muse-spark".to_string()
}

fn default_video_resolution() -> String {
    "720p".to_string()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProductionScheduleEntry {
    #[serde(default, deserialize_with = "deserialize_bool_or_int")]
    pub enabled: bool,
    pub cron_local: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProductionSchedules {
    pub flow: ProductionScheduleEntry,
    pub code: ProductionScheduleEntry,
    pub gemini: ProductionScheduleEntry,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelStatusInfo {
    pub id: String,
    pub alive: bool,
    pub reason: Option<String>,
    pub roles: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlowProfileInfo {
    pub name: String,
    pub selected: bool,
    pub credits: Option<i64>,
    pub credits_limit: Option<i64>,
    pub credits_reset_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelsPayload {
    pub llm: Vec<ModelStatusInfo>,
    pub image: Vec<ModelStatusInfo>,
    pub video: Vec<ModelStatusInfo>,
    pub flow_profiles: Vec<FlowProfileInfo>,
    pub checked_at: String,
    pub refresh_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlowAccountEntry {
    pub index: Value,
    pub label: String,
    pub project_id: Option<String>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlowAccountsState {
    pub state: String,
    pub active_account: Option<Value>,
    pub total: Option<u64>,
    pub accounts: Option<Vec<FlowAccountEntry>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaConfig {
    pub image_model: String,
    pub video_model: String,
    pub video_duration_seconds: u32,
    pub aspect_ratio: String,
    pub resolution: String,
    pub video_input_mode: String,
    pub runner_backend: String,
    pub timeout_seconds: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillSwitchState {
    pub active: bool,
    pub reason: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsSafety {
    pub state: String,
    pub detail: Option<String>,
    pub next_step: Option<String>,
    pub kill_switch: Option<KillSwitchState>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsSystem {
    pub database_path: String,
    pub output_root: String,
    pub log_files: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsPayload {
    pub generated_at: String,
    pub providers: Providers,
    pub editable_config: Option<EditableSettingsConfig>,
    pub production_schedules: Option<ProductionSchedules>,
    pub timezone: Option<String>,
    #[serde(default)]
    pub fallback_events: Vec<String>,
    pub flow_accounts: Option<FlowAccountsState>,
    pub media_config: MediaConfig,
    pub strategy: Option<Value>,
    pub budget: Option<Unavailable>,
    pub safety: Option<SettingsSafety>,
    pub system: SettingsSystem,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryTemplate {
    pub template: String,
    pub is_action: bool,
    pub asset_placeholders: Vec<String>,
    pub variable_placeholders: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MusicTrack {
    pub name: String,
    pub size_kb: f64,
    pub audio_url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderedEpisode {
    pub id: String,
    pub title: String,
    pub status: String,
    pub updated_at: String,
    pub master_video_url: Option<String>,
    pub thumbnail_url: Option<String>,
    pub backup_thumbnail_url: Option<String>,
    pub qc_frames: Vec<String>,
    pub youtube: Option<YoutubeLinkMeta>,
    pub scene_count: Option<u64>,
    pub duration_seconds: Option<f64>,
    pub size_mb: Option<f64>,
    pub subtitles_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YouTubeOAuthStatus {
    pub has_client_id: bool,
    pub has_client_secret: bool,
    pub has_refresh_token: bool,
    pub configured: bool,
    pub channel_id: Option<String>,
    pub channel_title: Option<String>,
    pub session_status: String,
    pub auth_url: Option<String>,
    pub redirect_uri: String,
    pub token_valid: Option<bool>,
    pub last_verified_at: Option<String>,
    pub updated_at: Option<String>,
    pub expires_at: Option<String>,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryPayload {
    pub state: String,
    pub detail: Option<String>,
    pub next_step: Option<String>,
    pub generated_at: Option<String>,
    pub music_dir: Option<String>,
    pub templates: Option<Vec<LibraryTemplate>>,
    pub music_tracks: Option<Vec<MusicTrack>>,
    pub rendered_episodes: Option<Vec<RenderedEpisode>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_character_bool_and_int() {
        let int_json = r#"{"id":"c1","project_id":"p1","name":"Victor","is_protagonist":1,"is_primary_antagonist":0}"#;
        let ch: Character = serde_json::from_str(int_json).expect("valid character json");
        assert!(ch.is_protagonist);
        assert!(!ch.is_primary_antagonist);

        let bool_json = r#"{"id":"c2","project_id":"p1","name":"Entity","is_protagonist":false,"is_primary_antagonist":true}"#;
        let ch2: Character = serde_json::from_str(bool_json).expect("valid character json");
        assert!(!ch2.is_protagonist);
        assert!(ch2.is_primary_antagonist);
    }

    #[test]
    fn deserializes_partial_control_payload_without_panicking() {
        let partial = r#"{"episodes":[{"id":"ep1","title":"Test","status":"selected"}]}"#;
        let payload: ControlPayload = serde_json::from_str(partial).expect("partial payload");
        assert_eq!(payload.episodes.len(), 1);
        assert_eq!(payload.episodes[0].id, "ep1");
        assert!(payload.active_jobs.is_empty());
        assert!(payload.blocked.is_empty());
    }

    #[test]
    fn deserializes_digest_where_keyword() {
        let json = r#"{"id":"d1","character_id":"c1","episode_id":"e1","status":"active","where":"Tunnel","created_at":"2026-12-17T00:00:00Z"}"#;
        let entry: DigestEntry = serde_json::from_str(json).expect("digest entry");
        assert_eq!(entry.where_place.as_deref(), Some("Tunnel"));
    }

    #[test]
    fn episode_production_mode_is_optional() {
        let mode_a: Episode = serde_json::from_str(r#"{"id":"e1","title":"A","status":"review","production_mode":"flow"}"#).expect("episode");
        assert_eq!(mode_a.production_mode.as_deref(), Some("flow"));
        let missing: Episode = serde_json::from_str(r#"{"id":"e2","title":"B","status":"draft"}"#).expect("episode");
        assert_eq!(missing.production_mode, None);
    }

    #[test]
    fn episode_blocked_reason_defaults_and_parses() {
        let plain: Episode = serde_json::from_str(r#"{"id":"e1","status":"draft"}"#).expect("episode");
        assert_eq!(plain.blocked_reason, "");
        let blocked: Episode = serde_json::from_str(r#"{"id":"e2","status":"blocked","blocked_reason":"quota_wait:daily"}"#).expect("episode");
        assert_eq!(blocked.blocked_reason, "quota_wait:daily");
    }

    #[test]
    fn deserializes_schedule_automation_with_missing_or_null_fields() {
        let json = r#"{
            "generated_at": "2026-12-30T01:00:00Z",
            "automation": {
                "modes": [
                    {
                        "mode": "flow",
                        "label": "Mode A",
                        "enabled": true,
                        "cron_local": "15 6 * * *",
                        "timezone": "Asia/Ho_Chi_Minh",
                        "next_run_at": "2026-12-31T06:15:00+07:00",
                        "state": "waiting",
                        "gate": { "code": "mode_in_flight", "detail": "ep1 đang chạy" },
                        "last_run": null,
                        "active_run": null,
                        "current_episode": {
                            "id": "ep1",
                            "title": "Truyện 1",
                            "status": "audio_ready",
                            "blocked_reason": "",
                            "progress": { "completed_jobs": 2, "total_steps": 8, "current_step": "audio" },
                            "stage_timeline": [
                                { "step": "rewrite", "state": "done" },
                                { "step": "audio", "state": "current" }
                            ]
                        },
                        "stalled_episodes": []
                    },
                    {
                        "mode": "gemini",
                        "enabled": 0,
                        "cron_local": "",
                        "state": "disabled"
                    }
                ],
                "recovery": {
                    "enabled": 1,
                    "interval_seconds": 300,
                    "last_scan_at": null,
                    "last_action": null,
                    "last_error": null
                }
            }
        }"#;
        let payload: SchedulePayload =
            serde_json::from_str(json).expect("schedule with automation");
        let block = payload.automation.expect("automation block");
        assert_eq!(block.modes.len(), 2);
        let flow = &block.modes[0];
        assert!(flow.enabled);
        assert_eq!(flow.gate.as_ref().and_then(|g| g.code.as_deref()), Some("mode_in_flight"));
        assert!(flow.last_run.is_none());
        let ep = flow.current_episode.as_ref().expect("current episode");
        assert_eq!(ep.stage_timeline.len(), 2);
        assert_eq!(ep.progress.as_ref().and_then(|p| p.completed_jobs), Some(2));
        let gemini = &block.modes[1];
        assert!(!gemini.enabled);
        assert!(gemini.gate.is_none());
        assert!(gemini.current_episode.is_none());
        let recovery = block.recovery.expect("recovery");
        assert!(recovery.enabled);
        assert_eq!(recovery.interval_seconds, Some(300));
    }

    #[test]
    fn deserializes_production_schedules_in_settings_payload() {
        let json = r#"{
            "production_schedules": {
                "flow": { "enabled": true, "cron_local": "15 6 * * *" },
                "code": { "enabled": false, "cron_local": "" },
                "gemini": { "enabled": 1, "cron_local": "0 12 * * *" }
            }
        }"#;
        let payload: SettingsPayload = serde_json::from_str(json).expect("settings");
        let schedules = payload.production_schedules.expect("schedules");
        assert!(schedules.flow.enabled);
        assert!(!schedules.code.enabled);
        assert!(schedules.gemini.enabled);
        assert_eq!(schedules.gemini.cron_local, "0 12 * * *");
    }
}
