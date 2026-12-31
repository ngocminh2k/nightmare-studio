//! Tập chi tiết (`/episodes/:id`) — "Tập": tiến trình, storyboard quanh scene đang làm,
//! ảnh, video, giọng đọc, QC & duyệt, chỉ số và nhật ký (mockup 02).
//!
//! Data sources (live, no hardcoded numbers):
//! - `GET /api/episodes/{id}/review`          → episode, media, acting_direction, verdict,
//!   packaging_review, checkpoints, reviews, decisions, jobs, activity, agent_tasks (30s poll)
//! - `GET /api/episodes/{id}/storyboard-view` → scene-level ảnh/video + narration (Mode A)
//! - `GET /api/control`                       → fallback header khi review lỗi + nhận diện id lạ
//!
//! Hành động: duyệt & phát hành (`POST .../reviews` gate "final" rồi `POST .../youtube/publish`),
//! tiếp tục sản xuất (`POST .../resume`), duyệt ảnh (gate "assets"), yêu cầu sửa (kèm ghi chú),
//! xoá tập (`DELETE .../episodes/{id}`).

use gloo_events::EventListener;
use serde::Serialize;
use serde_json::Value;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlElement, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement, KeyboardEvent};
use yew::prelude::*;
use yew_router::prelude::use_navigator;

use crate::api::{delete_json, post_empty_json, post_form, post_json, use_query_param, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::noir::{
    status_label, Chip, ErrorNote, LoadingNote, StatusChip,
};
use crate::format::{format_vn_int, label_for, label_for_job, quota_wait_parts};
use crate::mode_a::{
    manual_role, scene_brief, ManualTaskAck, StoryboardArtAsset, StoryboardScene, StoryboardView,
};
use crate::routes::Route;
use crate::types::{
    ActivityEntry, ControlPayload, Episode, EpisodeBrief, EpisodeMediaSummary, Job, Review,
    ReviewPayload,
};
use crate::views::channel::{
    decision_type_label, health_display, learning_summary_label, rationale_display,
    recommended_action_label, verdict_display,
};
use crate::views::episodes::mode_chip;
use crate::views::overview::{
    civil_from_days, ddmm_local, hhmm_local, humanize_blocker, local_offset_minutes,
    now_epoch_secs, parse_iso_epoch_secs, short_id,
};

// ── pure helpers (unit-tested on host) ──────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Overview,
    Storyboard,
    Images,
    Video,
    Voice,
    Qc,
}

impl Tab {
    fn slug(self) -> &'static str {
        match self {
            Self::Overview => "tongquan",
            Self::Storyboard => "storyboard",
            Self::Images => "anh",
            Self::Video => "video",
            Self::Voice => "gioongdoc",
            Self::Qc => "qc",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Tổng quan",
            Self::Storyboard => "Storyboard",
            Self::Images => "Ảnh",
            Self::Video => "Video",
            Self::Voice => "Giọng đọc",
            Self::Qc => "QC",
        }
    }

    fn from_param(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "storyboard" => Self::Storyboard,
            "anh" | "images" => Self::Images,
            "video" => Self::Video,
            "gioongdoc" | "giongdoc" | "voice" => Self::Voice,
            "qc" | "review" => Self::Qc,
            _ => Self::Overview,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SbFilter {
    All,
    MissingImage,
    MissingVideo,
    MissingAudio,
    Manual,
}

impl SbFilter {
    fn filters_for(mode: Option<&str>) -> &'static [SbFilter] {
        const MODE_A: [SbFilter; 5] = [
            SbFilter::All,
            SbFilter::MissingImage,
            SbFilter::MissingVideo,
            SbFilter::MissingAudio,
            SbFilter::Manual,
        ];
        const OTHER: [SbFilter; 4] = [
            SbFilter::All,
            SbFilter::MissingImage,
            SbFilter::MissingVideo,
            SbFilter::MissingAudio,
        ];
        if is_mode_a(mode) {
            &MODE_A
        } else {
            &OTHER
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "Tất cả",
            Self::MissingImage => "Thiếu ảnh",
            Self::MissingVideo => "Thiếu video",
            Self::MissingAudio => "Thiếu giọng",
            Self::Manual => "Cần người giúp",
        }
    }

    fn matches(self, s: &StoryboardScene) -> bool {
        match self {
            Self::All => true,
            Self::MissingImage => usable_image(s).is_none(),
            Self::MissingVideo => usable_video(s).is_none(),
            Self::MissingAudio => usable_audio(s).is_none(),
            Self::Manual => s.needs_manual,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceFilter {
    All,
    HasAudio,
    MissingAudio,
}

impl VoiceFilter {
    const ALL: [VoiceFilter; 3] = [Self::All, Self::HasAudio, Self::MissingAudio];

    fn label(self) -> &'static str {
        match self {
            Self::All => "Tất cả",
            Self::HasAudio => "Có giọng",
            Self::MissingAudio => "Thiếu giọng",
        }
    }

    fn matches(self, s: &StoryboardScene) -> bool {
        match self {
            Self::All => true,
            Self::HasAudio => usable_audio(s).is_some(),
            Self::MissingAudio => usable_audio(s).is_none(),
        }
    }
}

fn is_mode_a(mode: Option<&str>) -> bool {
    matches!(mode.unwrap_or("flow").trim().to_ascii_lowercase().as_str(), "" | "flow")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StageState {
    Done,
    Active,
    Blocked,
    Pending,
}

impl StageState {
    fn class(self) -> &'static str {
        match self {
            Self::Done => "ns-done",
            Self::Active => "ns-active",
            Self::Blocked => "ns-blocked",
            Self::Pending => "ns-pending",
        }
    }
}

/// 7 bước tiến trình của tập: Viết lời · Storyboard · Ảnh · Audio · Video · Dựng final · Đóng gói.
fn stage_steps(
    status: &str,
    blocked_reason: &str,
    sb: Option<&StoryboardView>,
    episode_scene_count: u64,
) -> Vec<(&'static str, String, StageState)> {
    use StageState::*;
    const NAMES: [&str; 7] = [
        "Viết lời",
        "Storyboard",
        "Ảnh",
        "Audio",
        "Video",
        "Dựng final",
        "Đóng gói",
    ];
    let mut states: [StageState; 7] = match status {
        "rewritten" | "script_approved" => [Done, Active, Pending, Pending, Pending, Pending, Pending],
        "awaiting_script_review" => [Done, Blocked, Pending, Pending, Pending, Pending, Pending],
        "storyboarded" => [Done, Done, Active, Pending, Pending, Pending, Pending],
        "awaiting_asset_review" => [Done, Done, Blocked, Pending, Pending, Pending, Pending],
        "assets_approved" => [Done, Done, Active, Pending, Pending, Pending, Pending],
        "assets_ready" => [Done, Done, Done, Active, Pending, Pending, Pending],
        "audio_ready" => [Done, Done, Done, Done, Active, Pending, Pending],
        "video_ready" => [Done, Done, Done, Done, Done, Active, Pending],
        "awaiting_final_review" => [Done, Done, Done, Done, Done, Done, Blocked],
        "final_approved" | "completed" => [Done, Done, Done, Done, Done, Done, Active],
        "published" => [Done, Done, Done, Done, Done, Done, Done],
        "failed" | "error" | "blocked" => [Active, Pending, Pending, Pending, Pending, Pending, Pending],
        // discovered / selected / script_ready / lạ → chưa bước nào chạy.
        _ => [Pending; 7],
    };

    let sb_ctx = sb
        .map(|v| {
            let t = v.total_scenes;
            (
                t.saturating_sub(v.missing_image_count),
                t.saturating_sub(v.missing_audio_count),
                t,
                t.saturating_sub(v.missing_video_count),
            )
        })
        .filter(|(_, _, t, _)| *t > 0);
    if let Some((img_done, _aud_done, total, vid_done)) = sb_ctx {
        if states[1] == Active {
            states[1] = Done;
        }
        if states[2] == Active {
            states[2] = if img_done == total { Done } else { Active };
        }
        if states[4] == Active {
            states[4] = if vid_done == total { Done } else { Active };
        }
    }

    let quota = quota_wait_parts(blocked_reason);
    let failure = matches!(status, "failed" | "error" | "blocked")
        || (!blocked_reason.trim().is_empty() && quota.is_none());
    let mut blocked_text = "chờ";
    if let Some((kind, _)) = quota {
        let idx = if kind == "video" { 4 } else { 2 };
        states[idx] = Blocked;
        blocked_text = "chờ quota";
    } else if failure {
        let idx = states.iter().position(|s| *s != Done).unwrap_or(6);
        states[idx] = Blocked;
        blocked_text = if matches!(status, "failed" | "error") {
            "lỗi"
        } else {
            "bị chặn"
        };
    } else if states.contains(&Blocked) {
        blocked_text = "chờ duyệt";
    }

    let scene_n = sb_ctx.map(|(_, _, t, _)| t).unwrap_or(episode_scene_count);
    let img_sub = sb_ctx.map(|(d, _, t, _)| format!("{d}/{t} ảnh"));
    let aud_sub = sb_ctx.map(|(_, a, t, _)| format!("{a}/{t} giọng"));
    let vid_sub = sb_ctx.map(|(_, _, t, d)| format!("{d}/{t} video"));
    let sub_for = |i: usize, state: StageState| -> String {
        match state {
            Blocked => blocked_text.to_string(),
            Pending => match i {
                5 => "EDL".to_string(),
                6 => "SEO".to_string(),
                _ => "chờ".to_string(),
            },
            Done => match i {
                1 if scene_n > 0 => format!("{scene_n} scene"),
                2 => img_sub.clone().unwrap_or_else(|| "xong".to_string()),
                3 => aud_sub.clone().unwrap_or_else(|| "xong".to_string()),
                4 => vid_sub.clone().unwrap_or_else(|| "xong".to_string()),
                5 => "EDL".to_string(),
                _ => "xong".to_string(),
            },
            Active => match i {
                0 => "đang viết".to_string(),
                1 => {
                    if scene_n > 0 {
                        format!("{scene_n} scene")
                    } else {
                        "đang chia".to_string()
                    }
                }
                2 => img_sub.clone().unwrap_or_else(|| "đang tạo".to_string()),
                3 => aud_sub.clone().unwrap_or_else(|| "đang tạo".to_string()),
                4 => vid_sub.clone().unwrap_or_else(|| "đang render".to_string()),
                5 => "EDL".to_string(),
                _ => "SEO".to_string(),
            },
        }
    };
    NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| (*name, sub_for(i, states[i]), states[i]))
        .collect()
}

fn usable_image(scene: &StoryboardScene) -> Option<&str> {
    scene
        .image_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty() && !scene.image_missing)
}

fn usable_character_image(scene: &StoryboardScene) -> Option<&str> {
    scene
        .character_image_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
}

fn usable_audio(scene: &StoryboardScene) -> Option<&str> {
    scene
        .audio_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty() && !scene.audio_missing)
}

fn audio_chip(scene: &StoryboardScene) -> (&'static str, &'static str) {
    if usable_audio(scene).is_some() {
        ("Giọng xong", "sage")
    } else {
        ("Chưa có giọng", "muted")
    }
}

fn resolved_master_audio<'a>(
    sb: Option<&'a StoryboardView>,
    media: Option<&'a EpisodeMediaSummary>,
) -> Option<&'a str> {
    sb.and_then(|v| v.master_audio_url.as_deref())
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .or_else(|| {
            media
                .and_then(|m| m.master_audio_url.as_deref())
                .map(str::trim)
                .filter(|u| !u.is_empty())
        })
}

fn resolved_master_video<'a>(
    sb: Option<&'a StoryboardView>,
    media: Option<&'a EpisodeMediaSummary>,
) -> Option<&'a str> {
    sb.and_then(|v| v.master_video_url.as_deref())
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .or_else(|| {
            media
                .and_then(|m| m.master_video_url.as_deref())
                .map(str::trim)
                .filter(|u| !u.is_empty())
        })
}

fn usable_video(scene: &StoryboardScene) -> Option<&str> {
    scene
        .video_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty() && !scene.video_missing)
}

/// FIX-09: chip ảnh trung thực — chỉ "Chờ duyệt ảnh" (gold) khi tập thật sự ở trạng thái
/// `awaiting_asset_review` (mở khoá panel duyệt); còn lại "Chờ ảnh" (muted), không gold giả.
fn image_chip(scene: &StoryboardScene, in_review: bool) -> (&'static str, &'static str) {
    if in_review && scene.needs_manual {
        ("Chờ duyệt ảnh", "gold")
    } else if usable_image(scene).is_some() {
        ("Ảnh xong", "sage")
    } else {
        ("Chờ ảnh", "muted")
    }
}

fn video_chip(scene: &StoryboardScene) -> (&'static str, &'static str) {
    if usable_video(scene).is_some() {
        ("Video xong", "sage")
    } else {
        ("Video chờ", "muted")
    }
}

/// FIX-20: scene cần người làm giúp khi thiếu ảnh/video hoặc đã bị đánh dấu cần giúp.
fn scene_needs_helper(scene: &StoryboardScene) -> bool {
    scene.needs_manual
        || scene.manual_task.is_some()
        || usable_image(scene).is_none()
        || usable_video(scene).is_none()
}

/// Cắt lời dẫn còn tối đa `max_chars` ký tự, dừng ở ranh giới từ, thêm "…".
fn truncate_excerpt(text: &str, max_chars: usize) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max_chars {
        return clean;
    }
    let limit = max_chars.saturating_sub(1);
    let mut out = String::new();
    let mut len = 0usize;
    for word in clean.split(' ') {
        let wlen = word.chars().count();
        let extra = if out.is_empty() { wlen } else { wlen + 1 };
        if len + extra > limit {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        len += extra;
    }
    if out.is_empty() {
        out = clean.chars().take(limit).collect();
    }
    out.push('…');
    out
}

fn scene_incomplete(s: &StoryboardScene) -> bool {
    usable_image(s).is_none() || usable_video(s).is_none()
}

fn focus_scene_number(scenes: &[StoryboardScene]) -> Option<i64> {
    scenes
        .iter()
        .find(|s| scene_incomplete(s))
        .map(|s| s.scene_number)
}

