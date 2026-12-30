//! Stage-by-stage input/output quality audit and immutable auto-repair (`stage_gate.rs`, D-96).
//!
//! Content keywords live exclusively in `config/rules/stage_audit.yaml`; this module executes
//! YAML rules and structural/media checks only, respecting generated audio as immutable truth.

use regex::Regex;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::OnceLock;
use studio_core::domain::MAX_CLIP_DURATION_SECONDS;
use studio_core::rules::{load_rule_set, Finding, RuleSet};
use studio_core::stage_audit::{record_stage_audit, AuditRepair, StageAuditReport};
use studio_core::validation::{
    validate_generated_image, validate_generated_video, validate_image_prompt_with_rules,
};
use studio_db::StudioRepository;
use studio_media::ffmpeg::clip_duration_seconds;

pub const STAGE_AUDIT_IMAGE_FLOW: &str = "audit:image_prompt_flow";
pub const STAGE_AUDIT_MOTION: &str = "audit:motion_prompt";
pub const STAGE_AUDIT_MOTION_ACTION: &str = "audit:motion_action";
const DEFAULT_AMBIENT_SUFFIX: &str = "Ambient sound only, no speech or voiceover.";
const ACTIVE_CAMERA_REPLACEMENT: &str = "dynamic tracking shot following the movement";

fn no_person_clause_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s*no person in frame\.?")
            .unwrap_or_else(|e| panic!("invalid no_person regex: {e}"))
    })
}

fn quoted_speech_clause_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i),?\s*(?:whispered|spoken|narrator|dialogue|lip[- ]?sync|lips moving|voiceover)[^.]*"[^"]*"[^.]*\.?"#,
        )
        .unwrap_or_else(|e| panic!("invalid quoted_speech regex: {e}"))
    })
}

fn speech_token_clause_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:whispered\s+voiceover|voiceover|spoken\s+dialogue|dialogue|lip[- ]?sync|lips\s+moving|narrator\s+speaks|whispered\s+voice)\b")
            .unwrap_or_else(|e| panic!("invalid speech_token regex: {e}"))
    })
}

fn static_zoom_clause_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:slow(?:ly)?\s+(?:cinematic\s+)?push[- ]in|creeping\s+push[- ]in|slow(?:ly)?\s+zoom(?:s|ing)?(?:\s+in)?|zoom(?:s|ing)\s+in\s+slowly|static\s+(?:wide\s+|medium\s+)?shot|still\s+shot|static\s+medium)\b",
        )
        .unwrap_or_else(|e| panic!("invalid static_zoom regex: {e}"))
    })
}

fn multi_space_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s{2,}").unwrap_or_else(|e| panic!("invalid whitespace regex: {e}"))
    })
}

/// Strip leading LLM meta-intro preamble paragraphs (e.g. `"Writing your ~2,500-word..."`).
pub fn strip_rewrite_preamble(draft: &str) -> (String, Option<AuditRepair>) {
    let trimmed = draft.trim_start();
    let split = trimmed
        .split_once("\r\n\r\n")
        .or_else(|| trimmed.split_once("\n\n"));
    let Some((first_para, rest)) = split else {
        return (draft.to_string(), None);
    };
    let lower = first_para.trim().to_ascii_lowercase();
    let is_meta_intro = [
        "writing your ",
        "here is your ",
        "here's your ",
        "here is the ",
        "here's the ",
        "sure,",
        "certainly,",
        "below is ",
        "alright,",
        "okay,",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix));
    if !is_meta_intro || rest.trim().is_empty() {
        return (draft.to_string(), None);
    }
    (
        rest.trim_start().to_string(),
        Some(AuditRepair {
            rule_id: "AUDIT-REWRITE-PREAMBLE".to_string(),
            scene_number: None,
            field: "script_draft".to_string(),
            action: "Stripped leading LLM meta-intro preamble paragraph".to_string(),
        }),
    )
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn i64_of(v: &Value, key: &str) -> Option<i64> {
    v.get(key)
        .and_then(|val| val.as_i64().or_else(|| val.as_f64().map(|f| f as i64)))
}

