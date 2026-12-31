//! Episode production orchestration service (`app/production.py`).
//!
//! Fixes the Python dead-code quality gate: `resume()` runs the blind 5-dimension quality
//! gate BEFORE transitioning to `AwaitingFinalReview` (and before exporting the final review
//! package), and handles `assemble` cleanly for Mode A (Flow), Mode B (code), and Mode C (gemini)
//! whenever clips exist on disk.

use crate::error::{PipelineError, PipelineResult};
use crate::export::export_episode_package;
use crate::jobs::JobRunner;
use crate::quota_wait::{self, QuotaKind};
use crate::scheduler::{ready_stages, stage_resource, Scheduler};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use studio_core::config_loader::load_config;
use studio_core::domain::EpisodeStatus;
use studio_core::quality_gate::run_quality_gate_on_data;
use studio_db::StudioRepository;
use studio_providers::contracts::SourceStory;

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

/// Runs a discovered source through production while retaining explicit review records.
#[derive(Clone)]
pub struct EpisodeProductionService {
    pub repository: StudioRepository,
    pub runner: JobRunner,
    pub scheduler: Option<Scheduler>,
    pub outputs_root: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
}

impl EpisodeProductionService {
    pub fn new(
        repository: StudioRepository,
        runner: JobRunner,
        scheduler: Option<Scheduler>,
    ) -> Self {
        let outputs_root = runner.outputs_root.clone();
        let config_dir = runner.config_dir.clone();
        Self {
            repository,
            runner,
            scheduler,
            outputs_root,
            config_dir,
        }
    }

    pub fn with_outputs_root(mut self, root: PathBuf) -> Self {
        self.outputs_root = Some(root);
        self
    }

    pub fn with_config_dir(mut self, dir: PathBuf) -> Self {
        self.config_dir = Some(dir);
        self
    }

    fn episode(&self, episode_id: &str) -> PipelineResult<Value> {
        self.repository
            .get_episode(episode_id)?
            .ok_or_else(|| PipelineError::NotFound(format!("Episode was deleted: {episode_id}")))
    }

    /// Create an episode and transition it to `selected` without running any stage yet.
    pub fn start(
        &self,
        project_id: &str,
        source: &SourceStory,
        production_mode: &str,
    ) -> PipelineResult<Value> {
        if self.repository.get_project(project_id)?.is_none() {
            return Err(PipelineError::NotFound(format!(
                "Project does not exist: {project_id}"
            )));
        }
        if self.repository.source_urls()?.contains(&source.url) {
            return Err(PipelineError::InvalidInput(
                "Source URL was already produced".to_string(),
            ));
        }
        let episode = self.repository.create_episode(
            project_id,
            &source.title,
            &source.url,
            &source.text,
            production_mode,
        )?;
        let ep_id = str_of(&episode, "id");
        Ok(self.repository.transition_episode(
            ep_id,
            EpisodeStatus::Selected.as_str(),
            "Selected from source discovery",
        )?)
    }

    pub async fn produce(
        &self,
        project_id: &str,
        source: &SourceStory,
        approve_all: bool,
        production_mode: &str,
    ) -> PipelineResult<Value> {
        let episode = self.start(project_id, source, production_mode)?;
        let ep_id = str_of(&episode, "id");
        self.resume(ep_id, approve_all).await
    }

    /// Create an episode through source, rewrite, and storyboard without synthetic media.
    pub async fn auto_prepare(
        &self,
        project_id: &str,
        source: &SourceStory,
        production_mode: &str,
    ) -> PipelineResult<Value> {
        let episode = self
            .produce(project_id, source, false, production_mode)
            .await?;
        let ep_id = str_of(&episode, "id").to_string();
        if str_of(&episode, "status") == EpisodeStatus::AwaitingScriptReview.as_str() {
            let _ = self.repository.create_review(
                &ep_id,
                "script",
                "approved",
                "Automatic production workflow",
            )?;
        }
        let episode = self.episode(&ep_id)?;
        if str_of(&episode, "status") == EpisodeStatus::ScriptApproved.as_str() {
            let _ = self.run_job(&ep_id, "storyboard").await?;
        }
        self.episode(&ep_id)
    }

    /// Continue from the first unfinished stage without replacing existing approved work.
    pub async fn resume(&self, episode_id: &str, approve_all: bool) -> PipelineResult<Value> {
        self.resume_until(episode_id, approve_all, None).await
    }