/// Các scene quanh scene chưa xong đầu tiên (hoặc `count` scene cuối nếu mọi scene đã xong).
fn pick_focus_scenes(scenes: &[StoryboardScene], count: usize) -> Vec<&StoryboardScene> {
    if scenes.is_empty() || count == 0 {
        return Vec::new();
    }
    let n = scenes.len();
    let take = count.min(n);
    let start = match scenes.iter().position(scene_incomplete) {
        Some(f) => f.saturating_sub(1).min(n - take),
        None => n - take,
    };
    scenes[start..start + take].iter().collect()
}

fn gate_label(gate: &str) -> &str {
    match gate {
        "script" => "Kịch bản",
        "assets" => "Storyboard · Ảnh",
        "final" => "Bản cuối",
        "operator_feedback" => "Góp ý vận hành",
        _ => "Cổng khác",
    }
}

fn decision_label(decision: &str) -> &str {
    match decision {
        "approved" => "Đã duyệt",
        "changes_requested" => "Yêu cầu sửa",
        _ => "Quyết định khác",
    }
}

const GATES: [&str; 3] = ["script", "assets", "final"];

/// (số cổng đã duyệt, tổng số cổng) từ lịch sử reviews.
fn gate_progress(reviews: &[Review]) -> (usize, usize) {
    let approved = GATES
        .iter()
        .filter(|g| {
            reviews
                .iter()
                .any(|r| r.gate == **g && r.decision == "approved")
        })
        .count();
    (approved, GATES.len())
}

fn pending_gates(reviews: &[Review]) -> Vec<&'static str> {
    GATES
        .iter()
        .filter(|g| {
            !reviews
                .iter()
                .any(|r| r.gate == **g && r.decision == "approved")
        })
        .map(|g| gate_label(g))
        .collect()
}

fn date_dmy(iso: &str, offset_min: i64) -> String {
    let Some(epoch) = parse_iso_epoch_secs(iso) else {
        return "—".to_string();
    };
    let days = (epoch + offset_min * 60).div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{d:02}/{m:02}/{y:04}")
}

fn time_label(iso: &str, offset_min: i64) -> String {
    let Some(epoch) = parse_iso_epoch_secs(iso) else {
        return "—".to_string();
    };
    format!("{} {}", hhmm_local(epoch, offset_min), ddmm_local(epoch, offset_min))
}

/// FIX-24: nhãn "cập nhật" duy nhất trong đầu màn chi tiết tập (`hh:mm dd/mm`, giờ địa phương).
fn updated_label(updated: &str, offset_min: i64) -> String {
    if updated.trim().is_empty() {
        return "—".to_string();
    }
    let label = time_label(updated, offset_min);
    if label == "—" {
        "—".to_string()
    } else {
        format!("cập nhật {label}")
    }
}

fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "—".to_string();
    }
    let total = secs.round() as i64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn format_cost(cost: Option<f64>) -> String {
    match cost {
        Some(c) if c.is_finite() => format!("${c:.2}"),
        _ => "—".to_string(),
    }
}

fn format_scene_duration(d: Option<f64>) -> String {
    match d {
        Some(v) if v.is_finite() && v >= 0.0 => format!("{v:.1}s"),
        _ => "—".to_string(),
    }
}

fn frame_variant(scene_number: i64) -> &'static str {
    match scene_number.rem_euclid(4) {
        0 => "ns-f2",
        1 => "ns-f3",
        2 => "ns-f4",
        _ => "ns-f5",
    }
}

fn resumable_status(status: &str) -> bool {
    matches!(status, "audio_ready" | "assets_ready" | "failed")
}

fn publishable_status(status: &str) -> bool {
    matches!(status, "awaiting_final_review" | "final_approved" | "completed")
}

/// Heuristic class for a log row: sự cố → `ns-warn`, hoàn tất → `ns-ok`.
fn log_tone(level: &str, message: &str) -> &'static str {
    let combined = format!("{level} {message}").to_lowercase();
    const WARN: [&str; 7] = ["blocked", "fail", "error", "quota", "throttle", "cancel", "unusual"];
    const OK: [&str; 8] = [
        "approved",
        "completed",
        "finished",
        "quality_gate",
        "published",
        "success",
        "ready",
        "pass",
    ];
    if WARN.iter().any(|k| combined.contains(k)) {
        "ns-warn"
    } else if OK.iter().any(|k| combined.contains(k)) {
        "ns-ok"
    } else {
        ""
    }
}

fn scope_label(scope: Option<&str>) -> &'static str {
    match scope.unwrap_or("").trim().to_lowercase().as_str() {
        "project" | "channel" | "studio" => "kênh",
        "episode" | "" => "tập",
        _ => "khác",
    }
}

fn looks_like_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn is_iso_like(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 19 && b[4] == b'-' && b[7] == b'-' && (b[10] == b'T' || b[10] == b' ')
}

fn scrub_words(s: &str) -> String {
    let mut out = s.to_string();
    for (from, to) in [
        (" episode ", " tập "),
        (" Episode ", " tập "),
        ("stage assets", "bước ảnh"),
        ("stage ", "bước "),
        (" provider", " nhà cung cấp"),
        ("Provider", "Nhà cung cấp"),
        ("(gemini_quota)", "(hết quota Gemini)"),
        ("resume", "tiếp tục"),
        ("Resume", "Tiếp tục"),
        ("scenes ", "cảnh "),
        ("scene ", "cảnh "),
        ("manual task", "người giúp xử lý"),
    ] {
        out = out.replace(from, to);
    }
    out
}

/// Rút gọn kỹ thuật trong câu tiếng Việt: UUID → 8 ký tự, ISO → `hh:mm dd/mm`, bớt từ tiếng Anh.
pub(crate) fn scrub_technical(text: &str, off: i64) -> String {
    let tokens: Vec<String> = text
        .split_whitespace()
        .map(|tok| {
            if !tok.is_ascii() {
                return tok.to_string();
            }
            let core = tok.trim_matches(|c: char| !c.is_ascii_hexdigit() && c != '-');
            if looks_like_uuid(core) {
                return tok.replacen(core, &core[..8], 1);
            }
            if is_iso_like(core) {
                if let Some(epoch) = parse_iso_epoch_secs(core) {
                    return tok.replacen(
                        core,
                        &format!("{} {}", hhmm_local(epoch, off), ddmm_local(epoch, off)),
                        1,
                    );
                }
            }
            tok.to_string()
        })
        .collect();
    scrub_words(&tokens.join(" "))
}

/// Nhãn tiếng Việt ngắn cho một dòng nhật ký kỹ thuật. Câu lạ → nhãn chung theo mức độ;
/// nội dung gốc vẫn còn trong `<details>` ở UI.
pub(crate) fn humanize_activity(level: &str, message: &str, off: i64) -> String {
    let msg = message.trim();
    let lower = msg.to_lowercase();
    if let Some(rest) = msg.strip_prefix("BLOCKED ") {
        let code = rest.split(':').next().unwrap_or(rest).trim();
        let what = match code {
            "flow_quota_wait" => "chờ quota Google Flow",
            "manual_media_required" => "thiếu ảnh nền — cần người giúp",
            "missing_scene_spec" => "thiếu mô tả cảnh",
            other => return format!("Tạm dừng: {}.", other.replace('_', " ")),
        };
        return format!("Tạm dừng: {what}.");
    }
    let mapped: Option<&str> = if lower.starts_with("video_quota_wait") {
        Some("Chờ quota Google Flow cho video.")
    } else if lower.contains("quality gate fail") {
        Some("QC chưa đạt ngưỡng 8.0.")
    } else if lower.contains("final review approved") {
        Some("Đã duyệt bản cuối.")
    } else if lower.contains("script review approved") {
        Some("Đã duyệt kịch bản.")
    } else if lower.contains("asset") && lower.contains("approved") {
        Some("Đã duyệt storyboard & ảnh.")
    } else if lower.contains("awaiting asset review") {
        Some("Storyboard & ảnh chờ bạn duyệt.")
    } else if lower.contains("script review") {
        Some("Kịch bản chờ bạn duyệt.")
    } else if (lower.contains("final review") || lower.contains("master assembled"))
        && (lower.contains("ready") || lower.contains("assembled"))
    {
        Some("Đã dựng xong bản cuối — chờ bạn duyệt.")
    } else if lower.contains("clips rendered") {
        Some("Đã render xong clip video.")
    } else if lower.contains("voiceover generated") {
        Some("Đã tạo xong giọng đọc.")
    } else if lower.contains("gemini") && lower.contains("script") && lower.contains("written") {
        Some("Đã viết kịch bản bằng Gemini.")
    } else if lower.contains("rewrite") && lower.contains("draft") {
        Some("Đã tạo bản nháp kịch bản.")
    } else if lower.contains("agent submitted script") {
        Some("Agent đã nộp kịch bản.")
    } else if lower.contains("agent submitted storyboard") {
        Some("Agent đã nộp storyboard.")
    } else if lower.contains("storyboard") && (lower.contains("created") || lower.contains("generated")) {
        Some("Đã tạo storyboard.")
    } else if lower.contains("art asset") {
        Some("Đã chuẩn bị ảnh & mô tả cảnh.")
    } else if lower.contains("starting frame") && lower.contains("generated") {
        Some("Đã tạo ảnh nền cho scene.")
    } else if lower.contains("uploaded scene image") {
        Some("Dùng ảnh scene đã tải lên.")
    } else if lower.contains("already have an image") {
        Some("Các scene đã có ảnh nền.")
    } else if lower.contains("multi-shot") && lower.contains("packed") {
        Some("Đã gom nhóm scene để render video.")
    } else if lower.contains("sliced multi-shot") {
        Some("Đã cắt clip nhóm thành từng scene.")
    } else if lower.contains("selected from source discovery") {
        Some("Đã chọn truyện từ nguồn khám phá.")
    } else if lower.contains("operator feedback") {
        Some("Đã ghi nhận góp ý vận hành.")
    } else if lower.contains("saved episode cast") {
        Some("Đã lưu dàn nhân vật của tập.")
    } else if lower.contains("compressed the long source") {
        Some("Đã rút gọn nguồn thành nhịp căng thẳng.")
    } else if lower.contains("all scene images uploaded") {
        Some("Đã có đủ ảnh scene.")
    } else if lower.contains("audit pass") {
        Some("Kiểm tra chất lượng đạt.")
    } else if lower.contains("mode c trial run") {
        Some("Chạy thử Mode C.")
    } else if lower.contains("mode c v2") {
        Some("Chạy Mode C phiên bản 2.")
    } else if lower.contains("lỗi tự phục hồi") {
        Some("Lỗi tự phục hồi tập — xem chi tiết kỹ thuật.")
    } else if lower.contains("tự phục hồi") {
        Some("Tập đã được tự phục hồi — tiếp tục sản xuất.")
    } else if lower.contains("cảnh báo: tạo gói seo") {
        Some("Cảnh báo tạo gói SEO/Thumbnail — xem chi tiết kỹ thuật.")
    } else if lower.contains("manual task") || lower.contains("manual_media") {
        Some("Có scene cần người giúp — xem chi tiết kỹ thuật.")
    } else {
        None
    };
    if let Some(label) = mapped {
        return label.to_string();
    }
    if msg.chars().any(|c| !c.is_ascii()) {
        return truncate_excerpt(&scrub_technical(msg, off), 160);
    }
    let lv = level.to_lowercase();
    if lv.contains("error") || lv.contains("fail") {
        "Có lỗi trong bước sản xuất — xem chi tiết kỹ thuật.".to_string()
    } else if lv.contains("block") || lv.contains("warn") {
        "Tạm dừng — xem chi tiết kỹ thuật.".to_string()
    } else {
        "Hoạt động hệ thống — xem chi tiết kỹ thuật.".to_string()
    }
}

fn score_value(v: &Value) -> String {
    match v.as_f64() {
        Some(n) => format!("{n:.1}"),
        None => v.to_string(),
    }
}

fn kv_row(label: &str, value: String, class: Option<&'static str>) -> Html {
    html! {
        <li>
            <span>{ label.to_string() }</span>
            <b class={classes!(class)}>{ value }</b>
        </li>
    }
}

fn frame_html(scene: &StoryboardScene) -> Html {
    if let Some(url) = usable_image(scene) {
        let char_overlay = usable_character_image(scene).map(|char_url| {
            html! {
                <img
                    class="ns-scene-char"
                    src={char_url.to_string()}
                    alt={format!("Nhân vật scene {}", scene.scene_number)}
                    loading="lazy"
                />
            }
        });
        html! {
            <div class="ns-frame ns-scene-img">
                <img
                    src={url.to_string()}
                    alt={format!("Ảnh scene {}", scene.scene_number)}
                    loading="lazy"
                />
                { char_overlay.unwrap_or_default() }
            </div>
        }
    } else {
        html! {
            <div class={classes!("ns-frame", frame_variant(scene.scene_number))}>
                <span>{ format!("scene {}", scene.scene_number) }</span>
            </div>
        }
    }
}

/// FIX-20: shared state/callbacks for the "Nhờ người làm giúp" panel on storyboard cards.
struct HelpUi {
    open_scene: Option<i64>,
    busy_key: String,
    on_help: Callback<i64>,
    on_upload: Callback<(i64, String, web_sys::File)>,
}

fn build_upload_form(role: &str, file: &web_sys::File) -> Result<web_sys::FormData, String> {
    let form = web_sys::FormData::new().map_err(|_| "Không tạo được biểu mẫu tải lên.".to_string())?;
    form.append_with_str("role", role)
        .map_err(|_| "Không đóng gói được trường role.".to_string())?;
    form.append_with_blob_and_filename("file", file, &file.name())
        .map_err(|_| "Không đóng gói được tệp.".to_string())?;
    Ok(form)
}

