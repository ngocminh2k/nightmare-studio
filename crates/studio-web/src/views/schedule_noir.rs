//! Lịch (`/schedule`) — "Phòng chiếu lúc nửa đêm" redesign (P3, mockup 04).
//!
//! Data sources (live, polled every 30s):
//! - `GET /api/schedule` → automation.modes (enabled, cron_local, next_run_at, gate, last_run,
//!   active_run, current_episode, stalled_episodes), automation.recovery, cadence, seo_evidence,
//!   ready / due / published blocks.
//! - `PUT /api/settings` (server merges only the keys sent — verified in routes_views.rs
//!   `update_settings_config` / `build_production_schedules_from_payload`): mode enabled + cron
//!   (`production_schedules`) and YouTube cadence (`daily_publish_enabled`, `publish_hour_vn`).
//! - `POST /api/schedule/run {mode}`, `POST /api/episodes/{id}/youtube/prepare {..}`,
//!   `POST /api/episodes/{id}/youtube/publish {..}`, `POST /api/youtube/seo-evidence/refresh`.

use std::collections::HashMap;

use gloo_timers::callback::Timeout;
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;

use crate::api::{post_empty_json, post_json, put_json, use_resource};
use crate::components::ui::noir::{
    status_display, status_label, Chip, EmptyNote, ErrorNote, LoadingNote, PageHead,
};
use crate::types::{
    AutomationCurrentEpisode, AutomationGate, AutomationLastRun, AutomationMode,
    AutomationProgress, ControlPayload, ScheduleItem, ScheduleListBlock,
};
use crate::views::overview::{
    countdown_label, ddmm_local, hhmm_local, humanize_blocker, local_offset_minutes,
    now_epoch_secs, parse_iso_epoch_secs,
};

// ── wire types (local: cadence carries fields missing from types::ScheduleCadence) ──

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct CadenceRaw {
    enabled: Option<bool>,
    cadence: Option<String>,
    publish_hour_vn: Option<u32>,
    publish_minute_vn: Option<u32>,
    auto_queue_next_free_slot: Option<bool>,
    production_cron_local: Option<String>,
    timezone: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct ScheduleEnvelope {
    generated_at: String,
    cadence: Option<CadenceRaw>,
    seo_evidence: Option<crate::types::SeoEvidence>,
    ready: Option<ScheduleListBlock>,
    due: Option<ScheduleListBlock>,
    published: ScheduleListBlock,
    automation: Option<crate::types::AutomationBlock>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct SeoRefreshResponse {
    videos_analyzed: u64,
    top_tags_count: u64,
}

#[derive(serde::Serialize)]
struct PrepareBody {
    schedule_vn_hour: u32,
    overwrite_thumbnails: bool,
}

#[derive(serde::Serialize)]
struct PublishBody {
    thumbnail_variant: String,
    title_variant: String,
    privacy: String,
    schedule_vn_hour: u32,
}

// ── pure helpers (unit-tested on host) ──────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ModeMeta {
    pub title: &'static str,
    pub hint: &'static str,
    pub tone: &'static str,
    pub order: u8,
}

pub(crate) fn mode_meta(mode: &str) -> ModeMeta {
    match mode {
        "flow" => ModeMeta {
            title: "Mode A · Google Flow",
            hint: "flow · Omni 1.1 Flash",
            tone: "ember",
            order: 0,
        },
        "code" => ModeMeta {
            title: "Mode B · HyperFrames",
            hint: "code · GPU local",
            tone: "steel",
            order: 1,
        },
        "gemini" => ModeMeta {
            title: "Mode C · Gemini",
            hint: "gemini · ảnh + video",
            tone: "violet",
            order: 2,
        },
        _ => ModeMeta {
            title: "Khác",
            hint: "—",
            tone: "muted",
            order: 9,
        },
    }
}

/// Daily cron `M H * * *` → `(hour, minute)`; anything else → None.
pub(crate) fn parse_daily_cron(cron: &str) -> Option<(u32, u32)> {
    let parts: Vec<&str> = cron.split_whitespace().collect();
    if parts.len() != 5 || parts[2] != "*" || parts[3] != "*" || parts[4] != "*" {
        return None;
    }
    let minute: u32 = parts[0].parse().ok()?;
    let hour: u32 = parts[1].parse().ok()?;
    if minute > 59 || hour > 23 {
        return None;
    }
    Some((hour, minute))
}

fn validate_cron_field(raw: &str, name: &str, max: u32) -> Result<(), String> {
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("{name} phải là số nguyên 0–{max}."));
    }
    let value = raw
        .parse::<u32>()
        .map_err(|_| format!("{name} phải là số nguyên 0–{max}."))?;
    if value > max {
        return Err(format!("{name} phải trong khoảng 0–{max}."));
    }
    Ok(())
}

/// Mirrors the server (`parse_daily_cron`) + settings.rs validation for `cron_local`.
pub(crate) fn validate_cron_local(enabled: bool, raw: &str) -> Result<(), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return if enabled {
            Err("cần cron dạng 'M H * * *' khi bật lịch.".to_string())
        } else {
            Ok(())
        };
    }
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() != 5 {
        return Err("Cron phải có 5 trường dạng 'M H * * *'.".to_string());
    }
    validate_cron_field(parts[0], "Phút", 59)?;
    validate_cron_field(parts[1], "Giờ", 23)?;
    if parts[2] != "*" || parts[3] != "*" || parts[4] != "*" {
        return Err("Chỉ hỗ trợ lịch hằng ngày dạng 'M H * * *' (3 trường cuối là '*').".to_string());
    }
    Ok(())
}

fn gate_label(code: &str) -> &'static str {
    match code {
        "kill_switch" => "Công tắc dừng khẩn đang bật",
        "invalid_cron" => "Cron không hợp lệ",
        "pipeline_busy" => "Mode này đang có tập chạy",
        "mode_in_flight" => "Mode đang có episode chạy",
        "discover_failed" => "Không tìm được nguồn truyện",
        "starting" => "Đang khởi động",
        _ => "Cổng đang chặn",
    }
}

/// One short gold line for the mode card gate, or None when the gate is empty.
pub(crate) fn gate_text(gate: &AutomationGate) -> Option<String> {
    let code = gate
        .code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let detail = gate
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match code {
        Some("pipeline_busy") => Some("Mode này đang có tập chạy — tự chạy khi xong".to_string()),
        Some("flow_quota_wait") => Some("Chờ quota Google Flow".to_string()),
        Some(c) => detail
            .filter(|d| d.chars().any(|ch| !ch.is_ascii()))
            .map(str::to_string)
            .or_else(|| Some(gate_label(c).to_string())),
        None => detail
            .filter(|d| d.chars().any(|ch| !ch.is_ascii()))
            .map(str::to_string),
    }
}

fn has_active_run(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Number(_) => true,
    }
}

pub(crate) fn mode_is_active(mode: &AutomationMode) -> bool {
    mode.state == "running" || has_active_run(&mode.active_run)
}

fn run_now_verdict(value: &Value) -> Result<String, String> {
    let gate = value.get("gate").filter(|g| g.is_object());
    let gate_code = gate
        .and_then(|g| g.get("code"))
        .and_then(Value::as_str)
        .or_else(|| value.get("gate_code").and_then(Value::as_str))
        .filter(|s| !s.is_empty());
    let status = value.get("status").and_then(Value::as_str);
    let blocked = value.get("ok").and_then(Value::as_bool) == Some(false)
        || value.get("started").and_then(Value::as_bool) == Some(false)
        || gate_code.is_some()
        || matches!(status, Some("waiting" | "failed" | "blocked" | "rejected"));
    if !blocked {
        return Ok("Đã bắt đầu chạy ngay.".to_string());
    }
    let reason = gate_code
        .map(|c| gate_label(c).to_string())
        .unwrap_or_else(|| "Cổng đang chặn".to_string());
    let detail = gate
        .and_then(|g| g.get("detail"))
        .and_then(Value::as_str)
        .or_else(|| value.get("detail").and_then(Value::as_str))
        .or_else(|| value.get("message").and_then(Value::as_str))
        .or_else(|| value.get("error").and_then(Value::as_str))
        .filter(|s| !s.is_empty());
    Err(match detail {
        Some(d) => format!("{reason}: {d}"),
        None => reason,
    })
}

fn progress_percent(progress: Option<&AutomationProgress>) -> Option<f64> {
    let p = progress?;
    p.percent.or_else(|| match (p.completed_jobs, p.total_steps) {
        (Some(done), Some(total)) if total > 0 => Some(done as f64 / total as f64 * 100.0),
        _ => None,
    })
}

/// `(big "HH:MM", small "hằng ngày · còn …")` for the mode card next-run line.
pub(crate) fn mode_next_text(
    enabled: bool,
    next_run_at: Option<&str>,
    cron_local: &str,
    now: i64,
    off: i64,
) -> (String, String) {
    if !enabled {
        return ("—".to_string(), "chưa bật lịch hằng ngày".to_string());
    }
    let cadence_word = if parse_daily_cron(cron_local).is_some() {
        "hằng ngày"
    } else {
        "theo lịch"
    };
    let Some(at) = next_run_at.and_then(parse_iso_epoch_secs) else {
        return ("—".to_string(), "chưa tính được lần chạy kế tiếp".to_string());
    };
    let clock = hhmm_local(at, off);
    let small = if at <= now {
        format!("{cadence_word} · sắp chạy")
    } else {
        format!("{cadence_word} · {}", countdown_label(at - now))
    };
    (clock, small)
}

/// `(main, tail)` for the cadence card: "1 tập mỗi ngày · 17:00 (UTC+7)" + "tự xếp hàng vào slot trống".
pub(crate) fn cadence_line(c: &CadenceRaw) -> (String, String) {
    let label = match c.cadence.as_deref().map(str::trim) {
        None | Some("") | Some("1_episode_per_day") => "1 tập mỗi ngày".to_string(),
        Some(other) if !other.is_empty() => other.replace('_', " "),
        _ => "1 tập mỗi ngày".to_string(),
    };
    let hour = c.publish_hour_vn.unwrap_or(17).min(23);
    let minute = c.publish_minute_vn.unwrap_or(0).min(59);
    let tz = match c.timezone.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) if t.eq_ignore_ascii_case("Asia/Ho_Chi_Minh") => " (UTC+7)".to_string(),
        Some(t) => format!(" ({t})"),
        None => String::new(),
    };
    let main = format!("{label} · {hour:02}:{minute:02}{tz}");
    let tail = if c.auto_queue_next_free_slot.unwrap_or(false) {
        "tự xếp hàng vào slot trống".to_string()
    } else {
        String::new()
    };
    (main, tail)
}