    /// Continue from the first unfinished stage, optionally stopping after a named stage
    /// (`rewrite`, `storyboard`, `assets`, `audio`, `video`, or `assemble`).
    pub async fn resume_until(
        &self,
        episode_id: &str,
        approve_all: bool,
        stop_after: Option<&str>,
    ) -> PipelineResult<Value> {
        let stop = stop_after
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let mut episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::Selected.as_str() {
            if !self.run_job(episode_id, "rewrite").await? {
                episode = self.episode(episode_id)?;
                if !str_of(&episode, "blocked_reason").is_empty() {
                    return Ok(episode);
                }
            }
        }
        if !approve_all || stop.as_deref() == Some("rewrite") {
            return self.episode(episode_id);
        }

        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::AwaitingScriptReview.as_str() {
            let _ = self.repository.create_review(
                episode_id,
                "script",
                "approved",
                "CLI demo approval",
            )?;
        }

        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::ScriptApproved.as_str() {
            if !self.run_job(episode_id, "storyboard").await? {
                episode = self.episode(episode_id)?;
                if !str_of(&episode, "blocked_reason").is_empty() {
                    return Ok(episode);
                }
            }
        }
        if stop.as_deref() == Some("storyboard") {
            return self.episode(episode_id);
        }

        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::AwaitingAssetReview.as_str() {
            let _ = self.repository.create_review(
                episode_id,
                "assets",
                "approved",
                "CLI demo approval",
            )?;
        }

        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::AssetsApproved.as_str() {
            if !self.run_job(episode_id, "assets").await? {
                episode = self.episode(episode_id)?;
                if !str_of(&episode, "blocked_reason").is_empty() {
                    return Ok(episode);
                }
            }
        }
        if stop.as_deref() == Some("assets") {
            return self.episode(episode_id);
        }

        episode = self.episode(episode_id)?;
        let production_mode = str_of(&episode, "production_mode").to_lowercase();
        if str_of(&episode, "status") == EpisodeStatus::AssetsReady.as_str() {
            let scenes_len = episode
                .get("storyboard")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            let frames = self.repository.starting_frame_paths(episode_id)?;
            let note = if production_mode == "code" {
                let specs_len = self.repository.list_specs(episode_id)?.len();
                format!(
                    "Mode B (code): {}/{scenes_len} agent asset(s), {specs_len}/{scenes_len} scene spec(s) ready (D-32: mode fixed to code).",
                    frames.len()
                )
            } else if production_mode == "gemini" {
                let art_len = self.repository.list_assets(episode_id)?.len();
                let specs_len = self.repository.list_specs(episode_id)?.len();
                format!(
                    "Mode C (gemini): {art_len} art asset(s), {specs_len}/{scenes_len} scene spec(s) ready (D-132: code + LLM, không dùng Google Flow credit)."
                )
            } else {
                let missing = scenes_len.saturating_sub(frames.len());
                format!(
                    "Starting frames: {}/{scenes_len} scene(s) already have an image; {missing} will be generated before video (no approval gate, D-17).",
                    frames.len()
                )
            };
            let _ = self.repository.add_activity(episode_id, "workflow", &note);
            let _ = self.run_job(episode_id, "audio").await?;
        }
        if stop.as_deref() == Some("audio") {
            return self.episode(episode_id);
        }

        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::AudioReady.as_str() {
            if quota_wait::is_quota_wait(str_of(&episode, "blocked_reason")) {
                let _ = self.repository.set_episode_blocked_reason(episode_id, "")?;
            }
            let blocked = self.run_video_stage(episode_id).await?;
            if !blocked.is_empty() {
                let _ = self
                    .repository
                    .set_episode_blocked_reason(episode_id, &blocked)?;
                let mut ep = self.episode(episode_id)?;
                if let Some(obj) = ep.as_object_mut() {
                    obj.insert("blocked_reason".to_string(), json!(blocked));
                }
                return Ok(ep);
            }
            let _ = self.repository.set_episode_blocked_reason(episode_id, "")?;
        }
        if stop.as_deref() == Some("video") {
            return self.episode(episode_id);
        }

        // Fixed quality gate ordering: ALWAYS run quality_gate BEFORE transitioning to AwaitingFinalReview,
        // and run `assemble` cleanly for Mode C, Mode B, and Flow whenever clips exist on disk.
        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::VideoReady.as_str() {
            let qg_note = self.evaluate_quality_gate(episode_id)?;
            let should_assemble = Self::should_run_assemble(&episode);
            if should_assemble {
                let _ = self.run_job(episode_id, "assemble").await?;
            }
            let after = self.episode(episode_id)?;
            if str_of(&after, "status") == EpisodeStatus::VideoReady.as_str() {
                let _ = self.repository.transition_episode(
                    episode_id,
                    EpisodeStatus::AwaitingFinalReview.as_str(),
                    &qg_note,
                )?;
            }
        }
        if stop.as_deref() == Some("assemble") {
            return self.episode(episode_id);
        }

        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::AwaitingFinalReview.as_str() {
            if !self.has_quality_gate_activity(episode_id)? {
                let _ = self.evaluate_quality_gate(episode_id)?;
            }
            let _ =
                export_episode_package(&self.repository, episode_id, self.outputs_root.as_deref())?;

            let auto_publish = approve_all
                && stop.is_none()
                && Self::should_auto_publish(
                    self.config_dir.as_deref(),
                    self.outputs_root.as_deref(),
                    episode_id,
                );

            // Canonical pipeline: find -> write -> video (Mode A/B/C) -> SEO -> Thumbnail A/B -> publish.
            if stop.as_deref() != Some("assemble") {
                let out_dir = self
                    .outputs_root
                    .as_deref()
                    .unwrap_or_else(|| Path::new("data/outputs"))
                    .join(episode_id);
                let has_master =
                    studio_providers::youtube::resolve_master_video_path(&out_dir).is_some();
                let missing_pkg = !out_dir.join("youtube_package.json").is_file()
                    || !out_dir.join("thumbnail_a.jpg").is_file();
                let has_live_creds = std::env::var("MUSE2API_KEY")
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false)
                    || std::env::var("GEMINI_API_KEY")
                        .map(|v| !v.trim().is_empty())
                        .unwrap_or(false);
                if has_master && missing_pkg && has_live_creds {
                    let evidence_path = self
                        .repository
                        .database_path()
                        .and_then(Path::parent)
                        .map(|p| p.join("youtube_seo_evidence.json"));
                    let publish_hour_vn = Self::read_publish_hour_vn(self.config_dir.as_deref());
                    let combined = self
                        .runner
                        .effective_capabilities()
                        .resolve_combined_bridge()
                        .ok();
                    let bridge_ref: Option<&dyn studio_providers::contracts::StructuredLlmBridge> =
                        combined
                            .as_deref()
                            .map(|b| b as &dyn studio_providers::contracts::StructuredLlmBridge);
                    match studio_providers::youtube::prepare_episode_youtube_package(
                        &episode,
                        &out_dir,
                        Some(&self.repository),
                        evidence_path.as_deref(),
                        publish_hour_vn,
                        false,
                        false,
                        bridge_ref,
                        None,
                    )
                    .await
                    {
                        Ok(_) => {
                            let _ = self.repository.add_activity(
                                episode_id,
                                "packaging",
                                "Đã tự động tạo gói SEO + phụ đề .srt + cặp Thumbnail A/B.",
                            );
                        }
                        Err(err) => {
                            let message = format!("Tạo gói SEO/Thumbnail A/B lỗi: {err}");
                            tracing::warn!(episode_id = %episode_id, error = %err, "Auto SEO/Thumbnail A/B failed");
                            let _ = self.repository.add_activity(episode_id, "packaging", &message);
                            if auto_publish {
                                return Err(PipelineError::External(message));
                            }
                        }
                    }
                }
            }

            if matches!(stop.as_deref(), Some("seo" | "package")) {
                return self.episode(episode_id);
            }

            if approve_all && stop.is_none() {
                let _ = self.repository.create_review(
                    episode_id,
                    "final",
                    "approved",
                    "Automatic daily publish workflow",
                )?;
                if auto_publish && !self.run_job(episode_id, "publish").await? {
                    return Err(PipelineError::External(
                        "Publish job could not start because the publish resource is busy; retry the run".to_string(),
                    ));
                }
            }
        }