fn help_panel(scene: &StoryboardScene, help: &HelpUi) -> Html {
    let brief = scene_brief(&scene.image_prompt, &scene.video_prompt);
    let video_missing = usable_video(scene).is_none();
    let (role, accept) = manual_role(video_missing);
    let uploading = help.busy_key == format!("help-up:{}", scene.scene_number);
    let on_copy = {
        let brief = brief.clone();
        Callback::from(move |_: MouseEvent| {
            if let Some(win) = web_sys::window() {
                let _ = win.navigator().clipboard().write_text(&brief);
            }
        })
    };
    let on_file_change = {
        let on_upload = help.on_upload.clone();
        let role = role.to_string();
        let scene_number = scene.scene_number;
        Callback::from(move |e: Event| {
            let Some(input) = e.target_dyn_into::<HtmlInputElement>() else {
                return;
            };
            let Some(file) = input.files().and_then(|list| list.get(0)) else {
                return;
            };
            on_upload.emit((scene_number, role.clone(), file));
        })
    };
    html! {
        <div class="ns-help-panel">
            <span class="ns-eyebrow">{ "Mô tả cần làm" }</span>
            <pre class="ns-help-brief">{ brief }</pre>
            <div class="ns-actions">
                <button type="button" class="ns-btn ns-ghost ns-sm" onclick={on_copy}>
                    { "Sao chép mô tả" }
                </button>
                <label class="ns-help-file">
                    <span>{ if video_missing { "Chọn tệp video" } else { "Chọn tệp ảnh" } }</span>
                    <input
                        type="file"
                        accept={accept}
                        disabled={!help.busy_key.is_empty()}
                        aria-label={format!("Tệp {} cho scene {}", if video_missing { "video" } else { "ảnh" }, scene.scene_number)}
                        onchange={on_file_change}
                    />
                </label>
            </div>
            <p class="ns-note">
                { if uploading {
                    "Đang tải lên…"
                } else {
                    "Phần mềm vẫn tự chạy tiếp — người chỉ bơm media còn thiếu."
                }}
            </p>
        </div>
    }
}

fn scene_meta_line(scene: &StoryboardScene) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let env = scene.environment.trim();
    if !env.is_empty() {
        parts.push(env);
    }
    let subj = scene.subject.trim();
    if !subj.is_empty() {
        parts.push(subj);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn scene_card(scene: &StoryboardScene, in_review: bool, help: Option<&HelpUi>) -> Html {
    let (img_label, img_tone) = image_chip(scene, in_review);
    let (vid_label, vid_tone) = video_chip(scene);
    let (aud_label, aud_tone) = audio_chip(scene);
    let meta_line = scene_meta_line(scene);
    let audio_player = usable_audio(scene).map(|url| {
        html! {
            <audio
                class="ns-audio ns-scene-audio"
                controls={true}
                preload="none"
                src={url.to_string()}
                aria-label={format!("Giọng đọc scene {}", scene.scene_number)}
            ></audio>
        }
    });
    let helper = match help.filter(|_| scene_needs_helper(scene)) {
        Some(h) => {
            let scene_number = scene.scene_number;
            let opening = h.busy_key == format!("help:{scene_number}");
            let open = h.open_scene == Some(scene_number);
            let on_help = {
                let cb = h.on_help.clone();
                Callback::from(move |_: MouseEvent| cb.emit(scene_number))
            };
            html! {
                <>
                    <div class="ns-scene-help">
                        <button
                            type="button"
                            class="ns-btn ns-ghost ns-sm"
                            disabled={!h.busy_key.is_empty()}
                            aria-expanded={open.to_string()}
                            onclick={on_help}
                        >
                            { if opening { "Đang mở…" } else { "Nhờ người làm giúp" } }
                        </button>
                        <span class="ns-help-hint">{ "Phần mềm vẫn tự chạy tiếp." }</span>
                    </div>
                    { if open { help_panel(scene, h) } else { html! {} }}
                </>
            }
        }
        None => html! {},
    };
    html! {
        <article class="ns-card ns-scene" key={scene.scene_number}>
            { frame_html(scene) }
            <div class="ns-scene-body">
                <div class="ns-scene-top">
                    <span class="ns-scene-no">{ format!("SCENE {}", scene.scene_number) }</span>
                    <span class="ns-scene-dur">{ format_scene_duration(scene.duration_seconds) }</span>
                </div>
                { if let Some(line) = meta_line {
                    html! { <div class="ns-scene-meta">{ line }</div> }
                } else {
                    html! {}
                }}
                <p class="ns-scene-text">{ truncate_excerpt(&scene.narration, 180) }</p>
                { audio_player.unwrap_or_default() }
                <div class="ns-scene-foot">
                    <Chip tone={AttrValue::from(img_tone)}>{ img_label }</Chip>
                    <Chip tone={AttrValue::from(vid_tone)}>{ vid_label }</Chip>
                    <Chip tone={AttrValue::from(aud_tone)}>{ aud_label }</Chip>
                </div>
                { helper }
            </div>
        </article>
    }
}

fn image_tile(scene: &StoryboardScene, in_review: bool) -> Html {
    let (label, tone) = image_chip(scene, in_review);
    html! {
        <article class="ns-card ns-scene" key={scene.scene_number}>
            { frame_html(scene) }
            <div class="ns-scene-body" style="padding:8px 10px 10px">
                <div class="ns-scene-top">
                    <span class="ns-scene-no">{ format!("SCENE {}", scene.scene_number) }</span>
                    <Chip tone={AttrValue::from(tone)}>{ label }</Chip>
                </div>
            </div>
        </article>
    }
}

fn video_tile(scene: &StoryboardScene) -> Html {
    let (label, tone) = video_chip(scene);
    html! {
        <article class="ns-card ns-scene" key={scene.scene_number}>
            { if let Some(url) = usable_video(scene) {
                html! { <video class="ns-video" controls={true} preload="none" src={url.to_string()}></video> }
            } else {
                html! {
                    <div class={classes!("ns-frame", frame_variant(scene.scene_number))}>
                        <span>{ format!("scene {}", scene.scene_number) }</span>
                    </div>
                }
            }}
            <div class="ns-scene-body">
                <div class="ns-scene-top">
                    <span class="ns-scene-no">{ format!("SCENE {}", scene.scene_number) }</span>
                    <span class="ns-scene-dur">{ format_scene_duration(scene.duration_seconds) }</span>
                </div>
                <div class="ns-scene-foot">
                    <Chip tone={AttrValue::from(tone)}>{ label }</Chip>
                </div>
            </div>
        </article>
    }
}

fn storyboard_unavailable(loading: bool, err: &str) -> Html {
    if loading && err.is_empty() {
        return html! { <LoadingNote /> };
    }
    if !err.is_empty() {
        return html! { <ErrorNote message={AttrValue::from(err.to_string())} /> };
    }
    html! { <p class="ns-note">{ "Chưa có dữ liệu storyboard cho tập này." }</p> }
}

fn asset_kind_label(kind: &str) -> (&'static str, &'static str) {
    match kind.trim().to_ascii_lowercase().as_str() {
        "background" => ("Nền", "steel"),
        "character" => ("Nhân vật", "violet"),
        "prop" => ("Đạo cụ", "gold"),
        "thumbnail" => ("Ảnh bìa", "ember"),
        "qc" => ("QC", "sage"),
        _ => ("Tài sản", "muted"),
    }
}

fn art_assets_card(
    art_assets: &[StoryboardArtAsset],
    media: Option<&EpisodeMediaSummary>,
) -> Html {
    let mut extras: Vec<(&'static str, String, &str, bool)> = Vec::new();
    if let Some(m) = media {
        if let Some(u) = m.thumbnail_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            extras.push(("thumbnail", "Ảnh bìa A".to_string(), u, false));
        }
        if let Some(u) = m.backup_thumbnail_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            extras.push(("thumbnail", "Ảnh bìa B".to_string(), u, false));
        }
        for (i, u) in m.qc_frames.iter().enumerate() {
            let trimmed = u.trim();
            if !trimmed.is_empty() {
                extras.push(("qc", format!("Khung QC {}", i + 1), trimmed, false));
            }
        }
    }
    let total = extras.len() + art_assets.len();
    if total == 0 {
        return html! {};
    }
    html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-tab-bar">
                <h2 class="ns-h2">{ "Tài sản mỹ thuật & Ảnh bìa" }</h2>
                <span class="ns-eyebrow">{ format!("{} tài sản", format_vn_int(total)) }</span>
            </div>
            <div class="ns-art-grid">
                { for extras.into_iter().enumerate().map(|(i, (kind, label, url, contain))| {
                    let (klabel, ktone) = asset_kind_label(kind);
                    html! {
                        <article class="ns-card ns-art-card" key={format!("extra-{i}")}>
                            <div class={classes!("ns-art-frame", contain.then_some("ns-art-contain"))}>
                                <img src={url.to_string()} alt={label.clone()} loading="lazy" />
                            </div>
                            <div class="ns-art-cap">
                                <Chip tone={AttrValue::from(ktone)}>{ klabel }</Chip>
                                <b title={label.clone()}>{ label }</b>
                            </div>
                        </article>
                    }
                })}
                { for art_assets.iter().map(|a| {
                    let (klabel, ktone) = asset_kind_label(&a.kind);
                    let contain = matches!(a.kind.as_str(), "character" | "prop");
                    html! {
                        <article class="ns-card ns-art-card" key={a.filename.clone()}>
                            <div class={classes!("ns-art-frame", contain.then_some("ns-art-contain"))}>
                                <img src={a.image_url.clone()} alt={a.label.clone()} loading="lazy" />
                            </div>
                            <div class="ns-art-cap">
                                <Chip tone={AttrValue::from(ktone)}>{ klabel }</Chip>
                                <b title={a.filename.clone()}>{ a.label.clone() }</b>
                            </div>
                        </article>
                    }
                })}
            </div>
        </section>
    }
}

fn tab_anchor(t: Tab, active: Tab, small: Option<String>, on_pick: &Callback<Tab>) -> Html {
    let is_on = t == active;
    let onclick = {
        let on_pick = on_pick.clone();
        Callback::from(move |e: MouseEvent| {
            e.prevent_default();
            on_pick.emit(t);
        })
    };
    html! {
        <a
            href={format!("?tab={}", t.slug())}
            class={classes!(is_on.then_some("ns-on"))}
            role="tab"
            aria-selected={is_on.to_string()}
            onclick={onclick}
        >
            { t.label() }
            { if let Some(s) = small { html! { <small>{ s }</small> } } else { html! {} }}
        </a>
    }
}

fn click_of(cb: &Callback<()>) -> Callback<MouseEvent> {
    let cb = cb.clone();
    Callback::from(move |_: MouseEvent| cb.emit(()))
}

fn is_typing_target() -> bool {
    let Some(active) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
    else {
        return false;
    };
    let tag = active.tag_name().to_ascii_lowercase();
    if matches!(tag.as_str(), "input" | "textarea" | "select") {
        return true;
    }
    active
        .dyn_ref::<HtmlElement>()
        .map(|el| el.is_content_editable())
        .unwrap_or(false)
}

#[derive(Serialize)]
struct GateReviewBody {
    gate: String,
    decision: String,
    note: String,
}

#[derive(Serialize)]
struct PublishBody {
    thumbnail_variant: String,
    title_variant: String,
    privacy: &'static str,
    schedule_vn_hour: u32,
}

#[derive(Serialize)]
struct ResumeBody {
    approve_all: bool,
}

/// Bộ handle dùng chung cho các nút gửi review (QC, duyệt ảnh).
#[derive(Clone)]
struct ReviewActions {
    id: String,
    busy: UseStateHandle<String>,
    error: UseStateHandle<String>,
    notice: UseStateHandle<String>,
    refreshers: Vec<Callback<()>>,
}

impl ReviewActions {
    fn review(
        &self,
        gate: &'static str,
        decision: &'static str,
        note: Option<UseStateHandle<String>>,
        default_note: &'static str,
    ) -> Callback<()> {
        let ctx = self.clone();
        Callback::from(move |()| {
            if !ctx.busy.is_empty() {
                return;
            }
            let typed = note
                .as_ref()
                .map(|n| n.trim().to_string())
                .unwrap_or_default();
            let text = if typed.is_empty() {
                default_note.to_string()
            } else {
                typed
            };
            if decision == "changes_requested" && text.trim().is_empty() {
                ctx.error
                    .set("Vui lòng nhập ghi chú cho yêu cầu sửa.".to_string());
                return;
            }
            let id = ctx.id.clone();
            let busy = ctx.busy.clone();
            let error = ctx.error.clone();
            let notice = ctx.notice.clone();
            let refreshers = ctx.refreshers.clone();
            let body = GateReviewBody {
                gate: gate.to_string(),
                decision: decision.to_string(),
                note: text,
            };
            busy.set(format!("review:{gate}"));
            error.set(String::new());
            notice.set(String::new());
            spawn_local(async move {
                match post_json::<_, Value>(&format!("episodes/{id}/reviews"), &body).await {
                    Ok(_) => notice.set(if decision == "approved" {
                        format!("Đã duyệt: {}.", gate_label(gate))
                    } else {
                        format!("Đã gửi yêu cầu sửa: {}.", gate_label(gate))
                    }),
                    Err(err) => error.set(err),
                }
                for r in refreshers {
                    r.emit(());
                }
                busy.set(String::new());
            });
        })
    }
}

// ── component ───────────────────────────────────────────────────────────────

#[derive(Properties, PartialEq)]
pub struct EpisodeDetailProps {
    pub id: String,
}