pub(crate) fn duration_mmss(secs: Option<f64>) -> String {
    match secs.filter(|s| s.is_finite() && *s > 0.0) {
        Some(s) => {
            let total = s.round() as u64;
            format!("{:02}:{:02}", total / 60, total % 60)
        }
        None => "—".to_string(),
    }
}

pub(crate) fn size_label(mb: Option<f64>) -> String {
    match mb.filter(|n| n.is_finite() && *n >= 0.0) {
        Some(n) if n >= 100.0 => format!("{n:.0} MB"),
        Some(n) => format!("{n:.1} MB"),
        None => "—".to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BucketKind {
    Due,
    Ready,
    Published,
}

/// `.ns-bm` mono meta line: publish time / status / duration / size / youtube id.
pub(crate) fn item_meta(kind: BucketKind, item: &ScheduleItem, off: i64) -> String {
    let mut parts: Vec<String> = Vec::new();
    let publish_at = item
        .publish_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(parse_iso_epoch_secs);
    match kind {
        BucketKind::Due => {
            if let Some(at) = publish_at {
                parts.push(format!("{} · {}", hhmm_local(at, off), ddmm_local(at, off)));
            }
        }
        BucketKind::Ready => {
            let (label, _, _) = status_display(&item.status, "");
            parts.push(label);
        }
        BucketKind::Published => {
            let (label, _, _) = status_display(&item.status, "");
            parts.push(label);
            if let Some(at) = publish_at {
                parts.push(format!("{} · {}", hhmm_local(at, off), ddmm_local(at, off)));
            } else if let Some(at) = parse_iso_epoch_secs(&item.updated_at) {
                parts.push(ddmm_local(at, off));
            }
        }
    }
    if kind != BucketKind::Ready {
        if let Some(vid) = item
            .youtube_video_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("yt {vid}"));
        }
    }
    let dur = duration_mmss(item.duration_seconds);
    if dur != "—" {
        parts.push(dur);
    }
    let size = size_label(item.size_mb);
    if size != "—" {
        parts.push(size);
    }
    parts.join(" · ")
}

/// `(text, warn)` for an in-flight YouTube task on an item.
pub(crate) fn active_task_note(item: &ScheduleItem) -> Option<(String, bool)> {
    let task = item.active_task.as_ref()?;
    if let Some(err) = task
        .error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some((format!("Lỗi YouTube: {err}"), true));
    }
    match task
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some("running" | "queued" | "pending" | "in_progress") => {
            Some(("đang chuẩn bị YouTube…".to_string(), false))
        }
        Some(other) if !matches!(other, "done" | "succeeded" | "completed") => {
            let _ = other;
            Some(("Đang xử lý YouTube…".to_string(), false))
        }
        _ => None,
    }
}

/// FIX-08: "Sẵn sàng đóng gói" chỉ gồm tập đã duyệt bản cuối (có master); tập chưa duyệt
/// (`awaiting_final_review`) hay còn thiếu ảnh/audio không được có nút "Tải lên YouTube".
pub(crate) fn ready_bucket_status(status: &str) -> bool {
    matches!(status, "final_approved" | "completed")
}

/// Bucket explanation — mô tả theo đúng điều kiện lọc của bucket (bỏ `detail` server vì
/// server gộp cả tập chưa duyệt vào "Sẵn sàng đóng gói").
pub(crate) fn bucket_detail(kind: BucketKind, _detail: Option<&str>, publish_hour: u32) -> String {
    match kind {
        BucketKind::Due => format!("Đã upload YouTube, chờ tới {publish_hour:02}:00 để tự public."),
        BucketKind::Ready => {
            "Tập đã duyệt bản cuối & có master video — tạo gói SEO, thumbnail A/B rồi lên lịch đăng."
                .to_string()
        }
        BucketKind::Published => {
            "Video đã public trên kênh — theo dõi 12h · 24h · 48h.".to_string()
        }
    }
}

pub(crate) fn last_run_line(last: &AutomationLastRun, off: i64) -> Option<String> {
    let status = last
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let label = match status {
        "succeeded" => "Thành công",
        "failed" => "Thất bại",
        "running" => "Đang chạy",
        "waiting" => "Đang chờ",
        _ => "Đã chạy",
    };
    let when = last
        .finished_at
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(last.started_at.as_deref())
        .and_then(parse_iso_epoch_secs)
        .map(|e| hhmm_local(e, off));
    Some(match when {
        Some(t) => format!("Lần chạy trước: {label} · {t}"),
        None => format!("Lần chạy trước: {label}"),
    })
}

pub(crate) fn recovery_line(
    enabled: bool,
    interval_seconds: Option<u64>,
    last_scan_at: Option<&str>,
    off: i64,
) -> String {
    let mut parts = vec![format!(
        "Tự phục hồi: {}",
        if enabled { "bật" } else { "tắt" }
    )];
    if let Some(n) = interval_seconds {
        parts.push(format!("quét mỗi {n} giây"));
    }
    let last = last_scan_at
        .and_then(parse_iso_epoch_secs)
        .map(|e| hhmm_local(e, off))
        .unwrap_or_else(|| "—".to_string());
    parts.push(format!("lần cuối {last}"));
    parts.join(" · ")
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DayPlan {
    pub dow: &'static str,
    pub day_num: u32,
    pub is_today: bool,
    pub produces: bool,
    pub publishes: bool,
    pub note: String,
}

/// 1970-01-01 was a Thursday; 0 = CN, 1 = T2 … 6 = T7.
pub(crate) fn dow_label(epoch_day: i64) -> &'static str {
    const NAMES: [&str; 7] = ["CN", "T2", "T3", "T4", "T5", "T6", "T7"];
    NAMES[(epoch_day + 4).rem_euclid(7) as usize]
}

/// 7-day plan starting today (local epoch day).
/// `mode_crons` = (enabled, cron_local) per automation mode.
pub(crate) fn week_plan(
    today_epoch_day: i64,
    mode_crons: &[(bool, &str)],
    cadence_enabled: bool,
    publish_hour: u32,
    publish_minute: u32,
) -> Vec<DayPlan> {
    let prod = mode_crons
        .iter()
        .filter(|(enabled, _)| *enabled)
        .find_map(|(_, cron)| parse_daily_cron(cron));
    let produces = prod.is_some();
    let mut out = Vec::with_capacity(7);
    for i in 0..7i64 {
        let day = today_epoch_day + i;
        let (_, _, day_num) = crate::views::overview::civil_from_days(day);
        let is_today = i == 0;
        let note = if is_today {
            "hôm nay".to_string()
        } else if let Some((h, m)) = prod {
            format!("{h:02}:{m:02}")
        } else if cadence_enabled {
            format!("{publish_hour:02}:{publish_minute:02}")
        } else {
            "—".to_string()
        };
        out.push(DayPlan {
            dow: dow_label(day),
            day_num: day_num.clamp(1, 31) as u32,
            is_today,
            produces,
            publishes: cadence_enabled,
            note,
        });
    }
    out
}

// ── edit form state ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum DraftField {
    FlowEnabled,
    FlowCron,
    CodeEnabled,
    CodeCron,
    GeminiEnabled,
    GeminiCron,
    CadenceEnabled,
    PublishHour,
}

#[derive(Clone, PartialEq)]
struct ScheduleDraft {
    flow_enabled: bool,
    flow_cron: String,
    code_enabled: bool,
    code_cron: String,
    gemini_enabled: bool,
    gemini_cron: String,
    cadence_enabled: bool,
    publish_hour: String,
    focus: String,
}

impl ScheduleDraft {
    fn set(&mut self, field: DraftField, raw: String) {
        match field {
            DraftField::FlowEnabled => self.flow_enabled = raw == "true",
            DraftField::FlowCron => self.flow_cron = raw,
            DraftField::CodeEnabled => self.code_enabled = raw == "true",
            DraftField::CodeCron => self.code_cron = raw,
            DraftField::GeminiEnabled => self.gemini_enabled = raw == "true",
            DraftField::GeminiCron => self.gemini_cron = raw,
            DraftField::CadenceEnabled => self.cadence_enabled = raw == "true",
            DraftField::PublishHour => self.publish_hour = raw,
        }
    }
}

fn draft_from(modes: &[AutomationMode], cadence: Option<&CadenceRaw>, focus: &str) -> ScheduleDraft {
    let entry = |key: &str| -> (bool, String) {
        modes
            .iter()
            .find(|m| m.mode == key)
            .map(|m| (m.enabled, m.cron_local.clone()))
            .unwrap_or_else(|| (false, "0 9 * * *".to_string()))
    };
    let (flow_enabled, flow_cron) = entry("flow");
    let (code_enabled, code_cron) = entry("code");
    let (gemini_enabled, gemini_cron) = entry("gemini");
    ScheduleDraft {
        flow_enabled,
        flow_cron,
        code_enabled,
        code_cron,
        gemini_enabled,
        gemini_cron,
        cadence_enabled: cadence.and_then(|c| c.enabled).unwrap_or(false),
        publish_hour: cadence
            .and_then(|c| c.publish_hour_vn)
            .unwrap_or(17)
            .to_string(),
        focus: focus.to_string(),
    }
}

fn on_check(cb: &Callback<(DraftField, String)>, field: DraftField) -> Callback<Event> {
    let cb = cb.clone();
    Callback::from(move |e: Event| {
        if let Some(input) = e.target_dyn_into::<web_sys::HtmlInputElement>() {
            cb.emit((field, input.checked().to_string()));
        }
    })
}

fn on_text(cb: &Callback<(DraftField, String)>, field: DraftField) -> Callback<InputEvent> {
    let cb = cb.clone();
    Callback::from(move |e: InputEvent| {
        if let Some(input) = e.target_dyn_into::<web_sys::HtmlInputElement>() {
            cb.emit((field, input.value()));
        }
    })
}