fn f64_of(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|f| f.is_finite())
}

fn warn_finding(
    rule_id: &str,
    stage: &str,
    message: String,
    episode_id: &str,
    scene_number: Option<i64>,
) -> Finding {
    let mut evidence = std::collections::BTreeMap::new();
    evidence.insert("stage".to_string(), json!(stage));
    evidence.insert("episode_id".to_string(), json!(episode_id));
    if let Some(sn) = scene_number {
        evidence.insert("scene_number".to_string(), json!(sn));
    }
    Finding {
        rule_id: rule_id.to_string(),
        severity: "warn".to_string(),
        message,
        evidence,
    }
}

/// Load `RuleSet` from `config_dir` (gracefully returns empty rule set if files are absent).
pub fn load_stage_rule_set(config_dir: Option<&Path>) -> Option<RuleSet> {
    load_rule_set(config_dir).ok()
}

/// Audit `rewrite` input (`source_text`) and output (`draft`).
pub fn audit_rewrite_stage(
    episode_id: &str,
    job_id: &str,
    source_text: &str,
    draft: &str,
    target_words: usize,
) -> StageAuditReport {
    audit_rewrite_stage_with_repairs(
        episode_id,
        job_id,
        source_text,
        draft,
        target_words,
        Vec::new(),
    )
}

/// Audit `rewrite` input/output while preserving any upstream immutable repairs (e.g. preamble strip).
pub fn audit_rewrite_stage_with_repairs(
    episode_id: &str,
    job_id: &str,
    source_text: &str,
    draft: &str,
    target_words: usize,
    repairs: Vec<AuditRepair>,
) -> StageAuditReport {
    let mut input_findings = Vec::new();
    let mut output_findings = Vec::new();
    let src_words = source_text.split_whitespace().count();
    let draft_words = draft.split_whitespace().count();
    if src_words < 20 {
        input_findings.push(warn_finding(
            "AUDIT-REWRITE-IN-SHORT",
            "audit:rewrite_in",
            format!("Source text is very short ({src_words} words)."),
            episode_id,
            None,
        ));
    }
    if draft_words == 0 {
        output_findings.push(warn_finding(
            "AUDIT-REWRITE-OUT-EMPTY",
            "audit:rewrite_out",
            "Rewritten draft is empty.".to_string(),
            episode_id,
            None,
        ));
    } else if target_words > 0 && (draft_words as f64) < (target_words as f64) * 0.7 {
        output_findings.push(warn_finding(
            "AUDIT-REWRITE-OUT-SHORT",
            "audit:rewrite_out",
            format!("Draft word count ({draft_words}) is well below target ({target_words})."),
            episode_id,
            None,
        ));
    }
    StageAuditReport::new(
        "rewrite",
        episode_id,
        job_id,
        input_findings,
        output_findings,
        repairs,
    )
}