        // Retry a previously failed/interrupted publish of an already approved episode.
        episode = self.episode(episode_id)?;
        if str_of(&episode, "status") == EpisodeStatus::FinalApproved.as_str()
            && approve_all
            && stop.is_none()
            && Self::should_auto_publish(
                self.config_dir.as_deref(),
                self.outputs_root.as_deref(),
                episode_id,
            )
            && !self.run_job(episode_id, "publish").await?
        {
            return Err(PipelineError::External(
                "Publish job could not start because the publish resource is busy; retry the run".to_string(),
            ));
        }

        self.episode(episode_id)
    }

    fn read_publish_hour_vn(config_dir: Option<&Path>) -> u32 {
        let policy_path = config_dir
            .map(|d| d.join("prompt").join("channel_manager.yaml"))
            .unwrap_or_else(|| PathBuf::from("config/prompt/channel_manager.yaml"));
        std::fs::read_to_string(&policy_path)
            .ok()
            .and_then(|raw| serde_yaml::from_str::<serde_yaml::Value>(&raw).ok())
            .and_then(|v| {
                v.get("daily_publish_schedule")?
                    .get("publish_hour_vn")?
                    .as_u64()
            })
            .unwrap_or(17)
            .min(23) as u32
    }

    fn should_auto_publish(
        config_dir: Option<&Path>,
        outputs_root: Option<&Path>,
        episode_id: &str,
    ) -> bool {
        let refresh = std::env::var("NIGHTMARE_YOUTUBE_REFRESH_TOKEN")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        if !refresh {
            return false;
        }
        if let Some(root) = outputs_root {
            if root
                .join(episode_id)
                .join("youtube_publication.json")
                .is_file()
            {
                return false;
            }
        }
        let explicit = std::env::var("NIGHTMARE_YOUTUBE_AUTO_PUBLISH")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase());
        if let Some(flag) = explicit.as_deref().filter(|s| !s.is_empty()) {
            return matches!(flag, "1" | "true" | "yes" | "on");
        }
        let policy_path = config_dir
            .map(|d| d.join("prompt").join("channel_manager.yaml"))
            .unwrap_or_else(|| PathBuf::from("config/prompt/channel_manager.yaml"));
        std::fs::read_to_string(&policy_path)
            .ok()
            .and_then(|raw| serde_yaml::from_str::<serde_yaml::Value>(&raw).ok())
            .and_then(|v| v.get("daily_publish_schedule")?.get("enabled")?.as_bool())
            .unwrap_or(false)
    }

    /// Whether a `final_approved` episode would be auto-published by `resume(approve_all=true)`.
    pub fn auto_publish_enabled(&self, episode_id: &str) -> bool {
        Self::should_auto_publish(
            self.config_dir.as_deref(),
            self.outputs_root.as_deref(),
            episode_id,
        )
    }

    fn should_run_assemble(episode: &Value) -> bool {
        let mode = str_of(episode, "production_mode").to_lowercase();
        let scenes = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if scenes.is_empty() {
            return false;
        }
        let all_clips_exist = scenes.iter().all(|s| {
            let vp = str_of(s, "video_path");
            !vp.is_empty() && Path::new(vp).is_file()
        });
        let any_clip_exists = scenes.iter().any(|s| {
            let vp = str_of(s, "video_path");
            !vp.is_empty() && Path::new(vp).is_file()
        });
        match mode.as_str() {
            "gemini" => any_clip_exists,
            "code" => any_clip_exists,
            _ => all_clips_exist,
        }
    }

    /// Run every stage currently eligible for `episode_id` without blocking unrelated stages.
    pub async fn advance_ready_stages(&self, episode_id: &str) -> PipelineResult<Value> {
        let episode = self.episode(episode_id)?;
        if let Some(ref sched) = self.scheduler {
            let _ = sched.plan(&episode)?;
        }
        for &kind in ready_stages(&episode) {
            if matches!(kind, "rewrite" | "storyboard" | "assets")
                && !self.auto_approve_ready(episode_id)?
            {
                continue;
            }
            let _ = self.run_job(episode_id, kind).await?;
        }
        self.episode(episode_id)
    }

    fn auto_approve_ready(&self, episode_id: &str) -> PipelineResult<bool> {
        let episode = self.episode(episode_id)?;
        match str_of(&episode, "status") {
            "awaiting_script_review" => {
                let _ = self.repository.create_review(
                    episode_id,
                    "script",
                    "approved",
                    "Automatic workflow",
                )?;
                Ok(true)
            }
            "awaiting_asset_review" => {
                let _ = self.repository.create_review(
                    episode_id,
                    "assets",
                    "approved",
                    "Automatic workflow",
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub fn rebuild_package(&self, episode_id: &str) -> PipelineResult<Value> {
        let episode = self.episode(episode_id)?;
        if str_of(&episode, "status") != EpisodeStatus::AwaitingFinalReview.as_str() {
            return Err(PipelineError::InvalidState(
                "Package rebuild requires an episode awaiting final review".to_string(),
            ));
        }
        let scenes_len = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        if scenes_len == 0 {
            return Err(PipelineError::InvalidInput(
                "Episode has no storyboard for a package rebuild".to_string(),
            ));
        }
        let _ = self.repository.add_activity(
            episode_id,
            "workflow",
            &format!("Re-exported {scenes_len} scene package before final review"),
        );
        let _ = export_episode_package(&self.repository, episode_id, self.outputs_root.as_deref())?;
        self.episode(episode_id)
    }

    fn has_quality_gate_activity(&self, episode_id: &str) -> PipelineResult<bool> {
        Ok(self
            .repository
            .list_activity(episode_id)?
            .iter()
            .any(|row| str_of(row, "level") == "quality_gate"))
    }

    fn evaluate_quality_gate(&self, episode_id: &str) -> PipelineResult<String> {
        let episode = self.episode(episode_id)?;
        let title = str_of(&episode, "title");
        let storyboard = episode
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let assets = self.repository.list_assets(episode_id)?;
        let db_dir = self
            .repository
            .database_path()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("data"));
        let cfg = load_config(self.config_dir.as_deref())?;

        let result =
            run_quality_gate_on_data(episode_id, title, &storyboard, &assets, &db_dir, &cfg)?;
        let avg = result.get("avg").and_then(Value::as_f64).unwrap_or(0.0);
        let passed = result.get("pass").and_then(Value::as_bool).unwrap_or(false);
        let dims = result
            .get("scores")
            .and_then(Value::as_object)
            .map(|obj| {
                obj.iter()
                    .map(|(k, v)| format!("{k}={:.1}", v.as_f64().unwrap_or(0.0)))
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        let note = format!(
            "Quality gate {} {avg:.1}/10 — {dims}",
            if passed { "PASS" } else { "FAIL" }
        );
        let _ = self
            .repository
            .add_activity(episode_id, "quality_gate", &note);
        Ok(note)
    }

    async fn run_video_stage(&self, episode_id: &str) -> PipelineResult<String> {
        let job = self.runner.enqueue(episode_id, "video")?;
        let job_id = str_of(&job, "id");
        let completed = self.runner.run(job_id, false).await?;
        if str_of(&completed, "status") != "failed" {
            return Ok(String::new());
        }
        let result = completed.get("result");
        let reason = result
            .and_then(|r| r.get("blocked_reason"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if reason.is_empty() {
            let err_msg = str_of(&completed, "error");
            return Err(PipelineError::External(format!(
                "video job failed: {err_msg}"
            )));
        }
        let scenes_list = result
            .and_then(|r| r.get("unavailable_scenes"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_u64().map(|n| n.to_string()))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let activity = if let Some(wait) = quota_wait::parse(reason) {
            let kind_label = match wait.kind {
                QuotaKind::Image => "ảnh",
                QuotaKind::Video => "video",
            };
            let iso = chrono::DateTime::from_timestamp(wait.until, 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| wait.until.to_string());
            format!(
                "BLOCKED {reason}: scenes {scenes_list} chờ quota Google Flow ({kind_label}), tự resume lúc {iso}"
            )
        } else {
            format!(
                "BLOCKED {reason}: scenes {scenes_list} have no starting frame. \
                 The episode stays resumable; no clip was rendered from a placeholder image."
            )
        };
        let _ = self
            .repository
            .add_activity(episode_id, "blocked", &activity);
        Ok(reason.to_string())
    }

    fn resource_free(&self, kind: &str, production_mode: &str) -> bool {
        let Some(ref sched) = self.scheduler else {
            return true;
        };
        let resource = stage_resource(kind, production_mode);
        if resource.is_empty() {
            return true;
        }
        sched.resource_available(resource)
    }

    async fn run_job(&self, episode_id: &str, kind: &str) -> PipelineResult<bool> {
        let episode = self.episode(episode_id)?;
        let mode = {
            let m = str_of(&episode, "production_mode");
            if m.is_empty() {
                "flow"
            } else {
                m
            }
        };
        let job = self.runner.enqueue(episode_id, kind)?;
        if !self.resource_free(kind, mode) {
            let res = stage_resource(kind, mode);
            let _ = self.repository.add_activity(
                episode_id,
                "queued",
                &format!("{kind} chờ tài nguyên ({res}); các stage khác của tập vẫn tiếp tục."),
            );
            return Ok(false);
        }
        if !str_of(&episode, "blocked_reason").is_empty() {
            let _ = self.repository.set_episode_blocked_reason(episode_id, "")?;
        }
        let job_id = str_of(&job, "id");
        let completed = self.runner.run(job_id, false).await?;
        if str_of(&completed, "status") == "failed" {
            let blocked_reason = completed
                .get("result")
                .and_then(|r| r.get("blocked_reason"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !blocked_reason.is_empty() {
                let _ = self
                    .repository
                    .set_episode_blocked_reason(episode_id, blocked_reason)?;
                let _ = self.repository.add_activity(
                    episode_id,
                    "workflow",
                    &format!(
                        "Mode C bị chặn ở stage {kind} ({blocked_reason}) — resume được khi provider sống lại."
                    ),
                );
                return Ok(false);
            }
            return Err(PipelineError::External(format!(
                "{kind} job failed: {}",
                str_of(&completed, "error")
            )));
        }
        Ok(true)
    }
}