fn edit_mode_row(
    ev: &Callback<(DraftField, String)>,
    key: &str,
    enabled: bool,
    cron: &str,
    focused: bool,
) -> Html {
    let meta = mode_meta(key);
    let (en_field, cron_field) = match key {
        "flow" => (DraftField::FlowEnabled, DraftField::FlowCron),
        "code" => (DraftField::CodeEnabled, DraftField::CodeCron),
        _ => (DraftField::GeminiEnabled, DraftField::GeminiCron),
    };
    let preview = parse_daily_cron(cron)
        .map(|(h, m)| format!("→ {h:02}:{m:02} hằng ngày"))
        .unwrap_or_else(|| "dạng 'M H * * *'".to_string());
    html! {
        <div class={classes!("ns-edit-row", focused.then_some("ns-focus"))}>
            <label class="ns-edit-check">
                <input type="checkbox" checked={enabled} onchange={on_check(ev, en_field)} />
                { meta.title }
            </label>
            <input
                type="text"
                class="ns-edit-input"
                value={cron.to_string()}
                oninput={on_text(ev, cron_field)}
                placeholder="0 9 * * *"
                aria-label={format!("Cron cho {}", meta.title)}
                spellcheck="false"
            />
            <span class="ns-edit-hint">{ preview }</span>
        </div>
    }
}

fn item_row(
    item: &ScheduleItem,
    thumb_cls: &'static str,
    dot_style: &str,
    meta: &str,
    extra: Html,
    actions: Html,
) -> Html {
    let href = format!("/episodes/{}", item.id);
    let img = item
        .thumbnail_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    html! {
        <div key={item.id.clone()} class="ns-b-item">
            <a class={classes!("ns-b-thumb", thumb_cls)} href={href.clone()} tabindex="-1" aria-hidden="true">
                { if let Some(url) = img {
                    html! { <img src={url.to_string()} alt="" loading="lazy" /> }
                } else {
                    html! {}
                }}
            </a>
            <div class="ns-b-tx">
                <a class="ns-bt" href={href}>{ &item.title }</a>
                <div class="ns-bm">
                    { if dot_style.is_empty() {
                        html! {}
                    } else {
                        html! { <span class="ns-dot" style={dot_style.to_string()}></span> }
                    }}
                    <span>{ meta }</span>
                </div>
                { extra }
                { actions }
            </div>
        </div>
    }
}

fn link_actions(item: &ScheduleItem) -> Html {
    let watch = item
        .watch_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let studio = item
        .studio_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if watch.is_none() && studio.is_none() {
        return html! {};
    }
    html! {
        <div class="ns-b-actions">
            { if let Some(u) = watch {
                html! { <a class="ns-btn ns-ghost ns-sm" href={u.to_string()} target="_blank" rel="noreferrer">{"YouTube ↗"}</a> }
            } else { html! {} }}
            { if let Some(u) = studio {
                html! { <a class="ns-btn ns-ghost ns-sm" href={u.to_string()} target="_blank" rel="noreferrer">{"Studio ↗"}</a> }
            } else { html! {} }}
        </div>
    }
}

fn bucket_pager(total: usize, shown: bool, on_toggle: Callback<MouseEvent>) -> Html {
    let remaining = total.saturating_sub(4);
    html! {
        <div class="ns-pager">
            <span>{ if remaining > 0 { format!("＋ {remaining} tập khác") } else { format!("{total} tập") } }</span>
            { if remaining > 0 {
                html! { <button type="button" onclick={on_toggle}>{ if shown { "Thu gọn" } else { "Xem tất cả →" } }</button> }
            } else {
                html! { <a href="/episodes">{"Tất cả tập →"}</a> }
            }}
        </div>
    }
}

fn thumb_class(idx: usize) -> &'static str {
    match idx % 4 {
        1 => "ns-t2",
        2 => "ns-t3",
        3 => "ns-t4",
        _ => "",
    }
}

// ── component ───────────────────────────────────────────────────────────────