/// Audit and immutably repair storyboard scenes:
/// - In Mode A (`"flow"`), strip any leaked `"No person in frame."` phrase (Mode B/C only).
/// - Record structural & YAML `image_prompt` findings.
pub fn audit_and_repair_storyboard(
    episode_id: &str,
    job_id: &str,
    production_mode: &str,
    scenes: &[Value],
    rule_set: Option<&RuleSet>,
) -> (Vec<Value>, StageAuditReport) {
    let mode = production_mode.trim().to_ascii_lowercase();
    let is_mode_a = !matches!(mode.as_str(), "code" | "gemini");
    let mut input_findings = Vec::new();
    let mut output_findings = Vec::new();
    let mut repairs = Vec::new();
    let mut repaired_scenes = Vec::with_capacity(scenes.len());

    if scenes.is_empty() {
        input_findings.push(warn_finding(
            "AUDIT-SB-EMPTY",
            "audit:storyboard_out",
            "Storyboard contains zero scenes.".to_string(),
            episode_id,
            None,
        ));
    }

    for scene in scenes {
        let mut next = scene.clone();
        let num = i64_of(&next, "number");
        let narration = str_of(&next, "narration");
        let visual = str_of(&next, "visual_description");
        let mut prompt = str_of(&next, "prompt").to_string();

        if narration.is_empty() {
            output_findings.push(warn_finding(
                "AUDIT-SB-NO-NARRATION",
                "audit:storyboard_out",
                "Scene narration is empty.".to_string(),
                episode_id,
                num,
            ));
        }
        if visual.is_empty() {
            output_findings.push(warn_finding(
                "AUDIT-SB-NO-VISUAL",
                "audit:storyboard_out",
                "Scene visual_description is empty.".to_string(),
                episode_id,
                num,
            ));
        }
        if narration.split_whitespace().count() > 26 {
            output_findings.push(warn_finding(
                "AUDIT-SB-LONG-NARRATION",
                "audit:storyboard_out",
                format!(
                    "Scene narration has {} words (> 26); may exceed 10s audio budget.",
                    narration.split_whitespace().count()
                ),
                episode_id,
                num,
            ));
        }

        if is_mode_a && !prompt.is_empty() {
            if crate::cast_consistency::scene_depicts_protagonist_group(narration, visual)
                && !prompt.to_ascii_lowercase().contains("reference image")
            {
                output_findings.push(warn_finding(
                    "AUDIT-SB-MISSING-VICTOR-IN-GROUP",
                    "audit:storyboard_out",
                    "Scene depicts narrator's group without locking protagonist reference image."
                        .to_string(),
                    episode_id,
                    num,
                ));
            }
            let triggered = rule_set
                .map(|rs| {
                    !rs.evaluate(STAGE_AUDIT_IMAGE_FLOW, &json!({ "prompt": prompt }))
                        .is_empty()
                })
                .unwrap_or_else(|| prompt.to_ascii_lowercase().contains("no person in frame"));
            if triggered {
                input_findings.push(warn_finding(
                    "AUDIT-IMAGE-001-no-person-in-mode-a",
                    STAGE_AUDIT_IMAGE_FLOW,
                    "Mode A prompt contained 'No person in frame.' (reserved for Mode B/C background plates).".to_string(),
                    episode_id,
                    num,
                ));
                let cleaned = multi_space_re()
                    .replace_all(&no_person_clause_re().replace_all(&prompt, " "), " ")
                    .trim()
                    .to_string();
                prompt = cleaned;
                if let Some(obj) = next.as_object_mut() {
                    obj.insert("prompt".to_string(), json!(prompt));
                }
                repairs.push(AuditRepair {
                    rule_id: "AUDIT-IMAGE-001-no-person-in-mode-a".to_string(),
                    scene_number: num,
                    field: "prompt".to_string(),
                    action: "Removed 'No person in frame.' clause for Mode A scene".to_string(),
                });
            }
        }

        if let Some(rs) = rule_set {
            if !prompt.is_empty() {
                for err in validate_image_prompt_with_rules(&prompt, rs) {
                    output_findings.push(warn_finding(
                        "AUDIT-SB-IMAGE-RULE",
                        "audit:storyboard_out",
                        err,
                        episode_id,
                        num,
                    ));
                }
            }
        }
        repaired_scenes.push(next);
    }

    let report = StageAuditReport::new(
        "storyboard",
        episode_id,
        job_id,
        input_findings,
        output_findings,
        repairs,
    );
    (repaired_scenes, report)
}