#[function_component(EpisodeDetailView)]
pub fn episode_detail_view(props: &EpisodeDetailProps) -> Html {
    let id = props.id.clone();
    let review = use_resource::<ReviewPayload>(Some(format!("episodes/{id}/review")), Some(30_000));
    let storyboard =
        use_resource::<StoryboardView>(Some(format!("episodes/{id}/storyboard-view")), None);
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(30_000));

    let q_tab = use_query_param("tab");
    let tab = use_state(|| Tab::from_param(&q_tab));
    {
        let tab = tab.clone();
        use_effect_with(q_tab.clone(), move |q| {
            let next = Tab::from_param(q);
            if *tab != next {
                tab.set(next);
            }
        });
    }
    let active_tab = *tab;
    let sb_filter = use_state(|| SbFilter::All);
    let voice_filter = use_state(|| VoiceFilter::All);
    let note = use_state(String::new);
    let busy = use_state(String::new);
    let action_error = use_state(String::new);
    let action_notice = use_state(String::new);
    let note_ref = use_node_ref();
    let menu_open = use_state(|| false);
    let navigator = use_navigator();
    // FIX-20: "Nhờ người làm giúp" — scene đang mở panel + task id do máy chủ tạo.
    let help_scene = use_state(|| None::<i64>);
    let help_task = use_state(String::new);
    // FIX-22: biến thể ảnh bìa / tiêu đề gửi khi phát hành.
    let thumb_variant = use_state(|| "a".to_string());
    let title_variant = use_state(|| "a".to_string());
    let on_thumb_variant = {
        let thumb_variant = thumb_variant.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                thumb_variant.set(sel.value());
            }
        })
    };
    let on_title_variant = {
        let title_variant = title_variant.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                title_variant.set(sel.value());
            }
        })
    };

    let refreshers = vec![
        review.refresh.clone(),
        storyboard.refresh.clone(),
        control.refresh.clone(),
    ];
    let actions = ReviewActions {
        id: id.clone(),
        busy: busy.clone(),
        error: action_error.clone(),
        notice: action_notice.clone(),
        refreshers: refreshers.clone(),
    };
    let on_qc_approve = actions.review(
        "final",
        "approved",
        Some(note.clone()),
        "Duyệt từ màn Tập chi tiết",
    );

    // Bàn phím ở tab QC: A = duyệt, R = focus ghi chú (bỏ qua khi đang gõ trong ô nhập).
    {
        let approve = on_qc_approve.clone();
        let note_ref = note_ref.clone();
        let listen = active_tab == Tab::Qc && review.data.is_some();
        use_effect_with(listen, move |listen| {
            let listener = if *listen {
                web_sys::window()
                    .and_then(|w| w.document())
                    .map(|document| {
                        EventListener::new(&document, "keydown", move |event| {
                            let Ok(kb) = event.clone().dyn_into::<KeyboardEvent>() else {
                                return;
                            };
                            if kb.ctrl_key() || kb.meta_key() || kb.alt_key() || kb.repeat() {
                                return;
                            }
                            if is_typing_target() {
                                return;
                            }
                            match kb.key().as_str() {
                                "a" | "A" => {
                                    kb.prevent_default();
                                    approve.emit(());
                                }
                                "r" | "R" => {
                                    kb.prevent_default();
                                    if let Some(el) = note_ref.cast::<HtmlTextAreaElement>() {
                                        let _ = el.focus();
                                    }
                                }
                                _ => {}
                            }
                        })
                    })
            } else {
                None
            };
            move || drop(listener)
        });
    }

    let crumbs = html! {
        <nav class="ns-crumbs" aria-label="Đường dẫn">
            <AppLink route={Route::Channel}>{ "Kênh" }</AppLink>
            <span aria-hidden="true">{ "/" }</span>
            <AppLink route={Route::Episodes}>{ "Tập" }</AppLink>
            <span aria-hidden="true">{ "/" }</span>
            <span class="ns-crumb-cur">{ short_id(&id) }</span>
        </nav>
    };

    let brief: Option<&EpisodeBrief> = control
        .data
        .as_ref()
        .and_then(|c| c.episodes.iter().find(|e| e.id == id));
    let ep: Option<&Episode> = review.data.as_ref().map(|p| &p.episode);
    let sb_data: Option<&StoryboardView> = storyboard.data.as_ref();

    let not_found = review.data.is_none()
        && !review.error.is_empty()
        && !review.loading
        && control.data.is_some()
        && brief.is_none()
        && storyboard.data.is_none();
    if not_found {
        return html! {
            <>
                { crumbs }
                <ErrorNote message={AttrValue::from(format!("Không tìm thấy tập {}.", short_id(&id)))} />
                <div class="ns-actions">
                    <AppLink route={Route::Episodes} class="ns-btn ns-ghost">{ "← Danh sách tập" }</AppLink>
                </div>
            </>
        };
    }

    if review.data.is_none() && sb_data.is_none() && brief.is_none() {
        if review.error.is_empty() && control.error.is_empty() && (review.loading || control.loading) {
            return html! { <>{ crumbs }<LoadingNote /></> };
        }
        if !review.error.is_empty() || !control.error.is_empty() {
            let msg = if !review.error.is_empty() {
                review.error.clone()
            } else {
                control.error.clone()
            };
            return html! {
                <>
                    { crumbs }
                    <ErrorNote message={AttrValue::from(msg)} />
                    <div class="ns-actions">
                        <AppLink route={Route::Episodes} class="ns-btn ns-ghost">{ "← Danh sách tập" }</AppLink>
                    </div>
                </>
            };
        }
        return html! { <>{ crumbs }<LoadingNote /></> };
    }

    // ── derived data (fallback episode → brief → storyboard) ────────────────
    let off = local_offset_minutes();
    let title = ep
        .map(|e| e.title.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| brief.map(|b| b.title.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| format!("Tập {}", short_id(&id)));
    let status = ep
        .map(|e| e.status.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| brief.map(|b| b.status.clone()))
        .unwrap_or_default();
    // FIX-09: chỉ trạng thái này mở khoá duyệt ảnh (panel "Duyệt ảnh" ở tab Ảnh).
    let image_review = status == "awaiting_asset_review";
    let blocked = ep
        .map(|e| e.blocked_reason.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            brief
                .map(|b| b.blocked_reason.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    let mode = ep
        .and_then(|e| e.production_mode.clone())
        .filter(|m| !m.is_empty())
        .or_else(|| brief.and_then(|b| b.production_mode.clone()).filter(|m| !m.is_empty()));
    let cost = ep
        .and_then(|e| e.cost_total)
        .or_else(|| brief.map(|b| b.cost_total));
    let updated = ep
        .and_then(|e| e.updated_at.clone())
        .or_else(|| brief.map(|b| b.updated_at.clone()))
        .unwrap_or_default();
    let scene_count: u64 = sb_data
        .map(|s| s.total_scenes)
        .filter(|n| *n > 0)
        .or_else(|| {
            ep.and_then(|e| e.storyboard.as_ref())
                .map(|v| v.len() as u64)
                .filter(|n| *n > 0)
        })
        .or_else(|| brief.map(|b| b.scene_count).filter(|n| *n > 0))
        .unwrap_or(0);
    let duration = review
        .data
        .as_ref()
        .and_then(|p| p.media.as_ref())
        .and_then(|m| m.duration_seconds)
        .or_else(|| brief.and_then(|b| b.duration_seconds));
    let qc_overall = review
        .data
        .as_ref()
        .and_then(|p| p.verdict.as_ref())
        .filter(|v| v.state.as_deref() != Some("empty"))
        .and_then(|v| v.overall)
        .or_else(|| brief.and_then(|b| b.qc_overall));
    let script_words = ep
        .and_then(|e| {
            e.script_final
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(e.script_draft.as_deref())
        })
        .map(|s| s.split_whitespace().count())
        .unwrap_or(0);
    let (mode_label, mode_tone) = mode_chip(mode.as_deref());
    let human_blocker = humanize_blocker(&blocked, now_epoch_secs());
    let is_busy = !busy.is_empty();

    // ── handlers ────────────────────────────────────────────────────────────
    let on_pick = {
        let tab = tab.clone();
        Callback::from(move |t: Tab| tab.set(t))
    };
    let on_note = {
        let note = note.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(el) = e.target_dyn_into::<HtmlTextAreaElement>() {
                note.set(el.value());
            }
        })
    };

    let on_publish = {
        let id = id.clone();
        let status = status.clone();
        let title = title.clone();
        let busy = busy.clone();
        let action_error = action_error.clone();
        let action_notice = action_notice.clone();
        let refreshers = refreshers.clone();
        let thumb_variant = thumb_variant.clone();
        let title_variant = title_variant.clone();
        Callback::from(move |_: MouseEvent| {
            if !busy.is_empty() {
                return;
            }
            let needs_approve = status == "awaiting_final_review";
            let msg = if needs_approve {
                format!("Duyệt bản cuối và phát hành \"{title}\" lên YouTube (riêng tư, hẹn 17:00 giờ VN)?")
            } else {
                format!("Phát hành \"{title}\" lên YouTube (riêng tư, hẹn 17:00 giờ VN)?")
            };
            let confirmed = web_sys::window()
                .and_then(|w| w.confirm_with_message(&msg).ok())
                .unwrap_or(false);
            if !confirmed {
                return;
            }
            let id = id.clone();
            let busy = busy.clone();
            let action_error = action_error.clone();
            let action_notice = action_notice.clone();
            let refreshers = refreshers.clone();
            let thumb = (*thumb_variant).clone();
            let title_var = (*title_variant).clone();
            busy.set("publish".to_string());
            action_error.set(String::new());
            action_notice.set(String::new());
            spawn_local(async move {
                let mut err = String::new();
                let mut approved = false;
                if needs_approve {
                    let body = GateReviewBody {
                        gate: "final".to_string(),
                        decision: "approved".to_string(),
                        note: "Duyệt từ màn Tập chi tiết".to_string(),
                    };
                    match post_json::<_, Value>(&format!("episodes/{id}/reviews"), &body).await {
                        Ok(_) => approved = true,
                        Err(e) => err = e,
                    }
                }
                if err.is_empty() {
                    let body = PublishBody {
                        thumbnail_variant: thumb,
                        title_variant: title_var,
                        privacy: "private",
                        schedule_vn_hour: 17,
                    };
                    match post_json::<_, Value>(&format!("episodes/{id}/youtube/publish"), &body).await {
                        Ok(_) => {
                            action_notice.set(if approved {
                                "Đã duyệt bản cuối và gửi yêu cầu phát hành YouTube.".to_string()
                            } else {
                                "Đã gửi yêu cầu phát hành YouTube.".to_string()
                            });
                        }
                        Err(e) => err = e,
                    }
                }
                if !err.is_empty() {
                    action_error.set(err);
                }
                for r in refreshers {
                    r.emit(());
                }
                busy.set(String::new());
            });
        })
    };

    let on_resume = {
        let id = id.clone();
        let busy = busy.clone();
        let action_error = action_error.clone();
        let action_notice = action_notice.clone();
        let refreshers = refreshers.clone();
        Callback::from(move |_: MouseEvent| {
            if !busy.is_empty() {
                return;
            }
            let id = id.clone();
            let busy = busy.clone();
            let action_error = action_error.clone();
            let action_notice = action_notice.clone();
            let refreshers = refreshers.clone();
            busy.set("resume".to_string());
            action_error.set(String::new());
            action_notice.set(String::new());
            spawn_local(async move {
                match post_json::<_, Value>(
                    &format!("episodes/{id}/resume"),
                    &ResumeBody { approve_all: true },
                )
                .await
                {
                    Ok(_) => action_notice.set("Đã yêu cầu tiếp tục sản xuất.".to_string()),
                    Err(err) => action_error.set(err),
                }
                for r in refreshers {
                    r.emit(());
                }
                busy.set(String::new());
            });
        })
    };

    // FIX-20: mở task "người làm giúp" cho 1 scene (bấm lại để đóng panel).
    let on_help = {
        let id = id.clone();
        let busy = busy.clone();
        let action_error = action_error.clone();
        let action_notice = action_notice.clone();
        let help_scene = help_scene.clone();
        let help_task = help_task.clone();
        Callback::from(move |scene_number: i64| {
            if !busy.is_empty() {
                return;
            }
            if *help_scene == Some(scene_number) {
                help_scene.set(None);
                return;
            }
            let id = id.clone();
            let busy = busy.clone();
            let action_error = action_error.clone();
            let action_notice = action_notice.clone();
            let help_scene = help_scene.clone();
            let help_task = help_task.clone();
            busy.set(format!("help:{scene_number}"));
            action_error.set(String::new());
            action_notice.set(String::new());
            spawn_local(async move {
                match post_empty_json::<ManualTaskAck>(&format!(
                    "episodes/{id}/mode-a-manual/scenes/{scene_number}"
                ))
                .await
                {
                    Ok(task) if !task.id.trim().is_empty() => {
                        help_task.set(task.id);
                        help_scene.set(Some(scene_number));
                    }
                    Ok(_) => action_error.set("Máy chủ không trả mã việc cho người giúp.".to_string()),
                    Err(err) => action_error.set(err),
                }
                busy.set(String::new());
            });
        })
    };

    // FIX-20: tải tệp người giúp chọn lên task → xác nhận → làm mới storyboard.
    let on_help_upload = {
        let id = id.clone();
        let busy = busy.clone();
        let action_error = action_error.clone();
        let action_notice = action_notice.clone();
        let help_scene = help_scene.clone();
        let help_task = help_task.clone();
        let storyboard_refresh = storyboard.refresh.clone();
        Callback::from(move |(scene_number, role, file): (i64, String, web_sys::File)| {
            if !busy.is_empty() {
                return;
            }
            let task_id = (*help_task).clone();
            if task_id.is_empty() {
                return;
            }
            let id = id.clone();
            let busy = busy.clone();
            let action_error = action_error.clone();
            let action_notice = action_notice.clone();
            let help_scene = help_scene.clone();
            let help_task = help_task.clone();
            let storyboard_refresh = storyboard_refresh.clone();
            busy.set(format!("help-up:{scene_number}"));
            action_error.set(String::new());
            action_notice.set(String::new());
            spawn_local(async move {
                let form = match build_upload_form(&role, &file) {
                    Ok(form) => form,
                    Err(err) => {
                        action_error.set(err);
                        busy.set(String::new());
                        return;
                    }
                };
                let uploaded = post_form::<Value>(
                    &format!("episodes/{id}/mode-a-manual/{task_id}/upload"),
                    form,
                )
                .await;
                match uploaded {
                    Ok(_) => {
                        let _ = post_empty_json::<Value>(&format!(
                            "episodes/{id}/mode-a-manual/{task_id}/confirm"
                        ))
                        .await;
                        help_scene.set(None);
                        help_task.set(String::new());
                        action_notice.set(format!(
                            "Đã nhận media cho scene {scene_number} — phần mềm sẽ tự chạy tiếp."
                        ));
                        storyboard_refresh.emit(());
                    }
                    Err(err) => action_error.set(format!("Tải lên chưa được: {err}")),
                }
                busy.set(String::new());
            });
        })
    };

    let on_delete = {
        let id = id.clone();
        let title = title.clone();
        let busy = busy.clone();
        let action_error = action_error.clone();
        let action_notice = action_notice.clone();
        let control_refresh = control.refresh.clone();
        let navigator = navigator.clone();
        Callback::from(move |_: MouseEvent| {
            if !busy.is_empty() {
                return;
            }
            let msg = format!("Xoá vĩnh viễn tập \"{title}\"? Không thể hoàn tác.");
            let confirmed = web_sys::window()
                .and_then(|w| w.confirm_with_message(&msg).ok())
                .unwrap_or(false);
            if !confirmed {
                return;
            }
            let id = id.clone();
            let busy = busy.clone();
            let action_error = action_error.clone();
            let action_notice = action_notice.clone();
            let control_refresh = control_refresh.clone();
            let navigator = navigator.clone();
            busy.set("delete".to_string());
            action_error.set(String::new());
            action_notice.set(String::new());
            spawn_local(async move {
                match delete_json::<Value>(&format!("episodes/{id}")).await {
                    Ok(_) => {
                        control_refresh.emit(());
                        if let Some(nav) = navigator {
                            nav.push(&Route::Episodes);
                        } else {
                            action_notice.set("Đã xoá tập.".to_string());
                        }
                    }
                    Err(err) => action_error.set(err),
                }
                busy.set(String::new());
            });
        })
    };

    // ── header + tabs ───────────────────────────────────────────────────────
    let updated_chip = updated_label(&updated, off);

    let mut cta: Vec<Html> = Vec::new();
    if resumable_status(&status) {
        cta.push(html! {
            <button type="button" class="ns-btn ns-primary" disabled={is_busy} onclick={on_resume.clone()}>
                { if busy.as_str() == "resume" { "Đang gửi…" } else { "Tiếp tục sản xuất" } }
            </button>
        });
    }
    if publishable_status(&status) {
        // FIX-22: chọn biến thể ảnh bìa / tiêu đề trước khi phát hành.
        let thumb = (*thumb_variant).clone();
        let title_var = (*title_variant).clone();
        cta.push(html! {
            <select class="ns-edit-input ns-variant-select" aria-label="Biến thể ảnh bìa (A/B)" value={thumb.clone()} onchange={on_thumb_variant.clone()}>
                <option value="a" selected={thumb == "a"}>{ "Ảnh bìa A" }</option>
                <option value="b" selected={thumb == "b"}>{ "Ảnh bìa B" }</option>
            </select>
        });
        cta.push(html! {
            <select class="ns-edit-input ns-variant-select" aria-label="Biến thể tiêu đề (A/B)" value={title_var.clone()} onchange={on_title_variant.clone()}>
                <option value="a" selected={title_var == "a"}>{ "Tiêu đề A" }</option>
                <option value="b" selected={title_var == "b"}>{ "Tiêu đề B" }</option>
            </select>
        });
        cta.push(html! {
            <button type="button" class="ns-btn ns-primary" disabled={is_busy} onclick={on_publish.clone()}>
                { if busy.as_str() == "publish" { "Đang xử lý…" } else { "Duyệt & phát hành →" } }
            </button>
        });
    }
    // FIX-07: "Xoá tập" (nguy hiểm) vào menu "⋯" — không ngang hàng với nút chính.
    let toggle_menu = {
        let menu_open = menu_open.clone();
        Callback::from(move |_: MouseEvent| menu_open.set(!*menu_open))
    };
    let on_delete_item = {
        let menu_open = menu_open.clone();
        let on_delete = on_delete.clone();
        Callback::from(move |e: MouseEvent| {
            menu_open.set(false);
            on_delete.emit(e);
        })
    };
    cta.push(html! {
        <div class="ns-menu">
            <button
                type="button"
                class="ns-btn ns-ghost ns-sm ns-menu-btn"
                aria-haspopup="menu"
                aria-expanded={(*menu_open).to_string()}
                aria-label="Thao tác khác"
                disabled={is_busy}
                onclick={toggle_menu}
            >
                { "⋯" }
            </button>
            { if *menu_open {
                html! {
                    <div class="ns-menu-pop" role="menu">
                        <button type="button" class="ns-menu-item ns-danger" role="menuitem" disabled={is_busy} onclick={on_delete_item}>
                            { if busy.as_str() == "delete" { "Đang xoá…" } else { "Xoá tập" } }
                        </button>
                    </div>
                }
            } else {
                html! {}
            }}
        </div>
    });

    let head = html! {
        <div class="ns-ep-head">
            <div>
                <h1 class="ns-ep-title">{ title.clone() }</h1>
                <div class="ns-ep-chips">
                    <Chip tone={AttrValue::from(mode_tone)}>{ mode_label }</Chip>
                    <StatusChip status={AttrValue::from(status.clone())} blocked_reason={AttrValue::from(blocked.clone())} />
                    <Chip tone="muted">{ format!("{} scene", format_vn_int(scene_count as usize)) }</Chip>
                    <Chip tone="muted">{ format_cost(cost) }</Chip>
                    <Chip tone="muted">{ updated_chip }</Chip>
                </div>
            </div>
            <div class="ns-ep-cta">{ for cta }</div>
        </div>
    };

    let sb_total = sb_data.map(|s| s.total_scenes).filter(|n| *n > 0);
    let sb_video = sb_data
        .filter(|s| s.total_scenes > 0)
        .map(|s| (s.total_scenes.saturating_sub(s.missing_video_count), s.total_scenes));
    let sb_audio = sb_data
        .filter(|s| s.total_scenes > 0)
        .map(|s| (s.total_scenes.saturating_sub(s.missing_audio_count), s.total_scenes));
    let tabs_html = html! {
        <>
            <nav class="ns-tabs2" role="tablist" aria-label="Mục của tập">
                { tab_anchor(Tab::Overview, active_tab, None, &on_pick) }
                { tab_anchor(Tab::Storyboard, active_tab, sb_total.map(|n| format_vn_int(n as usize)), &on_pick) }
                { tab_anchor(Tab::Images, active_tab, sb_total.map(|n| format_vn_int(n as usize)), &on_pick) }
                { tab_anchor(Tab::Video, active_tab, sb_video.map(|(d, t)| format!("{d}/{t}")), &on_pick) }
                { tab_anchor(Tab::Voice, active_tab, sb_audio.map(|(d, t)| format!("{d}/{t}")), &on_pick) }
                { tab_anchor(Tab::Qc, active_tab, qc_overall.map(|s| format!("{s:.1}")), &on_pick) }
            </nav>
            <span class="ns-swipe-hint" aria-hidden="true">{ "vuốt ngang →" }</span>
        </>
    };

    // ── tab: Tổng quan ──────────────────────────────────────────────────────
    let mut steps = stage_steps(&status, &blocked, sb_data, scene_count);
    if script_words > 0 && steps.first().is_some_and(|s| s.2 != StageState::Pending) {
        steps[0].1 = format!("{} từ", format_vn_int(script_words));
    }
    let spine = html! {
        <>
            <div class="ns-spine-wrap">
                <ol class="ns-spine">
                    { for steps.iter().map(|(name, sub, state)| html! {
                        <li key={*name} class={classes!("ns-step", state.class())}>
                            <span class="ns-node" aria-hidden="true"></span>
                            <span class="ns-st-name">{ *name }</span>
                            <span class="ns-st-sub">{ sub.clone() }</span>
                        </li>
                    })}
                </ol>
            </div>
            <span class="ns-swipe-hint" aria-hidden="true">{ "vuốt ngang →" }</span>
        </>
    };
    let mut meta: Vec<Html> = Vec::new();
    if let Some(s) = sb_data.filter(|s| s.total_scenes > 0) {
        meta.push(html! {
            <span>
                { "Video " }
                <b>{ format!("{}/{}", s.total_scenes.saturating_sub(s.missing_video_count), s.total_scenes) }</b>
            </span>
        });
    }
    if let Some(text) = &human_blocker {
        meta.push(html! { <span class="ns-warn">{ text.clone() }</span> });
    }
    if let Some(d) = duration {
        meta.push(html! {
            <span>
                { if status == "published" { "Thời lượng " } else { "Thời lượng dự kiến " } }
                <b>{ format_duration(d) }</b>
            </span>
        });
    }
    if scene_count > 0 {
        meta.push(html! { <span><b>{ format!("{} scene", format_vn_int(scene_count as usize)) }</b></span> });
    }

    let overview_progress = html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h2 class="ns-h2">{ "Tiến trình" }</h2>
            </div>
            { spine }
            { if meta.is_empty() { html! {} } else { html! { <div class="ns-hero-meta">{ for meta }</div> } } }
        </section>
    };

    let review_media = review.data.as_ref().and_then(|p| p.media.as_ref());
    let master_audio_url = resolved_master_audio(sb_data, review_media);
    let master_video_url = resolved_master_video(sb_data, review_media);

    let overview_audio = master_audio_url.map(|url| {
        let goto_voice = {
            let on_pick = on_pick.clone();
            Callback::from(move |e: MouseEvent| {
                e.prevent_default();
                on_pick.emit(Tab::Voice);
            })
        };
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h2 class="ns-h2">{ "Nghe giọng đọc toàn tập" }</h2>
                    <a class="ns-link" href="?tab=gioongdoc" onclick={goto_voice}>{ "Mở giọng đọc từng scene →" }</a>
                </div>
                <audio
                    class="ns-audio"
                    controls={true}
                    preload="metadata"
                    src={url.to_string()}
                    aria-label="Giọng đọc toàn tập"
                ></audio>
            </section>
        }
    });

    let overview_storyboard = if let Some(sb) = sb_data {
        let picked = pick_focus_scenes(&sb.scenes, 4);
        let heading = match focus_scene_number(&sb.scenes) {
            Some(n) => format!("Storyboard · quanh scene {n}"),
            None => match (picked.first(), picked.last()) {
                (Some(a), Some(b)) => format!("Storyboard · scene {}–{}", a.scene_number, b.scene_number),
                _ => "Storyboard".to_string(),
            },
        };
        let goto_sb = {
            let on_pick = on_pick.clone();
            Callback::from(move |e: MouseEvent| {
                e.prevent_default();
                on_pick.emit(Tab::Storyboard);
            })
        };
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h2 class="ns-h2">{ heading }</h2>
                    <a class="ns-link" href="?tab=storyboard" onclick={goto_sb}>{ "Mở toàn bộ storyboard →" }</a>
                </div>
                { if picked.is_empty() {
                    html! { <p class="ns-note">{ "Chưa có scene nào trong storyboard." }</p> }
                } else {
                    html! { <div class="ns-scene-grid ns-four">{ for picked.iter().map(|s| scene_card(s, image_review, None)) }</div> }
                }}
            </section>
        }
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head"><h2 class="ns-h2">{ "Storyboard" }</h2></div>
                { storyboard_unavailable(storyboard.loading, &storyboard.error) }
            </section>
        }
    };

    // FIX-09: panel duyệt ảnh hiện bất kể có storyboard chi tiết hay không (Mode C không có scene list).
    let assets_gate: Html = if image_review {
        let on_approve = actions.review(
            "assets",
            "approved",
            Some(note.clone()),
            "Duyệt bộ ảnh từ màn Tập chi tiết",
        );
        let on_changes = actions.review("assets", "changes_requested", Some(note.clone()), "");
        let can_changes = !note.trim().is_empty() && !is_busy;
        html! {
            <section class="ns-card ns-card-pad" style="border-color: rgba(226, 166, 76, 0.4)">
                <div class="ns-section-head">
                    <h2 class="ns-h2">{ "Duyệt ảnh" }</h2>
                    <span class="ns-eyebrow">{ "cổng: Storyboard · Ảnh" }</span>
                </div>
                <p class="ns-note">
                    { "Tập đang chờ bạn duyệt bộ ảnh. Duyệt để tiếp tục tạo giọng đọc và video." }
                </p>
                <textarea
                    class="ns-note-input"
                    rows="2"
                    placeholder="Ghi chú (bắt buộc khi yêu cầu sửa)…"
                    value={(*note).clone()}
                    oninput={on_note.clone()}
                    aria-label="Ghi chú duyệt ảnh"
                ></textarea>
                <div class="ns-actions" style="margin-top:10px">
                    <button type="button" class="ns-btn ns-primary ns-sm" disabled={is_busy} onclick={click_of(&on_approve)}>
                        { "Duyệt ảnh" }
                    </button>
                    <button type="button" class="ns-btn ns-danger ns-sm" disabled={!can_changes} onclick={click_of(&on_changes)}>
                        { "Yêu cầu sửa" }
                    </button>
                </div>
            </section>
        }
    } else {
        html! {}
    };

    // ── tab: Storyboard / Ảnh / Video / Giọng đọc / QC ──────────────────────
    let help_ui = HelpUi {
        open_scene: *help_scene,
        busy_key: (*busy).clone(),
        on_help,
        on_upload: on_help_upload,
    };
    let mode_a = is_mode_a(mode.as_deref());
    let main_col: Html = match active_tab {
        Tab::Overview => html! { <>{ overview_progress }{ overview_audio.unwrap_or_default() }{ overview_storyboard }</> },
        Tab::Storyboard => match sb_data {
            None => html! {
                <section class="ns-card ns-card-pad">
                    <div class="ns-section-head"><h2 class="ns-h2">{ "Storyboard" }</h2></div>
                    { storyboard_unavailable(storyboard.loading, &storyboard.error) }
                </section>
            },
            Some(sb) => {
                let filters = SbFilter::filters_for(mode.as_deref());
                let filter = if filters.contains(&*sb_filter) {
                    *sb_filter
                } else {
                    SbFilter::All
                };
                let filtered: Vec<&StoryboardScene> =
                    sb.scenes.iter().filter(|s| filter.matches(s)).collect();
                let count_text = format!(
                    "Hiển thị {} / {} scene",
                    format_vn_int(filtered.len()),
                    format_vn_int(sb.total_scenes as usize)
                );
                let filters_html = html! {
                    <div class="ns-seg" role="group" aria-label="Lọc scene">
                        { for filters.iter().map(|f| {
                            let on = filter == *f;
                            let onclick = {
                                let sb_filter = sb_filter.clone();
                                let f = *f;
                                Callback::from(move |_: MouseEvent| sb_filter.set(f))
                            };
                            html! {
                                <button
                                    key={f.label()}
                                    type="button"
                                    class={classes!(on.then_some("ns-on"))}
                                    aria-pressed={on.to_string()}
                                    onclick={onclick}
                                >
                                    { f.label() }
                                </button>
                            }
                        })}
                    </div>
                };
                let help_opt = mode_a.then_some(&help_ui);
                html! {
                    <section class="ns-card ns-card-pad">
                        <div class="ns-tab-bar">
                            <span class="ns-eyebrow">{ count_text }</span>
                            { filters_html }
                        </div>
                        { if filtered.is_empty() {
                            html! {
                                <div class="ns-empty">
                                    <strong>{ "Không có scene nào khớp bộ lọc" }</strong>
                                    <p>{ "Chọn bộ lọc khác để xem toàn bộ storyboard." }</p>
                                </div>
                            }
                        } else {
                            html! { <div class="ns-scene-grid">{ for filtered.iter().map(|s| scene_card(s, image_review, help_opt)) }</div> }
                        }}
                    </section>
                }
            }
        },
        Tab::Images => match sb_data {
            None => html! {
                <>
                    { assets_gate.clone() }
                    <section class="ns-card ns-card-pad">
                        <div class="ns-section-head"><h2 class="ns-h2">{ "Ảnh" }</h2></div>
                        { storyboard_unavailable(storyboard.loading, &storyboard.error) }
                    </section>
                    { art_assets_card(&[], review_media) }
                </>
            },
            Some(sb) => {
                let done = sb.total_scenes.saturating_sub(sb.missing_image_count);
                let stats = format!(
                    "{}/{} ảnh · {} thiếu",
                    format_vn_int(done as usize),
                    format_vn_int(sb.total_scenes as usize),
                    format_vn_int(sb.missing_image_count as usize)
                );
                html! {
                    <>
                        { assets_gate.clone() }
                        <section class="ns-card ns-card-pad">
                            <div class="ns-tab-bar">
                                <span class="ns-eyebrow">{ stats }</span>
                            </div>
                            { if !image_review && !sb.scenes.is_empty() {
                                html! {
                                    <p class="ns-note ns-change-hint">
                                        { "Chưa tới bước duyệt ảnh — nút duyệt chỉ mở khi tập chuyển sang trạng thái chờ duyệt ảnh." }
                                    </p>
                                }
                            } else {
                                html! {}
                            }}
                            { if sb.scenes.is_empty() {
                                html! { <p class="ns-note">{ "Chưa có scene nào trong storyboard." }</p> }
                            } else {
                                html! { <div class="ns-scene-grid ns-four">{ for sb.scenes.iter().map(|s| image_tile(s, image_review)) }</div> }
                            }}
                        </section>
                        { art_assets_card(&sb.art_assets, review_media) }
                    </>
                }
            }
        },
        Tab::Video => {
            let master_card = master_video_url.map(|url| {
                html! {
                    <section class="ns-card ns-card-pad">
                        <div class="ns-tab-bar">
                            <h2 class="ns-h2">{ "Video tổng (Master)" }</h2>
                        </div>
                        <video class="ns-video-full" controls={true} preload="metadata" src={url.to_string()}></video>
                    </section>
                }
            });
            let clips_card = match sb_data {
                None => html! {
                    <section class="ns-card ns-card-pad">
                        <div class="ns-section-head"><h2 class="ns-h2">{ "Clip từng scene" }</h2></div>
                        { storyboard_unavailable(storyboard.loading, &storyboard.error) }
                    </section>
                },
                Some(sb) => {
                    let done = sb.total_scenes.saturating_sub(sb.missing_video_count);
                    let stats = format!(
                        "{}/{} video · {} thiếu",
                        format_vn_int(done as usize),
                        format_vn_int(sb.total_scenes as usize),
                        format_vn_int(sb.missing_video_count as usize)
                    );
                    html! {
                        <section class="ns-card ns-card-pad">
                            <div class="ns-tab-bar">
                                <h2 class="ns-h2">{ "Clip từng scene" }</h2>
                                <span class="ns-eyebrow">{ stats }</span>
                            </div>
                            { if sb.scenes.is_empty() {
                                html! { <p class="ns-note">{ "Chưa có scene nào trong storyboard." }</p> }
                            } else {
                                html! { <div class="ns-scene-grid">{ for sb.scenes.iter().map(video_tile) }</div> }
                            }}
                        </section>
                    }
                }
            };
            html! { <>{ master_card.unwrap_or_default() }{ clips_card }</> }
        }
        Tab::Voice => {
            let ad = review.data.as_ref().and_then(|p| p.acting_direction.as_ref());
            let mut kv: Vec<Html> = Vec::new();
            let mut scene_listed = false;
            if let Some(sb) = sb_data.filter(|s| s.total_scenes > 0) {
                let aud_done = sb.total_scenes.saturating_sub(sb.missing_audio_count);
                kv.push(kv_row(
                    "Độ phủ giọng đọc",
                    format!(
                        "{}/{} scene",
                        format_vn_int(aud_done as usize),
                        format_vn_int(sb.total_scenes as usize)
                    ),
                    Some(if sb.missing_audio_count == 0 { "ns-good" } else { "ns-warn" }),
                ));
                scene_listed = true;
            }
            if let Some(ad) = ad {
                if !ad.summary.trim().is_empty() {
                    kv.push(kv_row("Tóm tắt diễn xuất", ad.summary.trim().to_string(), None));
                }
                if !scene_listed && ad.scene_count > 0 {
                    kv.push(kv_row("Số scene", format_vn_int(ad.scene_count as usize), None));
                    scene_listed = true;
                }
                if !ad.rig_counts.is_empty() {
                    let mut rigs: Vec<(&String, &u64)> = ad.rig_counts.iter().collect();
                    rigs.sort_by(|a, b| a.0.cmp(b.0));
                    let joined = rigs
                        .iter()
                        .map(|(k, v)| format!("{k} ×{v}"))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    kv.push(kv_row("Rig", joined, None));
                }
            }
            if let Some(d) = duration {
                kv.push(kv_row("Thời lượng", format_duration(d), None));
            }
            if !scene_listed && scene_count > 0 {
                kv.push(kv_row("Số scene", format_vn_int(scene_count as usize), None));
            }
            kv.push(kv_row("Trạng thái", status_label(&status), None));
            if let Some(url) = review_media
                .and_then(|m| m.youtube.as_ref())
                .and_then(|y| y.watch_url.as_deref())
                .filter(|u| !u.trim().is_empty())
            {
                kv.push(html! {
                    <li>
                        <span>{ "YouTube" }</span>
                        <a class="ns-link" href={url.to_string()} target="_blank" rel="noopener noreferrer">
                            { "Xem video ↗" }
                        </a>
                    </li>
                });
            }

            let has_any_scene_audio = sb_data
                .is_some_and(|sb| sb.scenes.iter().any(|s| usable_audio(s).is_some()));

            let master_voice_card = html! {
                <section class="ns-card ns-card-pad">
                    <div class="ns-section-head">
                        <h2 class="ns-h2">{ "Giọng đọc toàn tập" }</h2>
                    </div>
                    { if let Some(url) = master_audio_url {
                        html! {
                            <audio
                                class="ns-audio"
                                controls={true}
                                preload="metadata"
                                src={url.to_string()}
                                aria-label="Giọng đọc toàn tập"
                                style="margin-bottom:12px"
                            ></audio>
                        }
                    } else if has_any_scene_audio {
                        html! {
                            <p class="ns-note">{ "Chưa có tệp giọng đọc gộp — nghe trực tiếp từng scene bên dưới." }</p>
                        }
                    } else {
                        html! {
                            <p class="ns-note">{ "Chưa có tệp giọng đọc cho tập này." }</p>
                        }
                    }}
                    <ul class="ns-kv">{ for kv }</ul>
                </section>
            };

            let scene_voice_card = match sb_data.filter(|sb| !sb.scenes.is_empty()) {
                None => html! {},
                Some(sb) => {
                    let vf = *voice_filter;
                    let filtered: Vec<&StoryboardScene> =
                        sb.scenes.iter().filter(|s| vf.matches(s)).collect();
                    let count_text = format!(
                        "Hiển thị {} / {} scene",
                        format_vn_int(filtered.len()),
                        format_vn_int(sb.total_scenes as usize)
                    );
                    let vfilters_html = html! {
                        <div class="ns-seg" role="group" aria-label="Lọc giọng đọc">
                            { for VoiceFilter::ALL.iter().map(|f| {
                                let on = vf == *f;
                                let onclick = {
                                    let voice_filter = voice_filter.clone();
                                    let f = *f;
                                    Callback::from(move |_: MouseEvent| voice_filter.set(f))
                                };
                                html! {
                                    <button
                                        key={f.label()}
                                        type="button"
                                        class={classes!(on.then_some("ns-on"))}
                                        aria-pressed={on.to_string()}
                                        onclick={onclick}
                                    >
                                        { f.label() }
                                    </button>
                                }
                            })}
                        </div>
                    };
                    html! {
                        <section class="ns-card ns-card-pad">
                            <div class="ns-tab-bar">
                                <h2 class="ns-h2">{ "Giọng đọc từng scene" }</h2>
                                <div class="ns-head-right">
                                    <span class="ns-eyebrow">{ count_text }</span>
                                    { vfilters_html }
                                </div>
                            </div>
                            { if filtered.is_empty() {
                                html! {
                                    <div class="ns-empty">
                                        <strong>{ "Không có scene nào khớp bộ lọc" }</strong>
                                        <p>{ "Chọn bộ lọc khác để nghe toàn bộ scene." }</p>
                                    </div>
                                }
                            } else {
                                html! {
                                    <div class="ns-voice-list">
                                        { for filtered.iter().map(|s| {
                                            let (alabel, atone) = audio_chip(s);
                                            let meta_line = scene_meta_line(s);
                                            html! {
                                                <article class="ns-voice-row" key={s.scene_number}>
                                                    <div class="ns-voice-head">
                                                        <div class="ns-head-right">
                                                            <span class="ns-scene-no">{ format!("SCENE {}", s.scene_number) }</span>
                                                            <span class="ns-scene-dur">{ format_scene_duration(s.duration_seconds) }</span>
                                                            { if let Some(line) = meta_line {
                                                                html! { <span class="ns-scene-meta">{ line }</span> }
                                                            } else {
                                                                html! {}
                                                            }}
                                                        </div>
                                                        <Chip tone={AttrValue::from(atone)}>{ alabel }</Chip>
                                                    </div>
                                                    <p class="ns-voice-text">{ s.narration.clone() }</p>
                                                    { if let Some(url) = usable_audio(s) {
                                                        html! {
                                                            <audio
                                                                class="ns-audio"
                                                                controls={true}
                                                                preload="none"
                                                                src={url.to_string()}
                                                                aria-label={format!("Nghe giọng đọc scene {}", s.scene_number)}
                                                            ></audio>
                                                        }
                                                    } else {
                                                        html! {}
                                                    }}
                                                </article>
                                            }
                                        })}
                                    </div>
                                }
                            }}
                        </section>
                    }
                }
            };

            html! { <>{ master_voice_card }{ scene_voice_card }</> }
        }
        Tab::Qc => match review.data.as_ref() {
            None => html! {
                <section class="ns-card ns-card-pad">
                    <div class="ns-section-head"><h2 class="ns-h2">{ "QC & duyệt" }</h2></div>
                    { if review.loading {
                        html! { <LoadingNote /> }
                    } else if !review.error.is_empty() {
                        html! { <ErrorNote message={AttrValue::from(review.error.clone())} /> }
                    } else {
                        html! { <p class="ns-note">{ "Chưa có dữ liệu QC cho tập này." }</p> }
                    }}
                </section>
            },
            Some(payload) => {
                let verdict = payload
                    .verdict
                    .as_ref()
                    .filter(|v| v.state.as_deref() != Some("empty"));
                let overall = verdict.and_then(|v| v.overall);
                let (gates_done, gates_total) = gate_progress(&payload.reviews);
                let pending = pending_gates(&payload.reviews);
                let mut scores_v: Vec<(&String, &Value)> = verdict
                    .and_then(|v| v.scores.as_ref())
                    .map(|m| m.iter().collect())
                    .unwrap_or_default();
                scores_v.sort_by(|a, b| a.0.cmp(b.0));

                let verdict_card = html! {
                    <section class="ns-card ns-card-pad">
                        <div class="ns-section-head">
                            <h2 class="ns-h2">{ "QC & duyệt" }</h2>
                            <span class="ns-eyebrow">{ format!("Cổng đã duyệt {gates_done}/{gates_total}") }</span>
                        </div>
                        { if let Some(score) = overall {
                            let pass = score >= 8.0;
                            let vlabel = verdict
                                .and_then(|v| v.verdict.as_deref())
                                .filter(|s| !s.trim().is_empty())
                                .map(|s| verdict_display(s).0.to_string())
                                .unwrap_or_else(|| if pass { "Đạt".to_string() } else { "Không đạt".to_string() });
                            html! {
                                <>
                                    <div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap">
                                        <span class="ns-qc-score">{ format!("{score:.1}") }<small>{ "/10" }</small></span>
                                        <Chip tone={AttrValue::from(if pass { "sage" } else { "ember" })} dot={true}>
                                            { format!("{vlabel} · ngưỡng 8.0") }
                                        </Chip>
                                    </div>
                                    { if scores_v.is_empty() {
                                        html! {}
                                    } else {
                                        html! {
                                            <ul class="ns-kv" style="margin-top:10px">
                                                { for scores_v.iter().map(|(k, v)| kv_row(k.as_str(), score_value(v), None)) }
                                            </ul>
                                        }
                                    }}
                                    { if let Some(f) = verdict.and_then(|v| v.failing_scenes.as_ref()).filter(|f| !f.is_empty()) {
                                        html! { <p class="ns-note" style="margin-top:10px">{ format!("Scene chưa đạt: {} scene", f.len()) }</p> }
                                    } else {
                                        html! {}
                                    }}
                                </>
                            }
                        } else {
                            html! { <p class="ns-note">{ "Chưa có điểm QC cho tập này. Bạn vẫn có thể duyệt hoặc yêu cầu sửa bên dưới." }</p> }
                        }}
                        { if pending.is_empty() {
                            html! {}
                        } else {
                            html! { <p class="ns-note">{ format!("Cổng còn thiếu duyệt: {}", pending.join(", ")) }</p> }
                        }}
                        <div class="ns-qc-actions">
                            <textarea
                                ref={note_ref.clone()}
                                class="ns-note-input"
                                rows="2"
                                placeholder="Ghi chú — bắt buộc khi yêu cầu sửa"
                                value={(*note).clone()}
                                oninput={on_note.clone()}
                                aria-label="Ghi chú duyệt QC"
                            ></textarea>
                            <button type="button" class="ns-btn ns-primary" disabled={is_busy} onclick={click_of(&on_qc_approve)}>
                                { "Duyệt" }
                            </button>
                            <button
                                type="button"
                                class="ns-btn ns-danger"
                                disabled={note.trim().is_empty() || is_busy}
                                onclick={click_of(&actions.review("final", "changes_requested", Some(note.clone()), ""))}
                            >
                                { "Yêu cầu sửa" }
                            </button>
                            <span class="ns-eyebrow">{ "Phím tắt: A duyệt · R nhập ghi chú" }</span>
                        </div>
                    </section>
                };

                let packaging_card = match payload.packaging_review.as_ref() {
                    Some(p) => {
                        let violations = p.violations.as_deref().unwrap_or(&[]);
                        let warnings = p.warnings.as_deref().unwrap_or(&[]);
                        html! {
                            <section class="ns-card ns-card-pad">
                                <div class="ns-section-head">
                                    <h2 class="ns-h2">{ "Đóng gói · SEO" }</h2>
                                    <Chip tone={AttrValue::from(verdict_display(&p.verdict).1)}>
                                        { format!("{} · {:.1}/10", verdict_display(&p.verdict).0, p.score) }
                                    </Chip>
                                </div>
                                { if p.critique_notes.trim().is_empty() {
                                    html! {}
                                } else {
                                    html! { <p class="ns-note">{ p.critique_notes.clone() }</p> }
                                }}
                                { if violations.is_empty() {
                                    html! {}
                                } else {
                                    html! {
                                        <ul class="ns-log">
                                            { for violations.iter().map(|v| html! {
                                                <li key={v.code.clone()} class="ns-warn">
                                                    <b>{ v.code.clone() }</b>{ " — " }{ v.message.clone() }
                                                </li>
                                            })}
                                        </ul>
                                    }
                                }}
                                { if warnings.is_empty() {
                                    html! {}
                                } else {
                                    html! {
                                        <ul class="ns-log" style="margin-top:10px">
                                            { for warnings.iter().map(|w| html! {
                                                <li><b>{ "Cảnh báo" }</b>{ " — " }{ w.clone() }</li>
                                            })}
                                        </ul>
                                    }
                                }}
                            </section>
                        }
                    }
                    None => html! {},
                };

                let checkpoints_card = match payload.checkpoints.as_deref().filter(|c| !c.is_empty()) {
                    Some(list) => html! {
                        <section class="ns-card ns-card-pad">
                            <div class="ns-section-head">
                                <h2 class="ns-h2">{ "Mốc kiểm tra sau khi đăng" }</h2>
                                <span class="ns-eyebrow">{ format!("{} mốc", list.len()) }</span>
                            </div>
                            <ul class="ns-log">
                                { for list.iter().map(|c| {
                                    let mut parts: Vec<String> = Vec::new();
                                    if let Some(h) = c.diagnosis.health.as_deref().filter(|s| !s.trim().is_empty()) {
                                        parts.push(format!("Sức khoẻ: {}", health_display(Some(h)).0));
                                    }
                                    if let Some(a) = c.diagnosis.recommended_action.as_deref().map(recommended_action_label).filter(|s| !s.is_empty()) {
                                        parts.push(format!("Đề xuất: {a}"));
                                    }
                                    if let Some(l) = c.diagnosis.learning_summary.as_deref().map(learning_summary_label).filter(|s| !s.is_empty()) {
                                        parts.push(format!("Bài học: {l}"));
                                    }
                                    let detail = if parts.is_empty() { "Chưa có chẩn đoán.".to_string() } else { parts.join(" · ") };
                                    html! {
                                        <li key={c.id.clone()}>
                                            <time>{ format!("+{}h · {}", c.checkpoint_hours, date_dmy(&c.captured_at, off)) }</time>
                                            { detail }
                                        </li>
                                    }
                                })}
                            </ul>
                        </section>
                    },
                    None => html! {},
                };

                let mut reviews_sorted: Vec<&Review> = payload.reviews.iter().collect();
                reviews_sorted.sort_by_key(|r| {
                    std::cmp::Reverse(parse_iso_epoch_secs(&r.created_at).unwrap_or(i64::MIN))
                });
                let reviews_card = html! {
                    <section class="ns-card ns-card-pad">
                        <div class="ns-section-head">
                            <h2 class="ns-h2">{ "Lịch sử duyệt" }</h2>
                            <span class="ns-eyebrow">{ format!("{} lượt", reviews_sorted.len()) }</span>
                        </div>
                        { if reviews_sorted.is_empty() {
                            html! { <p class="ns-note">{ "Chưa có lượt duyệt nào." }</p> }
                        } else {
                            html! {
                                <ul class="ns-log">
                                    { for reviews_sorted.iter().take(15).map(|r| html! {
                                        <li key={r.id.clone()} class={if r.decision == "approved" { "ns-ok" } else { "ns-warn" }}>
                                            <time>{ format!("{} · {}", time_label(&r.created_at, off), gate_label(&r.gate)) }</time>
                                            <b>{ decision_label(&r.decision) }</b>
                                            { if r.note.trim().is_empty() { String::new() } else { format!(" — {}", r.note.trim()) } }
                                        </li>
                                    })}
                                </ul>
                            }
                        }}
                    </section>
                };

                let decisions_card = if payload.decisions.is_empty() {
                    html! {}
                } else {
                    html! {
                        <section class="ns-card ns-card-pad">
                            <div class="ns-section-head">
                                <h2 class="ns-h2">{ "Quyết định" }</h2>
                                <span class="ns-eyebrow">{ format!("{} mục", payload.decisions.len()) }</span>
                            </div>
                            <ul class="ns-log">
                                { for payload.decisions.iter().take(10).map(|d| {
                                    let (rationale, raw_detail) = rationale_display(&d.rationale);
                                    html! {
                                        <li key={d.id.clone()}>
                                            <time>{ format!("{} · {}", date_dmy(&d.created_at, off), scope_label(d.scope.as_deref())) }</time>
                                            <b>{ decision_type_label(&d.decision_type) }</b>
                                            { if rationale.is_empty() { String::new() } else { format!(" — {rationale}") } }
                                            { if let Some(raw) = raw_detail {
                                                html! {
                                                    <details class="ns-details">
                                                        <summary>{ "Chi tiết kỹ thuật" }</summary>
                                                        <p class="ns-details-body">{ raw }</p>
                                                    </details>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                        </li>
                                    }
                                })}
                            </ul>
                        </section>
                    }
                };

                let tasks_card = match payload.agent_tasks.as_deref().filter(|t| !t.is_empty()) {
                    Some(list) => html! {
                        <section class="ns-card ns-card-pad">
                            <div class="ns-section-head">
                                <h2 class="ns-h2">{ "Việc của agent" }</h2>
                                <span class="ns-eyebrow">{ format!("{} việc", list.len()) }</span>
                            </div>
                            <ul class="ns-log">
                                { for list.iter().take(12).map(|t| html! {
                                    <li key={t.id.clone()}>
                                        <time>{ format!("{} · {}", date_dmy(&t.updated_at, off), label_for(Some(&t.role))) }</time>
                                        <b>{ label_for(Some(&t.kind)) }</b>{ " — " }{ label_for(Some(&t.status)) }
                                    </li>
                                })}
                            </ul>
                        </section>
                    },
                    None => html! {},
                };

                html! {
                    <>
                        { verdict_card }
                        { packaging_card }
                        { checkpoints_card }
                        { reviews_card }
                        { decisions_card }
                        { tasks_card }
                    </>
                }
            }
        },
    };

    // ── right column: Chỉ số + Nhật ký ──────────────────────────────────────
    // (thời gian, nhãn tiếng Việt, tone, nội dung kỹ thuật gốc nếu khác nhãn)
    let mut log_rows: Vec<(String, String, &'static str, Option<String>)> = Vec::new();
    if let Some(p) = review.data.as_ref() {
        let mut acts: Vec<&ActivityEntry> = p.activity.iter().collect();
        acts.sort_by_key(|a| {
            std::cmp::Reverse(parse_iso_epoch_secs(&a.created_at).unwrap_or(i64::MIN))
        });
        for a in acts.into_iter().take(5) {
            let raw = a.message.trim();
            let label = humanize_activity(&a.level, raw, off);
            let detail = if raw != label { Some(raw.to_string()) } else { None };
            log_rows.push((
                time_label(&a.created_at, off),
                label,
                log_tone(&a.level, &a.message),
                detail,
            ));
        }
        if log_rows.is_empty() {
            let mut jobs: Vec<&Job> = p.jobs.iter().collect();
            jobs.sort_by_key(|j| {
                std::cmp::Reverse(
                    j.created_at
                        .as_deref()
                        .and_then(parse_iso_epoch_secs)
                        .unwrap_or(i64::MIN),
                )
            });
            for j in jobs.into_iter().take(5) {
                let when = j
                    .created_at
                    .as_deref()
                    .map(|c| time_label(c, off))
                    .unwrap_or_else(|| "—".to_string());
                let mut msg = format!(
                    "{} · {}",
                    label_for_job(Some(&j.kind)),
                    label_for(Some(&j.status))
                );
                if let Some(p) = j.progress.filter(|p| p.is_finite()) {
                    msg.push_str(&format!(" · {:.0}%", p));
                }
                log_rows.push((when, msg, log_tone(&j.status, &j.kind), None));
            }
        }
    }
    let log_html = if log_rows.is_empty() {
        html! { <p class="ns-note">{ "Chưa có hoạt động nào cho tập này." }</p> }
    } else {
        html! {
            <ul class="ns-log">
                { for log_rows.iter().map(|(when, msg, tone, detail)| html! {
                    <li class={tone.to_string()}>
                        <time>{ when.clone() }</time>
                        { msg.clone() }
                        { if let Some(raw) = detail {
                            html! {
                                <details class="ns-details">
                                    <summary>{ "Chi tiết kỹ thuật" }</summary>
                                    <p class="ns-details-body">{ raw.clone() }</p>
                                </details>
                            }
                        } else {
                            html! {}
                        }}
                    </li>
                })}
            </ul>
        }
    };

    let side_col = html! {
        <>
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h2 class="ns-h2">{ "Chỉ số" }</h2>
                </div>
                <ul class="ns-kv">
                    { kv_row("Số scene", if scene_count > 0 { format_vn_int(scene_count as usize) } else { "—".to_string() }, None) }
                    { kv_row("Trạng thái", status_label(&status), None) }
                    { kv_row("Thời lượng", duration.map(format_duration).unwrap_or_else(|| "—".to_string()), None) }
                    { kv_row("QC điểm", qc_overall.map(|s| format!("{s:.1}/10")).unwrap_or_else(|| "—".to_string()), qc_overall.map(|s| if s >= 8.0 { "ns-good" } else { "ns-warn" })) }
                    { kv_row("Chi phí", format_cost(cost), None) }
                    { if let Some(text) = &human_blocker {
                        html! {
                            <li>
                                <span>{ "Lý do chặn" }</span>
                                <b class="ns-warn ns-kv-wrap">{ text.clone() }</b>
                            </li>
                        }
                    } else {
                        html! {}
                    }}
                </ul>
            </section>
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h2 class="ns-h2">{ "Nhật ký" }</h2>
                    { if log_rows.is_empty() { html! {} } else { html! { <span class="ns-eyebrow">{ format!("{} mục", log_rows.len()) }</span> } } }
                </div>
                { log_html }
            </section>
        </>
    };

    html! {
        <>
            { crumbs }
            { head }
            { if review.error.is_empty() { html! {} } else { html! { <ErrorNote message={AttrValue::from(review.error.clone())} /> } } }
            { if action_error.is_empty() { html! {} } else { html! { <ErrorNote message={AttrValue::from((*action_error).clone())} /> } } }
            { if action_notice.is_empty() { html! {} } else { html! { <p class="ns-notice" role="status">{ (*action_notice).clone() }</p> } } }
            { tabs_html }
            <div class="ns-grid-2">
                <div class="ns-stack">{ main_col }</div>
                <div class="ns-stack">{ side_col }</div>
            </div>
        </>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sb(total: u64, missing_img: u64, missing_vid: u64) -> StoryboardView {
        StoryboardView {
            total_scenes: total,
            missing_image_count: missing_img,
            missing_video_count: missing_vid,
            ..Default::default()
        }
    }

    fn scene(n: i64, has_img: bool, has_vid: bool) -> StoryboardScene {
        StoryboardScene {
            scene_number: n,
            narration: format!("Lời dẫn scene {n}"),
            image_url: has_img.then(|| format!("/img/{n}.png")),
            video_url: has_vid.then(|| format!("/vid/{n}.mp4")),
            image_missing: !has_img,
            video_missing: !has_vid,
            ..Default::default()
        }
    }

    #[test]
    fn stage_steps_published_and_awaiting_final() {
        let done = stage_steps("published", "", None, 220);
        assert_eq!(done.len(), 7);
        assert_eq!(
            done.iter().map(|s| s.0).collect::<Vec<_>>(),
            vec!["Viết lời", "Storyboard", "Ảnh", "Audio", "Video", "Dựng final", "Đóng gói"]
        );
        assert!(done.iter().all(|s| s.2 == StageState::Done));
        assert_eq!(done[1].1, "220 scene");

        let awaiting = stage_steps("awaiting_final_review", "", None, 220);
        assert_eq!(awaiting[6].2, StageState::Blocked);
        assert_eq!(awaiting[6].1, "chờ duyệt");
        assert!(awaiting[..6].iter().all(|s| s.2 == StageState::Done));
    }

    #[test]
    fn stage_steps_audio_ready_uses_storyboard_counts_and_quota() {
        let view = sb(220, 0, 202);
        let steps = stage_steps("audio_ready", "", Some(&view), 220);
        assert_eq!(steps[0].2, StageState::Done);
        assert_eq!(steps[1].2, StageState::Done);
        assert_eq!(steps[2].1, "220/220 ảnh");
        assert_eq!(steps[3].2, StageState::Done);
        assert_eq!(steps[4].2, StageState::Active);
        assert_eq!(steps[4].1, "18/220 video");
        assert_eq!(steps[5].1, "EDL");
        assert_eq!(steps[6].1, "SEO");

        let quota = stage_steps("audio_ready", "flow_quota_wait:video:1798640139", Some(&view), 220);
        assert_eq!(quota[4].2, StageState::Blocked);
        assert_eq!(quota[4].1, "chờ quota");

        let img_quota = stage_steps("assets_ready", "flow_quota_wait:image:1798640139", Some(&sb(10, 4, 10)), 10);
        assert_eq!(img_quota[2].2, StageState::Blocked);
        assert_eq!(img_quota[2].1, "chờ quota");
    }

    #[test]
    fn stage_steps_unknown_status_is_all_pending_and_failed_is_blocked() {
        let discovered = stage_steps("discovered", "", None, 0);
        assert!(discovered.iter().all(|s| s.2 == StageState::Pending));
        assert_eq!(discovered[5].1, "EDL");
        assert_eq!(discovered[6].1, "SEO");
        assert_eq!(discovered[0].1, "chờ");

        let ready = stage_steps("assets_ready", "", Some(&sb(10, 0, 10)), 10);
        assert_eq!(ready[2].2, StageState::Done);
        assert_eq!(ready[2].1, "10/10 ảnh");
        assert_eq!(ready[3].2, StageState::Active);

        let failed = stage_steps("failed", "", None, 0);
        assert!(failed.iter().any(|s| s.2 == StageState::Blocked && s.1 == "lỗi"));
        let blocked = stage_steps("audio_ready", "Google Flow throttle", None, 0);
        assert!(blocked.iter().any(|s| s.2 == StageState::Blocked && s.1 == "bị chặn"));
    }

    #[test]
    fn excerpt_truncates_on_word_boundary() {
        assert_eq!(truncate_excerpt("  one   two  ", 20), "one two");
        assert_eq!(truncate_excerpt("one two three four", 10), "one two…");
        assert_eq!(truncate_excerpt("hello world", 11), "hello world");
        assert_eq!(truncate_excerpt("supercalifragilistic", 6), "super…");
    }

    #[test]
    fn focus_scene_selection_window() {
        let scenes: Vec<StoryboardScene> = (1..=10)
            .map(|n| scene(n, n <= 5, n <= 5))
            .collect();
        let picked = pick_focus_scenes(&scenes, 4);
        assert_eq!(picked.iter().map(|s| s.scene_number).collect::<Vec<_>>(), vec![5, 6, 7, 8]);
        assert_eq!(focus_scene_number(&scenes), Some(6));

        let first_incomplete: Vec<StoryboardScene> = (1..=10)
            .map(|n| scene(n, n != 1, n != 1))
            .collect();
        assert_eq!(
            pick_focus_scenes(&first_incomplete, 4).iter().map(|s| s.scene_number).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );

        let all_done: Vec<StoryboardScene> = (1..=10).map(|n| scene(n, true, true)).collect();
        assert_eq!(focus_scene_number(&all_done), None);
        assert_eq!(
            pick_focus_scenes(&all_done, 4).iter().map(|s| s.scene_number).collect::<Vec<_>>(),
            vec![7, 8, 9, 10]
        );
        assert!(pick_focus_scenes(&[], 4).is_empty());
        assert_eq!(pick_focus_scenes(&all_done[..2], 4).len(), 2);
    }

    #[test]
    fn label_maps_and_log_tones() {
        assert_eq!(gate_label("script"), "Kịch bản");
        assert_eq!(gate_label("assets"), "Storyboard · Ảnh");
        assert_eq!(gate_label("final"), "Bản cuối");
        assert_eq!(gate_label("custom"), "Cổng khác");
        assert_eq!(decision_label("approved"), "Đã duyệt");
        assert_eq!(decision_label("changes_requested"), "Yêu cầu sửa");
        assert_eq!(decision_label("other"), "Quyết định khác");

        assert_eq!(log_tone("blocked", "Flow quota"), "ns-warn");
        assert_eq!(log_tone("quality_gate", "Quality gate pass 8.4"), "ns-ok");
        assert_eq!(log_tone("video", "Render clip"), "");
    }

    #[test]
    fn gate_progress_and_pending() {
        let reviews = vec![
            Review { gate: "final".into(), decision: "approved".into(), ..Default::default() },
            Review { gate: "operator_feedback".into(), decision: "changes_requested".into(), ..Default::default() },
        ];
        assert_eq!(gate_progress(&reviews), (1, 3));
        assert_eq!(pending_gates(&reviews), vec!["Kịch bản", "Storyboard · Ảnh"]);
        assert_eq!(gate_progress(&[]), (0, 3));
        assert_eq!(pending_gates(&[]).len(), 3);
    }

    #[test]
    fn formats_dates_currency_and_duration() {
        assert_eq!(date_dmy("2026-12-30T17:32:18+00:00", 420), "31/12/2026");
        assert_eq!(date_dmy("2026-12-30T17:32:18Z", 0), "30/12/2026");
        assert_eq!(date_dmy("", 420), "—");
        assert_eq!(time_label("2026-12-30T17:32:18Z", 420), "00:32 31/12");
        assert_eq!(updated_label("2026-12-30T17:32:18Z", 420), "cập nhật 00:32 31/12");
        assert_eq!(updated_label("", 420), "—");
        assert_eq!(updated_label("không-phải-iso", 420), "—");
        assert_eq!(format_cost(Some(0.034)), "$0.03");
        assert_eq!(format_cost(Some(1.5)), "$1.50");
        assert_eq!(format_cost(None), "—");
        assert_eq!(format_cost(Some(f64::NAN)), "—");
        assert_eq!(format_duration(75.0), "1:15");
        assert_eq!(format_duration(3661.0), "1:01:01");
        assert_eq!(format_duration(9.0), "0:09");
        assert_eq!(format_duration(-1.0), "—");
        assert_eq!(format_scene_duration(Some(7.44)), "7.4s");
        assert_eq!(format_scene_duration(None), "—");
    }

    #[test]
    fn status_rules_tabs_and_frame_variants() {
        assert!(resumable_status("audio_ready"));
        assert!(resumable_status("assets_ready"));
        assert!(resumable_status("failed"));
        assert!(!resumable_status("published"));
        assert!(publishable_status("awaiting_final_review"));
        assert!(publishable_status("final_approved"));
        assert!(publishable_status("completed"));
        assert!(!publishable_status("audio_ready"));

        assert_eq!(Tab::from_param(""), Tab::Overview);
        assert_eq!(Tab::from_param("storyboard"), Tab::Storyboard);
        assert_eq!(Tab::from_param("ANH"), Tab::Images);
        assert_eq!(Tab::from_param("video"), Tab::Video);
        assert_eq!(Tab::from_param("gioongdoc"), Tab::Voice);
        assert_eq!(Tab::from_param("qc"), Tab::Qc);
        assert_eq!(Tab::from_param("bogus"), Tab::Overview);
        assert_eq!(Tab::Qc.slug(), "qc");

        let variants: Vec<&str> = (1..=4).map(frame_variant).collect();
        assert_eq!(variants, vec!["ns-f3", "ns-f4", "ns-f5", "ns-f2"]);
    }

    #[test]
    fn scene_filters_and_chips() {
        let mut s = scene(7, true, false);
        assert!(SbFilter::MissingVideo.matches(&s));
        assert!(!SbFilter::MissingImage.matches(&s));
        assert_eq!(image_chip(&s, false), ("Ảnh xong", "sage"));
        assert_eq!(video_chip(&s), ("Video chờ", "muted"));
        s.needs_manual = true;
        assert!(SbFilter::Manual.matches(&s));
        // FIX-09: chỉ hiện chip "Chờ duyệt ảnh" khi tập thực sự ở bước duyệt ảnh.
        assert_eq!(image_chip(&s, true), ("Chờ duyệt ảnh", "gold"));
        assert_eq!(image_chip(&s, false), ("Ảnh xong", "sage"));
        let missing = scene(8, false, false);
        assert!(SbFilter::MissingImage.matches(&missing));
        assert_eq!(image_chip(&missing, true), ("Chờ ảnh", "muted"));
        let full = scene(9, true, true);
        assert_eq!(video_chip(&full), ("Video xong", "sage"));
        assert!(SbFilter::All.matches(&missing));
        // FIX-20
        assert_eq!(SbFilter::Manual.label(), "Cần người giúp");
        assert!(scene_needs_helper(&missing));
        assert!(scene_needs_helper(&s));
        assert!(!scene_needs_helper(&full));
    }

    #[test]
    fn activity_humanizer_hides_technical_strings() {
        let uuid = "a7491079-1234-4abc-8def-0123456789ab";
        assert!(looks_like_uuid(uuid));
        assert!(!looks_like_uuid("not-a-uuid"));
        assert_eq!(scope_label(Some("project")), "kênh");
        assert_eq!(scope_label(Some("episode")), "tập");
        assert_eq!(scope_label(None), "tập");

        let blocked = "BLOCKED flow_quota_wait:video:1798640139: scenes 19, 20 chờ quota Google Flow (video), tự resume lúc 2026-12-30T14:15:39+00:00";
        assert_eq!(
            humanize_activity("blocked", blocked, 420),
            "Tạm dừng: chờ quota Google Flow."
        );
        assert_eq!(
            humanize_activity("blocked", "BLOCKED manual_media_required: scenes 16 have no starting frame", 0),
            "Tạm dừng: thiếu ảnh nền — cần người giúp."
        );
        assert_eq!(
            humanize_activity("info", "manual task created for scene 16", 0),
            "Có scene cần người giúp — xem chi tiết kỹ thuật."
        );
        assert_eq!(
            humanize_activity("blocked", "BLOCKED mystery_code: something", 0),
            "Tạm dừng: mystery code."
        );
        assert_eq!(
            humanize_activity("info", "Master assembled and ready for final review", 0),
            "Đã dựng xong bản cuối — chờ bạn duyệt."
        );
        assert_eq!(
            humanize_activity("info", "Final review approved", 0),
            "Đã duyệt bản cuối."
        );
        assert_eq!(
            humanize_activity("info", "Script written via Gemini", 0),
            "Đã viết kịch bản bằng Gemini."
        );
        assert_eq!(
            humanize_activity("error", "Provider error: HTTP 402 insufficient credits", 0),
            "Có lỗi trong bước sản xuất — xem chi tiết kỹ thuật."
        );

        let vi = format!("Đã tự phục hồi episode {uuid} (trạng thái audio_ready).");
        let ok = humanize_activity("info", &vi, 420);
        assert_eq!(ok, "Tập đã được tự phục hồi — tiếp tục sản xuất.");
        assert!(!ok.contains(uuid) && !ok.contains("audio_ready"));
        let fail = format!("Lỗi tự phục hồi episode {uuid}: audio job failed: Provider error: HTTP 402");
        assert_eq!(
            humanize_activity("error", &fail, 420),
            "Lỗi tự phục hồi tập — xem chi tiết kỹ thuật."
        );
        let mode_c = "Mode C bị chặn ở stage assets (gemini_quota) — resume được khi provider sống lại.";
        let out = humanize_activity("blocked", mode_c, 0);
        assert!(out.contains("bước ảnh"));
        assert!(out.contains("hết quota Gemini"));
        assert!(out.contains("nhà cung cấp"));
        assert!(!out.contains("stage"));

        let scrubbed = scrub_technical(&format!("Xong {uuid} lúc 2026-12-30T14:15:39+00:00"), 420);
        assert!(scrubbed.contains("a7491079"));
        assert!(!scrubbed.contains(uuid));
        assert!(scrubbed.contains("21:15 30/12"));
    }

    #[test]
    fn unified_audio_helpers_and_mode_filters() {
        assert_eq!(Tab::from_param("giongdoc"), Tab::Voice);
        assert_eq!(Tab::from_param("gioongdoc"), Tab::Voice);
        assert!(is_mode_a(None));
        assert!(is_mode_a(Some("flow")));
        assert!(!is_mode_a(Some("code")));
        assert!(!is_mode_a(Some("gemini")));

        assert!(SbFilter::filters_for(Some("flow")).contains(&SbFilter::Manual));
        assert!(!SbFilter::filters_for(Some("code")).contains(&SbFilter::Manual));
        assert!(!SbFilter::filters_for(Some("gemini")).contains(&SbFilter::Manual));
        assert!(SbFilter::filters_for(Some("gemini")).contains(&SbFilter::MissingAudio));

        let mut s = scene(1, true, true);
        assert_eq!(usable_audio(&s), None);
        assert_eq!(audio_chip(&s), ("Chưa có giọng", "muted"));
        assert!(SbFilter::MissingAudio.matches(&s));
        assert!(VoiceFilter::MissingAudio.matches(&s));
        assert!(!VoiceFilter::HasAudio.matches(&s));

        s.audio_url = Some("/api/media/episode/e1/audio/scene-001.mp3".to_string());
        s.audio_missing = false;
        assert_eq!(usable_audio(&s), Some("/api/media/episode/e1/audio/scene-001.mp3"));
        assert_eq!(audio_chip(&s), ("Giọng xong", "sage"));
        assert!(!SbFilter::MissingAudio.matches(&s));
        assert!(VoiceFilter::HasAudio.matches(&s));

        let sb_with_master = StoryboardView {
            master_audio_url: Some("/sb/audio.mp3".to_string()),
            master_video_url: Some("/sb/video.mp4".to_string()),
            ..Default::default()
        };
        let media = EpisodeMediaSummary {
            master_audio_url: Some("/media/audio.mp3".to_string()),
            master_video_url: Some("/media/video.mp4".to_string()),
            ..Default::default()
        };
        assert_eq!(resolved_master_audio(Some(&sb_with_master), Some(&media)), Some("/sb/audio.mp3"));
        assert_eq!(resolved_master_audio(None, Some(&media)), Some("/media/audio.mp3"));
        assert_eq!(resolved_master_video(Some(&sb_with_master), Some(&media)), Some("/sb/video.mp4"));
        assert_eq!(resolved_master_video(None, Some(&media)), Some("/media/video.mp4"));
    }
}