#[function_component(ScheduleNoirView)]
pub fn schedule_noir_view() -> Html {
    let schedule = use_resource::<ScheduleEnvelope>(Some("schedule".to_string()), Some(30_000));
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(30_000));
    let edit_ref = use_node_ref();
    let edit_open = use_state(|| false);
    let draft = use_state(|| None::<ScheduleDraft>);
    let save_busy = use_state(|| false);
    let toggle_busy = use_state(String::new);
    let run_busy = use_state(String::new);
    let run_menu = use_state(|| false);
    let item_busy = use_state(String::new);
    let seo_busy = use_state(|| false);
    let notice = use_state(String::new);
    let action_error = use_state(String::new);
    let privacy = use_state(HashMap::<String, String>::new);
    let thumb_variant = use_state(HashMap::<String, String>::new);
    let title_variant = use_state(HashMap::<String, String>::new);
    let show_all = use_state(HashMap::<String, bool>::new);

    let Some(env) = schedule.data.clone() else {
        return html! {
            <>
                <ErrorNote message={AttrValue::from(schedule.error.clone())} />
                { if schedule.loading {
                    html! { <LoadingNote /> }
                } else if schedule.error.is_empty() {
                    html! { <EmptyNote title="Chưa có dữ liệu lịch" /> }
                } else {
                    html! {}
                }}
            </>
        };
    };

    let refresh = schedule.refresh.clone();
    let now = now_epoch_secs();
    let off = local_offset_minutes();
    let clock = hhmm_local(now, off);
    let today_epoch_day = (now + off * 60).div_euclid(86_400);

    let modes: &[AutomationMode] = env
        .automation
        .as_ref()
        .map(|a| a.modes.as_slice())
        .unwrap_or(&[]);
    let mut sorted_modes: Vec<&AutomationMode> = modes.iter().collect();
    sorted_modes.sort_by_key(|m| mode_meta(&m.mode).order);

    let cadence = env.cadence.as_ref();
    let cadence_on = cadence.and_then(|c| c.enabled).unwrap_or(false);
    let publish_hour = cadence.and_then(|c| c.publish_hour_vn).unwrap_or(17);
    let publish_minute = cadence.and_then(|c| c.publish_minute_vn).unwrap_or(0);
    let publish_hour = publish_hour.min(23);
    let timezone = cadence
        .and_then(|c| c.timezone.clone())
        .or_else(|| modes.iter().find_map(|m| m.timezone.clone()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "—".to_string());

    let enabled_mode_keys: Vec<String> = sorted_modes
        .iter()
        .filter(|m| m.enabled)
        .map(|m| m.mode.clone())
        .collect();
    let first_mode_key: Option<String> = sorted_modes.first().map(|m| m.mode.clone());

    // ── callbacks ──

    let on_run_now = {
        let run_busy = run_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let run_menu = run_menu.clone();
        let refresh = refresh.clone();
        Callback::from(move |mode: String| {
            if !run_busy.is_empty() {
                return;
            }
            run_busy.set(mode.clone());
            run_menu.set(false);
            notice.set(String::new());
            action_error.set(String::new());
            let run_busy = run_busy.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let result = post_json::<_, Value>("schedule/run", &json!({ "mode": mode })).await;
                match result {
                    Ok(value) => match run_now_verdict(&value) {
                        Ok(msg) => {
                            notice.set(msg);
                            refresh.emit(());
                        }
                        Err(msg) => action_error.set(msg),
                    },
                    Err(msg) => action_error.set(if msg.is_empty() {
                        "Không thể chạy ngay.".to_string()
                    } else {
                        msg
                    }),
                }
                run_busy.set(String::new());
            });
        })
    };

    let on_run_primary = {
        let run_busy = run_busy.clone();
        let run_menu = run_menu.clone();
        let on_run_now = on_run_now.clone();
        let enabled = enabled_mode_keys.clone();
        let first = first_mode_key.clone();
        Callback::from(move |_: MouseEvent| {
            if !run_busy.is_empty() {
                return;
            }
            match enabled.len() {
                1 => on_run_now.emit(enabled[0].clone()),
                0 => {
                    if let Some(first) = first.clone() {
                        on_run_now.emit(first);
                    }
                }
                _ => run_menu.set(!*run_menu),
            }
        })
    };

    let on_toggle_mode = {
        let toggle_busy = toggle_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = refresh.clone();
        Callback::from(move |(key, enabled, cron): (String, bool, String)| {
            if !toggle_busy.is_empty() {
                return;
            }
            toggle_busy.set(key.clone());
            notice.set(String::new());
            action_error.set(String::new());
            let toggle_busy = toggle_busy.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let cron_local = if cron.trim().is_empty() {
                    "0 9 * * *".to_string()
                } else {
                    cron.trim().to_string()
                };
                let mut entries = serde_json::Map::new();
                entries.insert(
                    key.clone(),
                    json!({ "enabled": !enabled, "cron_local": cron_local }),
                );
                let body = json!({ "production_schedules": Value::Object(entries) });
                match put_json::<_, Value>("settings", &body).await {
                    Ok(_) => {
                        let title = mode_title(&key, None);
                        notice.set(if enabled {
                            format!("Đã tắt lịch hằng ngày cho {title}.")
                        } else {
                            format!("Đã bật lịch hằng ngày cho {title}.")
                        });
                        refresh.emit(());
                    }
                    Err(msg) => action_error.set(if msg.is_empty() {
                        "Không lưu được lịch.".to_string()
                    } else {
                        msg
                    }),
                }
                toggle_busy.set(String::new());
            });
        })
    };

    let modes_for_draft = modes.to_vec();
    let cadence_for_draft = cadence.cloned();

    // FIX-15: cuộn tới form sửa lịch + focus ô đầu tiên sau khi form được render.
    let focus_edit = {
        let edit_ref = edit_ref.clone();
        Callback::from(move |_: ()| {
            let edit_ref = edit_ref.clone();
            let _ = Timeout::new(60, move || {
                let Some(el) = edit_ref.cast::<web_sys::HtmlElement>() else {
                    return;
                };
                el.scroll_into_view();
                let target = el
                    .query_selector("input, select, textarea")
                    .ok()
                    .flatten()
                    .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
                match target {
                    Some(input) => {
                        let _ = input.focus();
                    }
                    None => {
                        let _ = el.focus();
                    }
                }
            });
        })
    };

    let toggle_edit = {
        let edit_open = edit_open.clone();
        let draft = draft.clone();
        let modes = modes_for_draft.clone();
        let cadence = cadence_for_draft.clone();
        let focus_edit = focus_edit.clone();
        Callback::from(move |_: MouseEvent| {
            if *edit_open {
                edit_open.set(false);
                draft.set(None);
            } else {
                draft.set(Some(draft_from(&modes, cadence.as_ref(), "")));
                edit_open.set(true);
                focus_edit.emit(());
            }
        })
    };

    let open_focus = {
        let edit_open = edit_open.clone();
        let draft = draft.clone();
        let modes = modes_for_draft.clone();
        let cadence = cadence_for_draft.clone();
        let focus_edit = focus_edit.clone();
        Callback::from(move |focus: String| {
            let same = *edit_open
                && (*draft)
                    .as_ref()
                    .map(|d| d.focus == focus)
                    .unwrap_or(false);
            if same {
                edit_open.set(false);
                draft.set(None);
            } else {
                draft.set(Some(draft_from(&modes, cadence.as_ref(), &focus)));
                edit_open.set(true);
                focus_edit.emit(());
            }
        })
    };

    let on_cancel_edit = {
        let edit_open = edit_open.clone();
        let draft = draft.clone();
        let save_busy = save_busy.clone();
        Callback::from(move |_: MouseEvent| {
            if *save_busy {
                return;
            }
            edit_open.set(false);
            draft.set(None);
        })
    };

    let on_draft_event = {
        let draft = draft.clone();
        Callback::from(move |(field, raw): (DraftField, String)| {
            let Some(mut next) = (*draft).clone() else {
                return;
            };
            next.set(field, raw);
            draft.set(Some(next));
        })
    };

    let on_save_edit = {
        let draft = draft.clone();
        let edit_open = edit_open.clone();
        let save_busy = save_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if *save_busy {
                return;
            }
            let Some(d) = (*draft).clone() else {
                return;
            };
            let Ok(hour) = d.publish_hour.trim().parse::<u32>() else {
                action_error.set("Giờ đăng phải là số nguyên 0–23.".to_string());
                return;
            };
            if hour > 23 {
                action_error.set("Giờ đăng phải là số nguyên 0–23.".to_string());
                return;
            }
            for (key, enabled, cron) in [
                ("flow", d.flow_enabled, d.flow_cron.as_str()),
                ("code", d.code_enabled, d.code_cron.as_str()),
                ("gemini", d.gemini_enabled, d.gemini_cron.as_str()),
            ] {
                if let Err(err) = validate_cron_local(enabled, cron) {
                    action_error.set(format!("{}: {err}", mode_title(key, None)));
                    return;
                }
            }
            save_busy.set(true);
            notice.set(String::new());
            action_error.set(String::new());
            let save_busy = save_busy.clone();
            let edit_open = edit_open.clone();
            let draft = draft.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = json!({
                    "production_schedules": {
                        "flow": { "enabled": d.flow_enabled, "cron_local": d.flow_cron.trim() },
                        "code": { "enabled": d.code_enabled, "cron_local": d.code_cron.trim() },
                        "gemini": { "enabled": d.gemini_enabled, "cron_local": d.gemini_cron.trim() },
                    },
                    "daily_publish_enabled": d.cadence_enabled,
                    "publish_hour_vn": hour,
                });
                match put_json::<_, Value>("settings", &body).await {
                    Ok(_) => {
                        notice.set("Đã lưu lịch sản xuất & nhịp đăng.".to_string());
                        edit_open.set(false);
                        draft.set(None);
                        refresh.emit(());
                    }
                    Err(msg) => action_error.set(if msg.is_empty() {
                        "Không lưu được lịch.".to_string()
                    } else {
                        msg
                    }),
                }
                save_busy.set(false);
            });
        })
    };

    let on_prepare = {
        let item_busy = item_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = refresh.clone();
        Callback::from(move |(episode_id, overwrite): (String, bool)| {
            if !item_busy.is_empty() {
                return;
            }
            item_busy.set(format!("prep:{episode_id}"));
            notice.set(String::new());
            action_error.set(String::new());
            let item_busy = item_busy.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = PrepareBody {
                    schedule_vn_hour: publish_hour,
                    overwrite_thumbnails: overwrite,
                };
                match post_json::<_, Value>(&format!("episodes/{episode_id}/youtube/prepare"), &body)
                    .await
                {
                    Ok(_) => {
                        notice.set(
                            "Đã sinh gói SEO có bằng chứng + phụ đề .srt + cặp Thumbnail A/B."
                                .to_string(),
                        );
                        refresh.emit(());
                    }
                    Err(msg) => action_error.set(if msg.is_empty() {
                        "Không thể tạo gói xuất bản YouTube.".to_string()
                    } else {
                        msg
                    }),
                }
                item_busy.set(String::new());
            });
        })
    };

    let on_publish = {
        let item_busy = item_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = refresh.clone();
        let privacy = privacy.clone();
        let thumb_variant = thumb_variant.clone();
        let title_variant = title_variant.clone();
        Callback::from(move |episode_id: String| {
            if !item_busy.is_empty() {
                return;
            }
            let privacy_val = privacy
                .get(&episode_id)
                .cloned()
                .unwrap_or_else(|| "private".to_string());
            let thumb_val = thumb_variant
                .get(&episode_id)
                .cloned()
                .unwrap_or_else(|| "a".to_string());
            let title_val = title_variant
                .get(&episode_id)
                .cloned()
                .unwrap_or_else(|| "a".to_string());
            item_busy.set(format!("pub:{episode_id}"));
            notice.set(String::new());
            action_error.set(String::new());
            let item_busy = item_busy.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = PublishBody {
                    thumbnail_variant: thumb_val.clone(),
                    title_variant: title_val.clone(),
                    privacy: privacy_val.clone(),
                    schedule_vn_hour: publish_hour,
                };
                match post_json::<_, Value>(&format!("episodes/{episode_id}/youtube/publish"), &body)
                    .await
                {
                    Ok(_) => {
                        notice.set(if privacy_val == "public" {
                            "Đã gửi lệnh tự chuẩn bị SEO/Thumb (nếu thiếu) & đăng công khai ngay lên YouTube.".to_string()
                        } else if privacy_val == "unlisted" {
                            "Đã gửi lệnh upload không công khai lên YouTube (đang chạy nền).".to_string()
                        } else {
                            format!(
                                "Đã gửi lệnh upload & hẹn giờ {publish_hour:02}:00 VN lên YouTube (đang chạy nền)."
                            )
                        });
                        refresh.emit(());
                    }
                    Err(msg) => action_error.set(if msg.is_empty() {
                        "Không thể đăng YouTube.".to_string()
                    } else {
                        msg
                    }),
                }
                item_busy.set(String::new());
            });
        })
    };

    let on_seo = {
        let seo_busy = seo_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if *seo_busy {
                return;
            }
            seo_busy.set(true);
            notice.set(String::new());
            action_error.set(String::new());
            let seo_busy = seo_busy.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_empty_json::<SeoRefreshResponse>("youtube/seo-evidence/refresh").await {
                    Ok(res) => {
                        notice.set(format!(
                            "Đã cập nhật bằng chứng SEO từ {} video đối thủ ({} tags).",
                            res.videos_analyzed, res.top_tags_count
                        ));
                        refresh.emit(());
                    }
                    Err(msg) => action_error.set(if msg.is_empty() {
                        "Không thể cập nhật bằng chứng SEO.".to_string()
                    } else {
                        msg
                    }),
                }
                seo_busy.set(false);
            });
        })
    };

    let toggle_show = |key: &'static str| {
        let show_all = show_all.clone();
        Callback::from(move |_: MouseEvent| {
            let mut next = (*show_all).clone();
            let cur = *next.get(key).unwrap_or(&false);
            next.insert(key.to_string(), !cur);
            show_all.set(next);
        })
    };

    // ── derived view data ──

    let mode_crons: Vec<(bool, &str)> = modes
        .iter()
        .map(|m| (m.enabled, m.cron_local.as_str()))
        .collect();
    let plan = week_plan(
        today_epoch_day,
        &mode_crons,
        cadence_on,
        publish_hour,
        publish_minute,
    );
    let prod_hm = mode_crons
        .iter()
        .filter(|(enabled, _)| *enabled)
        .find_map(|(_, cron)| parse_daily_cron(cron));
    let mut legend: Vec<Html> = Vec::new();
    if let Some((h, m)) = prod_hm {
        legend.push(html! {
            <span class="ns-legend-item">
                <span style="color: var(--ember2)">{ "●" }</span>
                { format!(" sản xuất {h:02}:{m:02}") }
            </span>
        });
    }
    if cadence_on {
        legend.push(html! {
            <span class="ns-legend-item">
                <span style="color: var(--gold)">{ "●" }</span>
                { format!(" đăng {publish_hour:02}:{publish_minute:02}") }
            </span>
        });
    }
    let (cad_main, cad_tail) = match cadence {
        Some(c) => cadence_line(c),
        None => ("Chưa có cấu hình nhịp đăng".to_string(), String::new()),
    };

    let ready_block = env.ready.as_ref();
    let due_block = env.due.as_ref();
    let ready_items: Vec<&ScheduleItem> = ready_block
        .map(|b| {
            b.items
                .iter()
                .filter(|i| ready_bucket_status(&i.status))
                .collect()
        })
        .unwrap_or_default();
    let due_items: &[ScheduleItem] = due_block.map(|b| b.items.as_slice()).unwrap_or(&[]);
    let published_items: &[ScheduleItem] = env.published.items.as_slice();

    let due_detail = bucket_detail(BucketKind::Due, due_block.and_then(|b| b.detail.as_deref()), publish_hour);
    let ready_detail = bucket_detail(BucketKind::Ready, ready_block.and_then(|b| b.detail.as_deref()), publish_hour);
    let published_detail = bucket_detail(BucketKind::Published, env.published.detail.as_deref(), publish_hour);
    let seo_summary = match env.seo_evidence.as_ref() {
        Some(seo) if seo.available => format!(
            "SEO bằng chứng: {} video · {} tags",
            seo.videos_analyzed, seo.top_tags_count
        ),
        _ => "Chưa có bằng chứng SEO".to_string(),
    };

    let due_show = *show_all.get("due").unwrap_or(&false);
    let ready_show = *show_all.get("ready").unwrap_or(&false);
    let pub_show = *show_all.get("published").unwrap_or(&false);
    let due_limit = if due_show { due_items.len() } else { due_items.len().min(4) };
    let ready_limit = if ready_show { ready_items.len() } else { ready_items.len().min(4) };
    let pub_limit = if pub_show { published_items.len() } else { published_items.len().min(4) };

    let subtitle = format!("Sản xuất tự động theo Mode + nhịp đăng YouTube · bây giờ {clock}");
    let eyebrow = format!("Tự động hoá / {timezone}");
    let primary_busy = !run_busy.is_empty();

    html! {
        <>
            <PageHead
                eyebrow={Some(AttrValue::from(eyebrow))}
                title={AttrValue::from("Lịch")}
                sub={Some(AttrValue::from(subtitle))}
            >
                <button type="button" class="ns-btn ns-ghost" onclick={toggle_edit.clone()}>{ "Sửa lịch" }</button>
                <button
                    type="button"
                    class="ns-btn ns-primary"
                    disabled={primary_busy}
                    aria-busy={primary_busy.then_some("true")}
                    onclick={on_run_primary.clone()}
                >
                    { if primary_busy { "Đang gửi…" } else { "Chạy sản xuất ngay →" } }
                </button>
            </PageHead>

            <ErrorNote message={AttrValue::from(schedule.error.clone())} />
            <ErrorNote message={AttrValue::from((*action_error).clone())} />
            { if !notice.is_empty() {
                html! { <p class="ns-notice" role="status">{ (*notice).clone() }</p> }
            } else {
                html! {}
            }}

            { if *run_menu {
                html! {
                    <div class="ns-card ns-card-pad ns-run-menu" role="group" aria-label="Chọn mode để chạy ngay">
                        <span class="ns-eyebrow">{ "Chọn mode để chạy ngay" }</span>
                        { for sorted_modes.iter().map(|m| {
                            let key = m.mode.clone();
                            let cb = on_run_now.clone();
                            let click = Callback::from(move |_: MouseEvent| cb.emit(key.clone()));
                            let label = mode_title(&m.mode, m.label.as_deref());
                            let running = mode_is_active(m);
                            html! {
                                <button
                                    key={m.mode.clone()}
                                    type="button"
                                    class="ns-btn ns-ghost ns-sm"
                                    disabled={running || !run_busy.is_empty()}
                                    onclick={click}
                                >
                                    { format!("Chạy ngay · {label}") }
                                </button>
                            }
                        })}
                    </div>
                }
            } else {
                html! {}
            }}

            { if env.automation.is_some() {
                html! {
                    <>
                        <div class="ns-modes">
                            { for sorted_modes.iter().map(|m| {
                                let key = m.mode.clone();
                                let meta = mode_meta(&key);
                                let title = mode_title(&key, m.label.as_deref());
                                let enabled = m.enabled;
                                let (big, small) = mode_next_text(enabled, m.next_run_at.as_deref(), &m.cron_local, now, off);
                                let toggle_cb = {
                                    let cb = on_toggle_mode.clone();
                                    let key = key.clone();
                                    let cron = m.cron_local.clone();
                                    Callback::from(move |_: MouseEvent| cb.emit((key.clone(), enabled, cron.clone())))
                                };
                                let run_cb = {
                                    let cb = on_run_now.clone();
                                    let key = key.clone();
                                    Callback::from(move |_: MouseEvent| cb.emit(key.clone()))
                                };
                                let config_cb = {
                                    let cb = open_focus.clone();
                                    let target = key.clone();
                                    Callback::from(move |_: MouseEvent| cb.emit(target.clone()))
                                };
                                let running = mode_is_active(m);
                                let run_disabled = !run_busy.is_empty() || running;
                                let run_label = if *run_busy == key {
                                    "Đang gửi…"
                                } else if running {
                                    "Đang chạy…"
                                } else {
                                    "Chạy ngay"
                                };
                                let gate_html = m
                                    .gate
                                    .as_ref()
                                    .and_then(gate_text)
                                    .map(|t| html! {
                                        <div class="ns-m-gate" role="status">
                                            <span class="ns-dot" aria-hidden="true"></span>
                                            { t }
                                        </div>
                                    })
                                    .unwrap_or_else(|| html! {});
                                let cur_html = match m.current_episode.as_ref() {
                                    Some(ep) => current_episode_html(ep, now),
                                    None => {
                                        let blocked = m
                                            .stalled_episodes
                                            .first()
                                            .and_then(|s| {
                                                control.data.as_ref().and_then(|c| {
                                                    c.episodes
                                                        .iter()
                                                        .find(|e| e.id == s.id)
                                                        .map(|e| e.blocked_reason.clone())
                                                })
                                            })
                                            .unwrap_or_default();
                                        stalled_html(m, &blocked, now)
                                    }
                                };
                                let last_html = m
                                    .last_run
                                    .as_ref()
                                    .and_then(|last| {
                                        let line = last_run_line(last, off);
                                        let err = last
                                            .error
                                            .as_deref()
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty());
                                        if line.is_none() && err.is_none() {
                                            return None;
                                        }
                                        Some(html! {
                                            <div class="ns-m-last">
                                                { line.unwrap_or_else(|| "Lần chạy trước: lỗi".to_string()) }
                                                { if let Some(e) = err {
                                                    html! { <span class="ns-gold-text">{ format!(" · {e}") }</span> }
                                                } else { html! {} }}
                                            </div>
                                        })
                                    })
                                    .unwrap_or_else(|| html! {});
                                html! {
                                    <section
                                        key={key.clone()}
                                        class={classes!("ns-card", "ns-modecard", enabled.then_some("ns-on"))}
                                        aria-label={format!("Tự động sản xuất {}", title)}
                                    >
                                        <div class="ns-m-head">
                                            <div class="ns-m-title">
                                                <b>{ title.clone() }</b>
                                                <span>{ meta.hint }</span>
                                            </div>
                                            <Chip
                                                tone={AttrValue::from(if enabled { "ember" } else { "muted" })}
                                            >
                                                { if enabled { "Bật" } else { "Tắt" } }
                                            </Chip>
                                            <button
                                                type="button"
                                                class={classes!("ns-sw2", enabled.then_some("ns-on"))}
                                                aria-pressed={enabled.to_string()}
                                                aria-label={format!("{} lịch hằng ngày · {}", if enabled { "Tắt" } else { "Bật" }, title)}
                                                disabled={!toggle_busy.is_empty()}
                                                onclick={toggle_cb}
                                            ></button>
                                        </div>
                                        <div class="ns-m-next" style={(!enabled).then_some("color: var(--muted)")}>
                                            { big }
                                            <small>{ small }</small>
                                        </div>
                                        { gate_html }
                                        <div class="ns-m-cur">
                                            { cur_html }
                                            { last_html }
                                        </div>
                                        <div class="ns-m-foot">
                                            <button
                                                type="button"
                                                class="ns-btn ns-ghost ns-sm"
                                                disabled={run_disabled}
                                                aria-busy={(*run_busy == key).then_some("true")}
                                                onclick={run_cb}
                                            >
                                                { run_label }
                                            </button>
                                            <button
                                                type="button"
                                                class="ns-btn ns-ghost ns-sm"
                                                aria-expanded={(*edit_open && (*draft).as_ref().map(|d| d.focus == key).unwrap_or(false)).to_string()}
                                                onclick={config_cb}
                                            >
                                                { "Cấu hình" }
                                            </button>
                                        </div>
                                    </section>
                                }
                            })}
                        </div>

                        { if *edit_open {
                            if let Some(d) = (*draft).clone() {
                                let publish_preview = d
                                    .publish_hour
                                    .trim()
                                    .parse::<u32>()
                                    .ok()
                                    .filter(|h| *h <= 23)
                                    .map(|h| format!("→ {h:02}:00 mỗi ngày"))
                                    .unwrap_or_else(|| "0–23".to_string());
                                html! {
                                    <section ref={edit_ref.clone()} tabindex="-1" class="ns-card ns-card-pad ns-edit-card" aria-label="Sửa lịch sản xuất">
                                        <div class="ns-section-head">
                                            <h3 class="ns-h2">{ "Sửa lịch" }</h3>
                                            <span class="ns-eyebrow">{ "Mode A/B/C · nhịp đăng YouTube" }</span>
                                        </div>
                                        { edit_mode_row(&on_draft_event, "flow", d.flow_enabled, &d.flow_cron, d.focus == "flow") }
                                        { edit_mode_row(&on_draft_event, "code", d.code_enabled, &d.code_cron, d.focus == "code") }
                                        { edit_mode_row(&on_draft_event, "gemini", d.gemini_enabled, &d.gemini_cron, d.focus == "gemini") }
                                        <div class={classes!("ns-edit-row", (d.focus == "cadence").then_some("ns-focus"))}>
                                            <label class="ns-edit-check">
                                                <input
                                                    type="checkbox"
                                                    checked={d.cadence_enabled}
                                                    onchange={on_check(&on_draft_event, DraftField::CadenceEnabled)}
                                                />
                                                { "Bật nhịp đăng YouTube" }
                                            </label>
                                            <label class="ns-edit-inline">
                                                { "Giờ đăng (UTC+7) " }
                                                <input
                                                    type="number"
                                                    min="0"
                                                    max="23"
                                                    class="ns-edit-input ns-edit-num"
                                                    value={d.publish_hour.clone()}
                                                    oninput={on_text(&on_draft_event, DraftField::PublishHour)}
                                                    aria-label="Giờ đăng YouTube (0–23)"
                                                />
                                            </label>
                                            <span class="ns-edit-hint">{ publish_preview }</span>
                                        </div>
                                        <div class="ns-actions">
                                            <button
                                                type="button"
                                                class="ns-btn ns-primary ns-sm"
                                                disabled={*save_busy}
                                                aria-busy={(*save_busy).then_some("true")}
                                                onclick={on_save_edit.clone()}
                                            >
                                                { if *save_busy { "Đang lưu…" } else { "Lưu lịch" } }
                                            </button>
                                            <button
                                                type="button"
                                                class="ns-btn ns-ghost ns-sm"
                                                disabled={*save_busy}
                                                onclick={on_cancel_edit.clone()}
                                            >
                                                { "Huỷ" }
                                            </button>
                                        </div>
                                    </section>
                                }
                            } else {
                                html! {}
                            }
                        } else {
                            html! {}
                        }}
                    </>
                }
            } else {
                html! {
                    <EmptyNote
                        title="Chưa có trạng thái tự động sản xuất"
                        hint={Some(AttrValue::from("API /api/schedule chưa trả khối automation."))}
                    />
                }
            }}

            <section class="ns-card ns-card-pad ns-cadence" aria-label="Nhịp đăng YouTube">
                <div>
                    <div class="ns-grp-label" style="margin: 0 0 4px">{ "Nhịp đăng YouTube" }</div>
                    <div class="ns-cadence-main">
                        { cad_main }
                        { if !cad_tail.is_empty() {
                            html! { <span>{ format!(" · {cad_tail}") }</span> }
                        } else {
                            html! {}
                        }}
                    </div>
                </div>
                <div class="ns-cadence-side">
                    <Chip tone={AttrValue::from(if cadence_on { "sage" } else { "muted" })} dot={true}>
                        { if cadence_on { "Đang bật" } else { "Tạm tắt" } }
                    </Chip>
                    <button
                        type="button"
                        class="ns-link ns-link-btn"
                        disabled={cadence.is_none()}
                        onclick={{
                            let cb = open_focus.clone();
                            Callback::from(move |_: MouseEvent| cb.emit("cadence".to_string()))
                        }}
                    >
                        { "Đổi nhịp →" }
                    </button>
                </div>
            </section>

            <section class="ns-card ns-card-pad" aria-label="7 ngày tới">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "7 ngày tới" }</h3>
                    <span class="ns-eyebrow">{ for legend }</span>
                </div>
                <div class="ns-week">
                    { for plan.iter().enumerate().map(|(i, d)| html! {
                        <div key={i} class={classes!("ns-day", d.is_today.then_some("ns-today"))}>
                            <div class="ns-dow">{ d.dow }</div>
                            <div class="ns-dnum">{ format!("{:02}", d.day_num) }</div>
                            <div class="ns-dots">
                                { if d.produces { html! { <i class="ns-prod"></i> } } else { html! {} }}
                                { if d.publishes { html! { <i class="ns-pub"></i> } } else { html! {} }}
                            </div>
                            <div class="ns-dnote">{ &d.note }</div>
                        </div>
                    })}
                </div>
            </section>

            <div class="ns-buckets">
                <section class="ns-card ns-bucket" aria-label="Chờ đăng">
                    <div class="ns-bucket-head">
                        <h3>{ "Chờ đăng" }</h3>
                        <span class="ns-n">{ due_items.len() }</span>
                    </div>
                    <p class="ns-b-detail">{ due_detail }</p>
                    { if due_items.is_empty() {
                        html! { <p class="ns-b-empty">{ "Chưa có tập nào chờ đăng." }</p> }
                    } else {
                        html! {
                            <>
                                { for due_items.iter().take(due_limit).enumerate().map(|(idx, item)| {
                                    let meta = item_meta(BucketKind::Due, item, off);
                                    let extra = match active_task_note(item) {
                                        Some((text, warn)) => html! { <div class={classes!("ns-b-note", warn.then_some("ns-warn"))}>{ text }</div> },
                                        None => html! {},
                                    };
                                    item_row(item, thumb_class(idx), "background: var(--gold)", &meta, extra, link_actions(item))
                                })}
                                { bucket_pager(due_items.len(), due_show, toggle_show("due")) }
                            </>
                        }
                    }}
                </section>

                <section class="ns-card ns-bucket" aria-label="Sẵn sàng đóng gói">
                    <div class="ns-bucket-head">
                        <h3>{ "Sẵn sàng đóng gói" }</h3>
                        <span class="ns-n">{ ready_items.len() }</span>
                        <button
                            type="button"
                            class="ns-link ns-link-btn"
                            disabled={*seo_busy}
                            aria-busy={(*seo_busy).then_some("true")}
                            onclick={on_seo.clone()}
                        >
                            { if *seo_busy { "Đang quét…" } else { "Làm mới SEO" } }
                        </button>
                    </div>
                    <p class="ns-b-detail">{ ready_detail }</p>
                    <p class="ns-b-seo">{ seo_summary }</p>
                    { if ready_items.is_empty() {
                        html! { <p class="ns-b-empty">{ "Chưa có tập nào sẵn sàng đóng gói." }</p> }
                    } else {
                        html! {
                            <>
                                { for ready_items.iter().take(ready_limit).enumerate().map(|(idx, item)| {
                                    let meta = item_meta(BucketKind::Ready, item, off);
                                    let extra = match active_task_note(item) {
                                        Some((text, warn)) => html! { <div class={classes!("ns-b-note", warn.then_some("ns-warn"))}>{ text }</div> },
                                        None => html! {},
                                    };
                                    let task_running = item.active_task.as_ref().and_then(|t| t.state.as_deref()) == Some("running");
                                    let prep_busy = *item_busy == format!("prep:{}", item.id);
                                    let uploading = *item_busy == format!("pub:{}", item.id) || task_running;
                                    let any_busy = !item_busy.is_empty();
                                    let has_pkg = item.youtube_package.as_ref().and_then(|p| p.title_a.as_deref()).is_some_and(|s| !s.trim().is_empty());
                                    let has_thumb = item.thumbnail_url.as_deref().is_some_and(|s| !s.trim().is_empty());
                                    let on_prep_click = {
                                        let cb = on_prepare.clone();
                                        let id = item.id.clone();
                                        Callback::from(move |_: MouseEvent| cb.emit((id.clone(), has_thumb)))
                                    };
                                    let sel_privacy = privacy.get(&item.id).cloned().unwrap_or_else(|| "private".to_string());
                                    let on_priv_change = {
                                        let privacy = privacy.clone();
                                        let id = item.id.clone();
                                        Callback::from(move |e: Event| {
                                            if let Some(sel) = e.target_dyn_into::<web_sys::HtmlSelectElement>() {
                                                let mut next = (*privacy).clone();
                                                next.insert(id.clone(), sel.value());
                                                privacy.set(next);
                                            }
                                        })
                                    };
                                    let on_pub_click = {
                                        let cb = on_publish.clone();
                                        let id = item.id.clone();
                                        Callback::from(move |_: MouseEvent| cb.emit(id.clone()))
                                    };
                                    // FIX-22: biến thể ảnh bìa / tiêu đề (A/B) cho từng tập.
                                    let thumb_sel = thumb_variant.get(&item.id).cloned().unwrap_or_else(|| "a".to_string());
                                    let title_sel = title_variant.get(&item.id).cloned().unwrap_or_else(|| "a".to_string());
                                    let on_thumb_change = {
                                        let thumb_variant = thumb_variant.clone();
                                        let id = item.id.clone();
                                        Callback::from(move |e: Event| {
                                            if let Some(sel) = e.target_dyn_into::<web_sys::HtmlSelectElement>() {
                                                let mut next = (*thumb_variant).clone();
                                                next.insert(id.clone(), sel.value());
                                                thumb_variant.set(next);
                                            }
                                        })
                                    };
                                    let on_title_change = {
                                        let title_variant = title_variant.clone();
                                        let id = item.id.clone();
                                        Callback::from(move |e: Event| {
                                            if let Some(sel) = e.target_dyn_into::<web_sys::HtmlSelectElement>() {
                                                let mut next = (*title_variant).clone();
                                                next.insert(id.clone(), sel.value());
                                                title_variant.set(next);
                                            }
                                        })
                                    };
                                    let prep_label = if prep_busy {
                                        "Đang tạo gói…"
                                    } else if has_pkg {
                                        "Tạo lại gói SEO"
                                    } else {
                                        "Tạo gói SEO"
                                    };
                                    let pub_label = if uploading {
                                        "Đang upload…"
                                    } else {
                                        match sel_privacy.as_str() {
                                            "public" => "Tải lên & công khai",
                                            "unlisted" => "Tải lên không công khai",
                                            _ => "Tải lên YouTube",
                                        }
                                    };
                                    let actions = html! {
                                        <div class="ns-b-actions">
                                            <button
                                                type="button"
                                                class="ns-btn ns-ghost ns-sm"
                                                disabled={any_busy || uploading}
                                                aria-busy={prep_busy.then_some("true")}
                                                onclick={on_prep_click}
                                            >
                                                { prep_label }
                                            </button>
                                            <select
                                                class="ns-b-select"
                                                aria-label="Chế độ đăng YouTube"
                                                value={sel_privacy.clone()}
                                                onchange={on_priv_change}
                                            >
                                                <option value="private" selected={sel_privacy == "private"}>{ format!("Hẹn giờ {publish_hour:02}:00") }</option>
                                                <option value="public" selected={sel_privacy == "public"}>{ "Công khai ngay" }</option>
                                                <option value="unlisted" selected={sel_privacy == "unlisted"}>{ "Không công khai" }</option>
                                            </select>
                                            <select
                                                class="ns-b-select"
                                                aria-label="Biến thể ảnh bìa (A/B)"
                                                value={thumb_sel.clone()}
                                                onchange={on_thumb_change}
                                            >
                                                <option value="a" selected={thumb_sel == "a"}>{ "Ảnh bìa A" }</option>
                                                <option value="b" selected={thumb_sel == "b"}>{ "Ảnh bìa B" }</option>
                                            </select>
                                            <select
                                                class="ns-b-select"
                                                aria-label="Biến thể tiêu đề (A/B)"
                                                value={title_sel.clone()}
                                                onchange={on_title_change}
                                            >
                                                <option value="a" selected={title_sel == "a"}>{ "Tiêu đề A" }</option>
                                                <option value="b" selected={title_sel == "b"}>{ "Tiêu đề B" }</option>
                                            </select>
                                            <button
                                                type="button"
                                                class="ns-btn ns-ghost ns-sm"
                                                disabled={any_busy || uploading}
                                                aria-busy={uploading.then_some("true")}
                                                onclick={on_pub_click}
                                            >
                                                { pub_label }
                                            </button>
                                        </div>
                                    };
                                    item_row(item, thumb_class(idx), "background: var(--muted)", &meta, extra, actions)
                                })}
                                { bucket_pager(ready_items.len(), ready_show, toggle_show("ready")) }
                            </>
                        }
                    }}
                </section>

                <section class="ns-card ns-bucket" aria-label="Đã đăng">
                    <div class="ns-bucket-head">
                        <h3>{ "Đã đăng" }</h3>
                        <span class="ns-n">{ published_items.len() }</span>
                    </div>
                    <p class="ns-b-detail">{ published_detail }</p>
                    { if published_items.is_empty() {
                        html! { <p class="ns-b-empty">{ "Chưa có tập nào đã đăng." }</p> }
                    } else {
                        html! {
                            <>
                                { for published_items.iter().take(pub_limit).enumerate().map(|(idx, item)| {
                                    let meta = item_meta(BucketKind::Published, item, off);
                                    let extra = match active_task_note(item) {
                                        Some((text, warn)) => html! { <div class={classes!("ns-b-note", warn.then_some("ns-warn"))}>{ text }</div> },
                                        None => html! {},
                                    };
                                    item_row(item, thumb_class(idx), "background: var(--sage)", &meta, extra, link_actions(item))
                                })}
                                { bucket_pager(published_items.len(), pub_show, toggle_show("published")) }
                            </>
                        }
                    }}
                </section>
            </div>

            { if let Some(recovery) = env.automation.as_ref().and_then(|a| a.recovery.as_ref()) {
                html! {
                    <p class="ns-recovery">
                        { recovery_line(recovery.enabled, recovery.interval_seconds, recovery.last_scan_at.as_deref(), off) }
                        { if let Some(err) = recovery.last_error.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            html! { <span class="ns-warn">{ format!(" · Lỗi gần nhất: {err}") }</span> }
                        } else { html! {} }}
                    </p>
                }
            } else {
                html! {}
            }}
        </>
    }
}