/// Audit & repair `motion_prompt` (strips embedded voiceover/speech cues) and verify generated
/// starting frames on disk via `validate_generated_image`.
pub fn audit_and_repair_assets(
    episode_id: &str,
    job_id: &str,
    scenes: &[Value],
    rule_set: Option<&RuleSet>,
    reference_path: Option<&Path>,
) -> (Vec<Value>, StageAuditReport) {
    let mut input_findings = Vec::new();
    let mut output_findings = Vec::new();
    let mut repairs = Vec::new();
    let mut repaired_scenes = Vec::with_capacity(scenes.len());

    for scene in scenes {
        let mut next = scene.clone();
        let num = i64_of(&next, "number");
        let mut motion = str_of(&next, "motion_prompt").to_string();

        if !motion.is_empty() {
            let speech_hits: Vec<Finding> = rule_set
                .map(|rs| rs.evaluate(STAGE_AUDIT_MOTION, &json!({ "motion_prompt": motion })))
                .unwrap_or_default();
            let fallback_hit = speech_hits.is_empty() && speech_token_clause_re().is_match(&motion);
            if !speech_hits.is_empty() || fallback_hit {
                input_findings.extend(if !speech_hits.is_empty() {
                    speech_hits
                } else {
                    vec![warn_finding(
                        "AUDIT-MOTION-001-no-embedded-speech",
                        STAGE_AUDIT_MOTION,
                        "Motion prompt requests embedded speech/voiceover; video audio must be ambient only.".to_string(),
                        episode_id,
                        num,
                    )]
                });
                let without_quoted = quoted_speech_clause_re().replace_all(&motion, "");
                let stripped =
                    speech_token_clause_re().replace_all(&without_quoted, "ambient sound");
                let mut cleaned = multi_space_re()
                    .replace_all(&stripped, " ")
                    .trim()
                    .trim_end_matches('.')
                    .to_string();
                if !cleaned.to_ascii_lowercase().contains("no speech") {
                    cleaned.push_str(". ");
                    cleaned.push_str(DEFAULT_AMBIENT_SUFFIX);
                } else {
                    cleaned.push('.');
                }
                motion = cleaned;
                if let Some(obj) = next.as_object_mut() {
                    obj.insert("motion_prompt".to_string(), json!(motion));
                }
                repairs.push(AuditRepair {
                    rule_id: "AUDIT-MOTION-001-no-embedded-speech".to_string(),
                    scene_number: num,
                    field: "motion_prompt".to_string(),
                    action:
                        "Stripped embedded speech/voiceover cues and enforced ambient-only audio"
                            .to_string(),
                });
            }

            let action_hits: Vec<Finding> = rule_set
                .map(|rs| {
                    rs.evaluate(
                        STAGE_AUDIT_MOTION_ACTION,
                        &json!({ "motion_prompt": motion }),
                    )
                })
                .unwrap_or_default();
            let fallback_static =
                action_hits.is_empty() && static_zoom_clause_re().is_match(&motion);
            if !action_hits.is_empty() || fallback_static {
                input_findings.extend(if !action_hits.is_empty() {
                    action_hits
                } else {
                    vec![warn_finding(
                        "AUDIT-MOTION-002-static-zoom-only",
                        STAGE_AUDIT_MOTION_ACTION,
                        "Motion prompt relies on passive static/zoom framing instead of action-driven camera motion.".to_string(),
                        episode_id,
                        num,
                    )]
                });
                let replaced =
                    static_zoom_clause_re().replace_all(&motion, ACTIVE_CAMERA_REPLACEMENT);
                let cleaned = multi_space_re()
                    .replace_all(&replaced, " ")
                    .trim()
                    .to_string();
                motion = cleaned;
                if let Some(obj) = next.as_object_mut() {
                    obj.insert("motion_prompt".to_string(), json!(motion));
                }
                repairs.push(AuditRepair {
                    rule_id: "AUDIT-MOTION-002-static-zoom-only".to_string(),
                    scene_number: num,
                    field: "motion_prompt".to_string(),
                    action: "Replaced passive static/zoom phrasing with action-driven tracking camera direction".to_string(),
                });
            }
        }

        let frame_path_str = {
            let sf = str_of(&next, "starting_frame_path");
            if !sf.is_empty() {
                sf
            } else {
                str_of(&next, "asset_path")
            }
        };
        if !frame_path_str.is_empty() {
            let errs = validate_generated_image(Path::new(frame_path_str), reference_path);
            for err in errs {
                output_findings.push(warn_finding(
                    "AUDIT-ASSET-FRAME",
                    "audit:assets_out",
                    err,
                    episode_id,
                    num,
                ));
            }
        }
        repaired_scenes.push(next);
    }

    let report = StageAuditReport::new(
        "assets",
        episode_id,
        job_id,
        input_findings,
        output_findings,
        repairs,
    );
    (repaired_scenes, report)
}