fn mode_title(key: &str, label: Option<&str>) -> String {
    let meta = mode_meta(key);
    if meta.order != 9 {
        meta.title.to_string()
    } else {
        label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| key.to_string())
    }
}

fn current_episode_html(ep: &AutomationCurrentEpisode, now: i64) -> Html {
    let href = format!("/episodes/{}", ep.id);
    let blocked = ep
        .blocked_reason
        .as_deref()
        .and_then(|r| humanize_blocker(r, now));
    let pct_text = progress_percent(ep.progress.as_ref())
        .map(|p| format!("{:.0}%", p.clamp(0.0, 100.0)))
        .unwrap_or_else(|| "—".to_string());
    // Always use the Vietnamese dictionary; server `status_label` is English ("Assets Approved").
    let label = status_label(&ep.status);
    // Một dòng trạng thái duy nhất: ưu tiên blocker đã humanize thay vì lặp status + blocker.
    let state = match blocked {
        Some(b) => html! { <span class="ns-gold-text">{ format!("{pct_text} · {b}") }</span> },
        None => html! { <span>{ format!("{pct_text} · {label}") }</span> },
    };
    html! {
        <>
            <b><a class="ns-m-ep" href={href.clone()}>{ &ep.title }</a></b>
            { state }
        </>
    }
}