/// Audit `audio` stage outputs (read-only: never alters or overwrites generated audio!).
pub fn audit_audio_stage(
    episode_id: &str,
    job_id: &str,
    scenes: &[Value],
    master_path: &Path,
) -> StageAuditReport {
    let mut input_findings = Vec::new();
    let mut output_findings = Vec::new();
    let mut scene_sum_s = 0.0_f64;

    for scene in scenes {
        let num = i64_of(scene, "number");
        if str_of(scene, "narration").is_empty() {
            input_findings.push(warn_finding(
                "AUDIT-AUDIO-IN-EMPTY",
                "audit:audio_in",
                "Scene has empty narration.".to_string(),
                episode_id,
                num,
            ));
            continue;
        }
        let audio_path = str_of(scene, "audio_path");
        let dur = f64_of(scene, "audio_duration_seconds").unwrap_or(0.0);
        if audio_path.is_empty() || !Path::new(audio_path).is_file() {
            output_findings.push(warn_finding(
                "AUDIT-AUDIO-MISSING",
                "audit:audio_out",
                format!("Missing scene audio file: {audio_path}"),
                episode_id,
                num,
            ));
        } else if dur <= 0.0 {
            output_findings.push(warn_finding(
                "AUDIT-AUDIO-ZERO-DUR",
                "audit:audio_out",
                "Scene audio has zero duration.".to_string(),
                episode_id,
                num,
            ));
        } else {
            scene_sum_s += dur;
        }
    }

    if master_path.is_file() {
        if let Ok(master_dur) = clip_duration_seconds(master_path) {
            if (master_dur - scene_sum_s).abs() > 1.0 {
                output_findings.push(warn_finding(
                    "AUDIT-AUDIO-MASTER-MISMATCH",
                    "audit:audio_out",
                    format!(
                        "Master voiceover ({master_dur:.2}s) differs from active scene sum ({scene_sum_s:.2}s)."
                    ),
                    episode_id,
                    None,
                ));
            }
        }
    }

    StageAuditReport::new(
        "audio",
        episode_id,
        job_id,
        input_findings,
        output_findings,
        Vec::new(),
    )
}

/// Prepare `video` inputs respecting immutable audio duration (`target_duration_seconds` follows
/// `audio_duration_seconds.clamp(4.0, 10.0)`) and check starting-frame PNG magic bytes.
pub fn audit_and_prepare_video_inputs(
    episode_id: &str,
    job_id: &str,
    scenes: &[Value],
) -> (Vec<Value>, StageAuditReport) {
    let mut input_findings = Vec::new();
    let mut repairs = Vec::new();
    let mut repaired_scenes = Vec::with_capacity(scenes.len());

    for scene in scenes {
        let mut next = scene.clone();
        let num = i64_of(&next, "number");
        if let Some(audio_dur) = f64_of(&next, "audio_duration_seconds").filter(|&d| d > 0.0) {
            let aligned_target = audio_dur.clamp(4.0, MAX_CLIP_DURATION_SECONDS);
            let old_target = f64_of(&next, "target_duration_seconds").unwrap_or(0.0);
            if (aligned_target - old_target).abs() > 0.25 {
                if let Some(obj) = next.as_object_mut() {
                    obj.insert("target_duration_seconds".to_string(), json!(aligned_target));
                }
                repairs.push(AuditRepair {
                    rule_id: "AUDIT-VIDEO-AUDIO-FIRST".to_string(),
                    scene_number: num,
                    field: "target_duration_seconds".to_string(),
                    action: format!(
                        "Aligned video target from {old_target:.2}s to natural audio {audio_dur:.2}s (clamped {aligned_target:.2}s)"
                    ),
                });
            }
        }
        let frame = {
            let sf = str_of(&next, "starting_frame_path");
            if !sf.is_empty() {
                sf
            } else {
                str_of(&next, "asset_path")
            }
        };
        if !frame.is_empty() {
            let p = Path::new(frame);
            if p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("png"))
                .unwrap_or(false)
            {
                if let Ok(bytes) = std::fs::read(p) {
                    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                        input_findings.push(warn_finding(
                            "AUDIT-VIDEO-PNG-MAGIC",
                            "audit:video_in",
                            format!("Starting frame '{}' is not genuine PNG bytes.", p.display()),
                            episode_id,
                            num,
                        ));
                    }
                }
            }
        }
        repaired_scenes.push(next);
    }

    let report = StageAuditReport::new(
        "video",
        episode_id,
        job_id,
        input_findings,
        Vec::new(),
        repairs,
    );
    (repaired_scenes, report)
}

/// Audit rendered `video` outputs on disk (`validate_generated_video` + `<= 10.0s` cap).
pub fn audit_video_outputs(mut report: StageAuditReport, scenes: &[Value]) -> StageAuditReport {
    for scene in scenes {
        let num = i64_of(scene, "number");
        let vp = str_of(scene, "video_path");
        if vp.is_empty() {
            report.output_findings.push(warn_finding(
                "AUDIT-VIDEO-MISSING",
                "audit:video_out",
                "Scene video_path is empty.".to_string(),
                &report.episode_id,
                num,
            ));
            continue;
        }
        let p = Path::new(vp);
        for err in validate_generated_video(p) {
            report.output_findings.push(warn_finding(
                "AUDIT-VIDEO-INVALID",
                "audit:video_out",
                err,
                &report.episode_id,
                num,
            ));
        }
        if let Ok(dur) = clip_duration_seconds(p) {
            if dur > MAX_CLIP_DURATION_SECONDS + 0.5 {
                report.output_findings.push(warn_finding(
                    "AUDIT-VIDEO-DURATION-CAP",
                    "audit:video_out",
                    format!(
                        "Clip duration {dur:.2}s exceeds hard cap {MAX_CLIP_DURATION_SECONDS:.1}s."
                    ),
                    &report.episode_id,
                    num,
                ));
            }
        }
    }
    report.passed = !report
        .input_findings
        .iter()
        .chain(report.output_findings.iter())
        .any(|f| f.severity == "block");
    report
}

/// Audit final assembled master MP4 against exact untouched scene audio duration sum.
pub fn audit_assemble_stage(
    episode_id: &str,
    job_id: &str,
    master_video: &Path,
    scenes: &[Value],
) -> StageAuditReport {
    let mut output_findings = Vec::new();
    let expected_audio_s: f64 = scenes
        .iter()
        .filter_map(|s| f64_of(s, "audio_duration_seconds").filter(|&d| d > 0.0))
        .sum();
    if !master_video.is_file() {
        output_findings.push(warn_finding(
            "AUDIT-ASSEMBLE-MISSING",
            "audit:assemble_out",
            format!("Master video missing: {}", master_video.display()),
            episode_id,
            None,
        ));
    } else if expected_audio_s > 0.0 {
        if let Ok(actual_s) = clip_duration_seconds(master_video) {
            if (actual_s - expected_audio_s).abs() > 0.75 {
                output_findings.push(warn_finding(
                    "AUDIT-ASSEMBLE-AV-DELTA",
                    "audit:assemble_out",
                    format!(
                        "Master duration ({actual_s:.2}s) drifts from untouched audio sum ({expected_audio_s:.2}s)."
                    ),
                    episode_id,
                    None,
                ));
            }
        }
    }
    StageAuditReport::new(
        "assemble",
        episode_id,
        job_id,
        Vec::new(),
        output_findings,
        Vec::new(),
    )
}

/// Persist `StageAuditReport` to `<output_dir>/stage_audit.json`, `rule_findings`, and activity log.
pub fn persist_stage_audit(repo: &StudioRepository, output_dir: &Path, report: &StageAuditReport) {
    let _ = record_stage_audit(output_dir, report);
    for f in report
        .input_findings
        .iter()
        .chain(report.output_findings.iter())
    {
        let stage_name = f
            .evidence
            .get("stage")
            .and_then(Value::as_str)
            .unwrap_or(&report.stage);
        let ev = json!(f.evidence);
        let _ = repo.save_rule_finding(
            &f.rule_id,
            &f.severity,
            &f.message,
            stage_name,
            "episode",
            &report.episode_id,
            &report.job_id,
            Some(&ev),
        );
    }
    let _ = repo.add_activity(&report.episode_id, "stage_audit", &report.summary_line());
}