fn stalled_html(mode: &AutomationMode, blocked: &str, now: i64) -> Html {
    let stalled = &mode.stalled_episodes;
    let reason = humanize_blocker(blocked, now).unwrap_or_else(|| "chưa rõ lý do".to_string());
    html! {
        <>
            <b>{ "Chưa có tập nào đang chạy" }</b>
            { match stalled.first() {
                Some(first) => html! {
                    <>
                        <a class="ns-link ns-m-stalled" href={format!("/episodes/{}", first.id)}>
                            { format!("{} tập kẹt · {}", stalled.len(), first.title) }
                        </a>
                        <span class="ns-gold-text">{ format!(" · {reason}") }</span>
                    </>
                },
                None => html! { <span>{ "Sẵn sàng khi tới lịch." }</span> },
            }}
        </>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item() -> ScheduleItem {
        ScheduleItem {
            id: "ep-1".to_string(),
            title: "Test episode".to_string(),
            status: "published".to_string(),
            updated_at: "2026-12-31T03:00:00Z".to_string(),
            publish_at: Some("2026-12-31T10:00:00Z".to_string()),
            youtube_video_id: Some("abc123".to_string()),
            duration_seconds: Some(1160.68),
            size_mb: Some(635.6),
            ..Default::default()
        }
    }

    #[test]
    fn parses_daily_cron_only_for_m_h_star_star_star() {
        assert_eq!(parse_daily_cron("0 9 * * *"), Some((9, 0)));
        assert_eq!(parse_daily_cron("30 17 * * *"), Some((17, 30)));
        assert_eq!(parse_daily_cron("0 24 * * *"), None);
        assert_eq!(parse_daily_cron("60 9 * * *"), None);
        assert_eq!(parse_daily_cron("0 9 * * 1"), None);
        assert_eq!(parse_daily_cron("*/5 9 * * *"), None);
        assert_eq!(parse_daily_cron(""), None);
    }

    #[test]
    fn validates_cron_like_server() {
        assert!(validate_cron_local(true, "0 9 * * *").is_ok());
        assert!(validate_cron_local(true, " 30 23 * * * ").is_ok());
        assert!(validate_cron_local(true, "").is_err());
        assert!(validate_cron_local(false, "").is_ok());
        assert!(validate_cron_local(false, "0 9 * * *").is_ok());
        assert!(validate_cron_local(true, "0 9 * * 1").is_err());
        assert!(validate_cron_local(true, "60 9 * * *").is_err());
        assert!(validate_cron_local(true, "0 24 * * *").is_err());
        assert!(validate_cron_local(true, "a 9 * * *").is_err());
    }

    #[test]
    fn mode_meta_maps_three_modes_in_order() {
        assert_eq!(mode_meta("flow").title, "Mode A · Google Flow");
        assert_eq!(mode_meta("flow").hint, "flow · Omni 1.1 Flash");
        assert_eq!(mode_meta("flow").tone, "ember");
        assert_eq!(mode_meta("code").title, "Mode B · HyperFrames");
        assert_eq!(mode_meta("code").hint, "code · GPU local");
        assert_eq!(mode_meta("gemini").title, "Mode C · Gemini");
        assert_eq!(mode_meta("gemini").hint, "gemini · ảnh + video");
        assert!(mode_meta("flow").order < mode_meta("code").order);
        assert!(mode_meta("code").order < mode_meta("gemini").order);
    }

    #[test]
    fn next_run_text_covers_disabled_waiting_and_soon() {
        let now = 1_800_000_000i64;
        let at = hhmm_local(now + 3600 * 7 + 34 * 60, 420);
        let iso = "2026-12-31T02:00:00Z";
        let (big, small) = mode_next_text(false, Some(iso), "0 9 * * *", now, 420);
        assert_eq!(big, "—");
        assert_eq!(small, "chưa bật lịch hằng ngày");

        let (big, small) = mode_next_text(true, Some(iso), "0 9 * * *", now, 420);
        assert_eq!(big, "09:00");
        assert!(small.starts_with("hằng ngày · "), "{small}");

        let (_, small) = mode_next_text(true, Some(iso), "0 9 * * 1", now, 420);
        assert!(small.starts_with("theo lịch"), "{small}");

        let (big, small) = mode_next_text(true, None, "0 9 * * *", now, 420);
        assert_eq!(big, "—");
        assert_eq!(small, "chưa tính được lần chạy kế tiếp");

        // next run in the past → sắp chạy
        let (_, small) = mode_next_text(true, Some("2020-01-01T00:00:00Z"), "0 9 * * *", now, 420);
        assert_eq!(small, "hằng ngày · sắp chạy");
        let _ = at;
    }

    #[test]
    fn countdown_comes_from_overview_for_future_runs() {
        assert_eq!(countdown_label(0), "sắp chạy");
        assert_eq!(countdown_label(-5), "sắp chạy");
        assert_eq!(countdown_label(30), "dưới 1 phút");
        assert_eq!(countdown_label(3600 * 7 + 34 * 60 + 30), "còn 7 giờ 35 phút");
    }

    #[test]
    fn gate_text_humanizes_known_codes() {
        let busy = AutomationGate {
            code: Some("pipeline_busy".to_string()),
            detail: Some("Một pipeline khác đang giữ guard.".to_string()),
            retry_at: None,
        };
        assert_eq!(
            gate_text(&busy).as_deref(),
            Some("Mode này đang có tập chạy — tự chạy khi xong")
        );
        let quota = AutomationGate {
            code: Some("flow_quota_wait".to_string()),
            detail: None,
            retry_at: None,
        };
        assert_eq!(gate_text(&quota).as_deref(), Some("Chờ quota Google Flow"));
        let other = AutomationGate {
            code: Some("invalid_cron".to_string()),
            detail: Some("cron_local: bad".to_string()),
            retry_at: None,
        };
        assert_eq!(gate_text(&other).as_deref(), Some("Cron không hợp lệ"));
        let vi_detail = AutomationGate {
            code: Some("invalid_cron".to_string()),
            detail: Some("Cron phải là 5 trường".to_string()),
            retry_at: None,
        };
        assert_eq!(gate_text(&vi_detail).as_deref(), Some("Cron phải là 5 trường"));
        let code_only = AutomationGate {
            code: Some("kill_switch".to_string()),
            detail: None,
            retry_at: None,
        };
        assert_eq!(
            gate_text(&code_only).as_deref(),
            Some("Công tắc dừng khẩn đang bật")
        );
        assert_eq!(gate_text(&AutomationGate::default()), None);
    }

    #[test]
    fn cadence_line_renders_vietnamese() {
        let c = CadenceRaw {
            enabled: Some(true),
            cadence: Some("1_episode_per_day".to_string()),
            publish_hour_vn: Some(17),
            publish_minute_vn: Some(0),
            auto_queue_next_free_slot: Some(true),
            timezone: Some("Asia/Ho_Chi_Minh".to_string()),
            ..Default::default()
        };
        assert_eq!(
            cadence_line(&c),
            (
                "1 tập mỗi ngày · 17:00 (UTC+7)".to_string(),
                "tự xếp hàng vào slot trống".to_string()
            )
        );
        let no_queue = CadenceRaw {
            auto_queue_next_free_slot: Some(false),
            ..c.clone()
        };
        assert_eq!(cadence_line(&no_queue).1, "");
        let empty = CadenceRaw::default();
        assert_eq!(cadence_line(&empty).0, "1 tập mỗi ngày · 17:00");
    }

    #[test]
    fn formats_duration_and_size() {
        assert_eq!(duration_mmss(None), "—");
        assert_eq!(duration_mmss(Some(0.0)), "—");
        assert_eq!(duration_mmss(Some(f64::NAN)), "—");
        assert_eq!(duration_mmss(Some(1160.68)), "19:21");
        assert_eq!(duration_mmss(Some(65.0)), "01:05");
        assert_eq!(size_label(None), "—");
        assert_eq!(size_label(Some(635.6)), "636 MB");
        assert_eq!(size_label(Some(66.4)), "66.4 MB");
    }

    #[test]
    fn item_meta_matches_bucket_kind() {
        let mut item = sample_item();
        // publish_at 10:00Z = 17:00 UTC+7, 31/12
        assert_eq!(
            item_meta(BucketKind::Due, &item, 420),
            "17:00 · 31/12 · yt abc123 · 19:21 · 636 MB"
        );
        assert_eq!(
            item_meta(BucketKind::Published, &item, 420),
            "Đã đăng · 17:00 · 31/12 · yt abc123 · 19:21 · 636 MB"
        );
        item.status = "final_approved".to_string();
        item.publish_at = None;
        item.duration_seconds = None;
        item.youtube_video_id = None;
        assert_eq!(item_meta(BucketKind::Ready, &item, 420), "Sẵn sàng đóng gói · 636 MB");
    }

    #[test]
    fn active_task_note_reports_running_and_error() {
        let mut item = sample_item();
        assert_eq!(active_task_note(&item), None);
        item.active_task = Some(crate::types::ScheduleActiveTask {
            state: Some("running".to_string()),
            ..Default::default()
        });
        assert_eq!(
            active_task_note(&item),
            Some(("đang chuẩn bị YouTube…".to_string(), false))
        );
        item.active_task = Some(crate::types::ScheduleActiveTask {
            state: Some("failed".to_string()),
            error: Some("quota exceeded".to_string()),
            ..Default::default()
        });
        assert_eq!(
            active_task_note(&item),
            Some(("Lỗi YouTube: quota exceeded".to_string(), true))
        );
        item.active_task = Some(crate::types::ScheduleActiveTask {
            state: Some("done".to_string()),
            ..Default::default()
        });
        assert_eq!(active_task_note(&item), None);
        item.active_task = Some(crate::types::ScheduleActiveTask {
            state: Some("weird_state".to_string()),
            ..Default::default()
        });
        let note = active_task_note(&item).expect("note");
        assert_eq!(note.0, "Đang xử lý YouTube…");
        assert!(!note.0.contains("weird_state"));
    }

    #[test]
    fn bucket_detail_matches_bucket_filter() {
        assert!(bucket_detail(BucketKind::Ready, None, 17).contains("duyệt bản cuối"));
        assert_eq!(
            bucket_detail(BucketKind::Due, None, 17),
            "Đã upload YouTube, chờ tới 17:00 để tự public."
        );
        // Mô tả server bị bỏ qua vì không khớp điều kiện lọc.
        assert_eq!(
            bucket_detail(BucketKind::Due, Some("server text"), 17),
            "Đã upload YouTube, chờ tới 17:00 để tự public."
        );
        assert!(bucket_detail(BucketKind::Published, Some("  "), 17).contains("public"));
    }

    #[test]
    fn last_run_line_formats_status_and_time() {
        let last = AutomationLastRun {
            status: Some("succeeded".to_string()),
            finished_at: Some("2026-12-31T02:00:00Z".to_string()),
            ..Default::default()
        };
        assert_eq!(last_run_line(&last, 420).as_deref(), Some("Lần chạy trước: Thành công · 09:00"));
        let waiting = AutomationLastRun {
            status: Some("waiting".to_string()),
            ..Default::default()
        };
        assert_eq!(last_run_line(&waiting, 420).as_deref(), Some("Lần chạy trước: Đang chờ"));
        assert_eq!(last_run_line(&AutomationLastRun::default(), 420), None);
        let unknown = AutomationLastRun {
            status: Some("cancelled".to_string()),
            ..Default::default()
        };
        assert_eq!(last_run_line(&unknown, 420).as_deref(), Some("Lần chạy trước: Đã chạy"));
    }

    #[test]
    fn recovery_line_formats_fields() {
        let line = recovery_line(true, Some(300), Some("2026-12-31T03:00:00Z"), 420);
        assert_eq!(line, "Tự phục hồi: bật · quét mỗi 300 giây · lần cuối 10:00");
        assert_eq!(recovery_line(false, None, None, 420), "Tự phục hồi: tắt · lần cuối —");
    }

    #[test]
    fn dow_labels_vietnamese() {
        // 2026-12-31 (epoch day 20818) is a Thursday
        assert_eq!(dow_label(20818), "T5");
        assert_eq!(dow_label(20819), "T6");
        assert_eq!(dow_label(20820), "T7");
        assert_eq!(dow_label(20821), "CN");
        assert_eq!(dow_label(20822), "T2");
    }

    #[test]
    fn week_plan_marks_production_and_publish_days() {
        let plan = week_plan(20818, &[(true, "0 9 * * *"), (false, "0 9 * * *")], true, 17, 0);
        assert_eq!(plan.len(), 7);
        assert_eq!(plan[0].dow, "T5");
        assert_eq!(plan[0].day_num, 31);
        assert!(plan[0].is_today);
        assert_eq!(plan[0].note, "hôm nay");
        assert_eq!(plan[1].day_num, 1);
        assert_eq!(plan[1].dow, "T6");
        assert_eq!(plan[1].note, "09:00");
        assert!(plan.iter().all(|d| d.produces && d.publishes));

        // No enabled mode, cadence on → only publish dots, note falls back to publish time
        let no_prod = week_plan(20818, &[(false, "0 9 * * *")], true, 17, 0);
        assert!(no_prod.iter().all(|d| !d.produces && d.publishes));
        assert_eq!(no_prod[1].note, "17:00");
        assert!(no_prod[0].note == "hôm nay");

        // Everything off → no dots, dash note
        let off = week_plan(20818, &[(false, "0 9 * * *")], false, 17, 0);
        assert!(off.iter().all(|d| !d.produces && !d.publishes));
        assert_eq!(off[2].note, "—");

        // Unsupported cron never marks production days
        let odd = week_plan(20818, &[(true, "0 9 * * 1")], false, 17, 0);
        assert!(odd.iter().all(|d| !d.produces));
    }

    #[test]
    fn run_now_verdict_interprets_success_and_gate_block() {
        let ok = run_now_verdict(&json!({ "ok": true, "run": { "status": "running" } }));
        assert!(ok.is_ok());
        assert!(run_now_verdict(&json!({ "started": true, "mode": "gemini" })).is_ok());
        let blocked = run_now_verdict(&json!({
            "ok": false,
            "gate": { "code": "pipeline_busy", "detail": "mode flow đang giữ guard" }
        }))
        .expect_err("must be blocked");
        assert!(blocked.contains("Mode này đang có tập chạy"));
        assert!(blocked.contains("mode flow đang giữ guard"));
        assert!(run_now_verdict(&json!({ "gate_code": "kill_switch" }))
            .expect_err("must be blocked")
            .contains("Công tắc dừng khẩn"));
        assert!(run_now_verdict(&json!({ "status": "waiting", "detail": "chờ cổng" }))
            .expect_err("waiting is not started")
            .contains("chờ cổng"));
    }

    #[test]
    fn detects_active_runs_across_json_shapes() {
        assert!(!has_active_run(&Value::Null));
        assert!(!has_active_run(&json!({})));
        assert!(has_active_run(&json!("run-1")));
        assert!(has_active_run(&json!({ "id": "run-1" })));
        let running = AutomationMode {
            mode: "flow".to_string(),
            state: "running".to_string(),
            ..Default::default()
        };
        assert!(mode_is_active(&running));
        let waiting = AutomationMode {
            mode: "flow".to_string(),
            state: "waiting".to_string(),
            ..Default::default()
        };
        assert!(!mode_is_active(&waiting));
    }

    #[test]
    fn envelope_deserializes_live_shape() {
        let raw = r#"{
            "generated_at": "2026-12-31T00:00:00Z",
            "cadence": {
                "auto_queue_next_free_slot": true,
                "cadence": "1_episode_per_day",
                "enabled": true,
                "publish_hour_vn": 17,
                "publish_minute_vn": 0,
                "timezone": "Asia/Ho_Chi_Minh"
            },
            "seo_evidence": { "available": true, "videos_analyzed": 20, "top_tags_count": 60 },
            "ready": { "state": "ok", "detail": "ready detail", "items": [{ "id": "a", "title": "Ready one", "status": "final_approved" }] },
            "due": { "state": "ok", "items": [] },
            "published": { "state": "ok", "items": [] },
            "automation": {
                "modes": [{
                    "mode": "flow", "label": "Mode A (Google Flow)", "enabled": true,
                    "cron_local": "0 9 * * *", "next_run_at": "2026-12-31T02:00:00Z",
                    "state": "waiting", "active_run": null,
                    "gate": { "code": "pipeline_busy", "detail": "x" },
                    "last_run": { "status": "waiting" },
                    "stalled_episodes": []
                }],
                "recovery": { "enabled": true, "interval_seconds": 300, "last_scan_at": "2026-12-31T03:00:00Z" }
            }
        }"#;
        let env: ScheduleEnvelope = serde_json::from_str(raw).expect("envelope");
        let cadence = env.cadence.as_ref().expect("cadence");
        assert_eq!(cadence.auto_queue_next_free_slot, Some(true));
        assert_eq!(cadence.publish_hour_vn, Some(17));
        assert_eq!(env.ready.as_ref().map(|b| b.items.len()), Some(1));
        assert_eq!(env.seo_evidence.as_ref().map(|s| s.videos_analyzed), Some(20));
        let auto = env.automation.as_ref().expect("automation");
        assert_eq!(auto.modes.len(), 1);
        assert!(auto.recovery.as_ref().is_some_and(|r| r.enabled));
    }
}
