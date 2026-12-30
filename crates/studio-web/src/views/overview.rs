//! Overview (`/`) — "Tổng quan": hero đang sản xuất, nhịp hôm nay, cần bạn xử lý,
//! KPI và bảng tập gần đây (docs/product/UI_REDESIGN_2026.md §4, mockup 01).
//!
//! Data sources (live, no hardcoded numbers):
//! - `GET /api/control`  → episodes, blocked, counts, schedule fallback
//! - `GET /api/schedule` → automation.modes (current_episode, stage_timeline, next_run_at),
//!   cadence (publish_hour_vn, production_cron_local), ready items
//! - `GET /api/dashboard`→ episode_count, project_count, cost_total, status_counts
//! - `GET /api/kill`     → current kill-switch state (the only real "stop pipeline" switch)

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;

use crate::api::{post_json, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::noir::{
    status_label, Chip, EmptyNote, ErrorNote, LoadingNote, StatusChip,
};
use crate::format::{quota_wait_parts, short_stamp};
use crate::routes::Route;
use crate::types::{
    AutomationMode, ControlPayload, EpisodeBrief, KillSwitchState, SchedulePayload,
};
use crate::views::status_counts::counts_from_map;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct DashboardPayload {
    cost_total: f64,
    episode_count: u64,
    project_count: u64,
    status_counts: HashMap<String, u64>,
}

// ── pure helpers (unit-tested on host) ──────────────────────────────────────

/// Progress percent fallback for an episode that is not the current episode of a mode.
/// Documented in the P1 overview brief.
fn status_percent(status: &str) -> u8 {
    match status {
        "discovered" => 0,
        "script_ready" => 8,
        "assets_ready" => 18,
        "assets_approved" => 35,
        "awaiting_asset_review" => 40,
        "audio_ready" => 55,
        "awaiting_final_review" => 85,
        "final_approved" => 95,
        "completed" => 98,
        "published" => 100,
        _ => 0,
    }
}

fn mode_visual(mode: &str) -> (&'static str, &'static str) {
    match mode {
        "flow" => ("Mode A", "ember"),
        "code" => ("Mode B", "steel"),
        "gemini" => ("Mode C", "violet"),
        _ => ("Khác", "muted"),
    }
}

fn mode_short_name(mode: &str) -> &'static str {
    match mode {
        "flow" => "Mode A · Flow",
        "code" => "Mode B · Code",
        "gemini" => "Mode C · Gemini",
        _ => "Khác",
    }
}

fn mode_display_name(mode: &str) -> &'static str {
    match mode {
        "flow" => "Mode A · Google Flow",
        "code" => "Mode B · HyperFrames",
        "gemini" => "Mode C · Gemini",
        _ => "Khác",
    }
}

fn stage_label(step: &str, fallback: Option<&str>) -> String {
    if let Some(label) = fallback.map(str::trim).filter(|s| !s.is_empty()) {
        return label.to_string();
    }
    match step {
        "rewrite" => "Viết lời".to_string(),
        "storyboard" => "Storyboard".to_string(),
        "assets" => "Ảnh".to_string(),
        "audio" => "Audio".to_string(),
        "video" => "Video".to_string(),
        "assemble" => "Dựng final".to_string(),
        "package" => "Đóng gói".to_string(),
        _ => "Khác".to_string(),
    }
}

fn stage_class(state: &str) -> &'static str {
    match state {
        "done" | "complete" | "completed" => "ns-done",
        "current" | "active" | "running" => "ns-active",
        "failed" | "blocked" | "error" => "ns-blocked",
        _ => "ns-pending",
    }
}

fn stage_sub(state: &str) -> &'static str {
    match state {
        "done" | "complete" | "completed" => "xong",
        "current" | "active" | "running" => "đang chạy",
        "failed" | "blocked" | "error" => "bị chặn",
        _ => "chờ",
    }
}

/// `minute hour dom month dow` → `(hour, minute)`.
fn parse_cron_hm(cron: &str) -> Option<(u32, u32)> {
    let mut it = cron.split_whitespace();
    let minute: u32 = it.next()?.parse().ok()?;
    let hour: u32 = it.next()?.parse().ok()?;
    if minute > 59 || hour > 23 {
        return None;
    }
    Some((hour, minute))
}

fn pct_of_day(hour: u32, minute: u32) -> f64 {
    ((hour.min(23) * 60 + minute.min(59)) as f64) / 1440.0 * 100.0
}

/// Hinnant's civil-from-days / days-from-civil (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Parse ISO-8601 `YYYY-MM-DDTHH:MM[:SS[.fff]](Z|±HH:MM)` into epoch seconds (UTC).
pub(crate) fn parse_iso_epoch_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let (date_part, time_part) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let mut d = date_part.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (time, offset_min) = if let Some(stripped) = time_part.strip_suffix('Z') {
        (stripped, 0i64)
    } else if let Some(idx) = time_part.rfind(['+', '-']) {
        let (t, off) = time_part.split_at(idx);
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let mut it = off[1..].split(':');
        let oh: i64 = it.next()?.parse().ok()?;
        let om: i64 = it.next().unwrap_or("0").parse().ok()?;
        (t, sign * (oh * 60 + om))
    } else {
        (time_part, 0)
    };
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mm: i64 = t.next()?.parse().ok()?;
    let ss: i64 = t
        .next()
        .unwrap_or("0")
        .split('.')
        .next()
        .unwrap_or("0")
        .parse()
        .ok()?;
    if hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss - offset_min * 60)
}

pub(crate) fn hhmm_local(epoch_secs: i64, offset_min: i64) -> String {
    let sod = (epoch_secs + offset_min * 60).rem_euclid(86_400);
    format!("{:02}:{:02}", sod / 3600, (sod % 3600) / 60)
}

pub(crate) fn ddmm_local(epoch_secs: i64, offset_min: i64) -> String {
    let days = (epoch_secs + offset_min * 60).div_euclid(86_400);
    let (_, month, day) = civil_from_days(days);
    format!("{day:02}/{month:02}")
}

pub(crate) fn countdown_label(secs: i64) -> String {
    if secs <= 0 {
        return "sắp chạy".to_string();
    }
    if secs < 60 {
        return "dưới 1 phút".to_string();
    }
    let total_min = (secs + 59) / 60;
    let (h, m) = (total_min / 60, total_min % 60);
    if h == 0 {
        format!("còn {m} phút")
    } else if h < 24 {
        if m == 0 {
            format!("còn {h} giờ")
        } else {
            format!("còn {h} giờ {m} phút")
        }
    } else {
        format!("còn {} ngày {} giờ", h / 24, h % 24)
    }
}

fn short_left(secs: i64) -> String {
    if secs < 60 {
        return "dưới 1 phút".to_string();
    }
    let total_min = (secs + 59) / 60;
    let (h, m) = (total_min / 60, total_min % 60);
    if h == 0 {
        format!("{m} phút")
    } else if m == 0 {
        format!("{h} giờ")
    } else {
        format!("{h} giờ {m} phút")
    }
}

fn mode_time_text(enabled: bool, next_run_at: Option<&str>, now_secs: i64, offset_min: i64) -> String {
    if !enabled {
        return "tắt".to_string();
    }
    let Some(at) = next_run_at.and_then(parse_iso_epoch_secs) else {
        return "chưa có lịch".to_string();
    };
    let clock = hhmm_local(at, offset_min);
    if at <= now_secs {
        format!("{clock} · sắp chạy")
    } else {
        format!("{clock} · {}", countdown_label(at - now_secs))
    }
}

/// Humanize a `blocked_reason` (`flow_quota_wait:<kind>:<until_epoch>` → Vietnamese).
/// Unknown reasons pass through unchanged; empty → None.
pub(crate) fn humanize_blocker(reason: &str, now_secs: i64) -> Option<String> {
    let raw = reason.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some((kind, until)) = quota_wait_parts(raw) {
        let kind_title = match kind {
            "video" => "Video",
            "ảnh" => "Ảnh",
            other => other,
        };
        let left = until - now_secs;
        return Some(if left <= 0 {
            format!("{kind_title} tạm dừng — chờ quota Google Flow · sắp thử lại")
        } else {
            format!(
                "{kind_title} tạm dừng — chờ quota Google Flow · thử lại sau {}",
                short_left(left)
            )
        });
    }
    let lower = raw.to_ascii_lowercase();
    let label = if lower.starts_with("starting_frame_unavailable") {
        "Thiếu ảnh khởi đầu"
    } else if lower.starts_with("missing_scene_spec") {
        "Thiếu đặc tả scene"
    } else if lower.starts_with("gemini_missing_asset") {
        "Thiếu tệp đầu vào Gemini"
    } else if lower.starts_with("gemini_quota") {
        "Chờ quota Gemini"
    } else if lower.starts_with("gemini_contract") {
        "Lỗi hợp đồng Gemini"
    } else if lower.starts_with("manual_hold") {
        "Đang giữ thủ công"
    } else if lower.starts_with("manual_media_required") {
        "Cần xử lý media thủ công"
    } else if lower.contains("insufficient credits") || lower.contains("http 402") {
        "Hết credit nhà cung cấp"
    } else if lower.contains("provider error") {
        "Lỗi nhà cung cấp"
    } else if lower.contains("failed") {
        "Tập đang ở trạng thái lỗi"
    } else {
        "Đang chờ xử lý tự động"
    };
    Some(label.to_string())
}

pub(crate) fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn attn_row(count: u64, tone: &'static str, title: String, sub: &str, href: &str) -> Html {
    html! {
        <li>
            <a class="ns-attn" href={href.to_string()}>
                <span class={classes!("ns-attn-ic", tone)}>{ count }</span>
                <span class="ns-attn-tx">
                    <b>{ title }</b>
                    <span>{ sub.to_string() }</span>
                </span>
                <span class="ns-chev" aria-hidden="true">{ "›" }</span>
            </a>
        </li>
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn now_epoch_secs() -> i64 {
    (js_sys::Date::now() / 1000.0).floor() as i64
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn now_epoch_secs() -> i64 {
    0
}

/// Minutes east of UTC for the viewer's local timezone (VN = 420).
#[cfg(target_arch = "wasm32")]
pub(crate) fn local_offset_minutes() -> i64 {
    -(js_sys::Date::new_0().get_timezone_offset() as i64)
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn local_offset_minutes() -> i64 {
    420
}

// ── component ───────────────────────────────────────────────────────────────

#[function_component(OverviewView)]
pub fn overview_view() -> Html {
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(30_000));
    let schedule = use_resource::<SchedulePayload>(Some("schedule".to_string()), Some(30_000));
    let dashboard = use_resource::<DashboardPayload>(Some("dashboard".to_string()), Some(30_000));
    let kill = use_resource::<KillSwitchState>(Some("kill".to_string()), Some(30_000));

    let stopping = use_state(|| false);
    let action_error = use_state(String::new);
    let action_notice = use_state(String::new);
    let kill_active = kill.data.as_ref().map(|k| k.active).unwrap_or(false);

    let on_toggle_pipeline = {
        let stopping = stopping.clone();
        let action_error = action_error.clone();
        let action_notice = action_notice.clone();
        let r_control = control.refresh.clone();
        let r_schedule = schedule.refresh.clone();
        let r_dash = dashboard.refresh.clone();
        let r_kill = kill.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if *stopping {
                return;
            }
            let next_active = !kill_active;
            let prompt = if next_active {
                "Dừng pipeline? Hệ thống sẽ tạm dừng tự động (công tắc dừng khẩn) cho tới khi bạn mở lại."
            } else {
                "Mở lại hệ thống sản xuất tự động?"
            };
            let confirmed = web_sys::window()
                .and_then(|w| w.confirm_with_message(prompt).ok())
                .unwrap_or(false);
            if !confirmed {
                return;
            }
            stopping.set(true);
            action_error.set(String::new());
            action_notice.set(String::new());
            let stopping = stopping.clone();
            let action_error = action_error.clone();
            let action_notice = action_notice.clone();
            let r_control = r_control.clone();
            let r_schedule = r_schedule.clone();
            let r_dash = r_dash.clone();
            let r_kill = r_kill.clone();
            spawn_local(async move {
                let body = json!({
                    "active": next_active,
                    "reason": if next_active { "Tạm dừng từ màn Tổng quan" } else { "" },
                });
                match post_json::<_, Value>("kill", &body).await {
                    Ok(_) => {
                        action_notice.set(if next_active {
                            "Đã dừng pipeline — hệ thống tạm dừng. Mở lại tại đây hoặc trong Cài đặt."
                                .to_string()
                        } else {
                            "Đã mở lại hệ thống sản xuất tự động.".to_string()
                        });
                        r_control.emit(());
                        r_schedule.emit(());
                        r_dash.emit(());
                        r_kill.emit(());
                    }
                    Err(msg) => action_error.set(if msg.is_empty() {
                        "Không gửi được lệnh dừng pipeline.".to_string()
                    } else {
                        msg
                    }),
                }
                stopping.set(false);
            });
        })
    };

    let now = now_epoch_secs();
    let off = local_offset_minutes();

    let cdata = control.data.as_ref();
    let sdata = schedule.data.as_ref();
    let ddata = dashboard.data.as_ref();

    let errors: Vec<String> = [
        control.error.clone(),
        schedule.error.clone(),
        dashboard.error.clone(),
    ]
    .into_iter()
    .filter(|e| !e.is_empty())
    .collect();
    let any_data = cdata.is_some() || sdata.is_some() || ddata.is_some();
    let any_loading = control.loading || schedule.loading || dashboard.loading;
    if !any_data && any_loading {
        return html! {
            <>
                { for errors.iter().map(|e| html! { <ErrorNote message={AttrValue::from(e.clone())} /> }) }
                <LoadingNote />
            </>
        };
    }

    let episodes: &[EpisodeBrief] = cdata.map(|c| c.episodes.as_slice()).unwrap_or(&[]);
    let modes: Vec<AutomationMode> = sdata
        .and_then(|s| s.automation.as_ref())
        .map(|a| a.modes.clone())
        .unwrap_or_default();

    let active_mode = modes
        .iter()
        .find(|m| m.enabled && m.current_episode.is_some())
        .or_else(|| modes.iter().find(|m| m.current_episode.is_some()));
    let active_ep = active_mode.and_then(|m| m.current_episode.as_ref());
    let matched_ep = active_ep.and_then(|a| episodes.iter().find(|e| e.id == a.id));

    let mut current_pct: HashMap<&str, u8> = HashMap::new();
    for m in &modes {
        if let Some(ep) = &m.current_episode {
            if let Some(p) = ep.progress.as_ref().and_then(|p| p.percent) {
                current_pct.insert(ep.id.as_str(), p.round().clamp(0.0, 100.0) as u8);
            }
        }
    }

    let status_counts: HashMap<String, u64> = match ddata {
        Some(d) if !d.status_counts.is_empty() => d.status_counts.clone(),
        _ => {
            let mut m: HashMap<String, u64> = HashMap::new();
            for e in episodes {
                *m.entry(e.status.clone()).or_insert(0) += 1;
            }
            m
        }
    };
    let sc = counts_from_map(&status_counts);

    let episode_count = ddata
        .map(|d| d.episode_count)
        .filter(|&n| n > 0)
        .or_else(|| cdata.map(|c| c.counts.episodes))
        .unwrap_or(episodes.len() as u64);
    let project_count = ddata
        .map(|d| d.project_count)
        .filter(|&n| n > 0)
        .or_else(|| cdata.map(|c| c.counts.projects))
        .unwrap_or(0);
    let cost_total = ddata
        .map(|d| d.cost_total)
        .filter(|&c| c > 0.0)
        .unwrap_or_else(|| episodes.iter().map(|e| e.cost_total).sum());
    let in_pipeline = sc.producing;

    let awaiting_final = sc.awaiting_final_review as u64;
    let awaiting_asset = sc.awaiting_asset_review as u64;
    let ready_count = sdata
        .and_then(|s| s.ready.as_ref())
        .map(|b| b.items.len() as u64)
        .unwrap_or(0);
    let blocked_count = cdata.map(|c| c.blocked.len() as u64).unwrap_or(0);
    let attn_total = awaiting_final + awaiting_asset + ready_count + blocked_count;

    // Rhythm ruler markers.
    let cadence = sdata.and_then(|s| s.cadence.as_ref());
    let ctrl_sched = cdata.and_then(|c| c.schedule.as_ref());
    let prod_hm = cadence
        .and_then(|c| c.production_cron_local.as_deref())
        .and_then(parse_cron_hm)
        .or_else(|| {
            ctrl_sched
                .and_then(|s| s.production_cron_local.as_deref())
                .and_then(parse_cron_hm)
        });
    let pub_hm = cadence
        .and_then(|c| c.publish_hour_vn)
        .or_else(|| ctrl_sched.and_then(|s| s.publish_hour_vn))
        .map(|h| (h, 0u32));
    let tz_label = cadence
        .and_then(|c| c.timezone.as_deref())
        .map(|tz| {
            if tz.contains("Ho_Chi_Minh") {
                "UTC+7".to_string()
            } else {
                tz.to_string()
            }
        })
        .unwrap_or_else(|| "UTC+7".to_string());
    let local_sod = (now + off * 60).rem_euclid(86_400);
    let now_h = (local_sod / 3600) as u32;
    let now_m = ((local_sod % 3600) / 60) as u32;
    let now_pct = pct_of_day(now_h, now_m);

    let mode_rows: Vec<AutomationMode> = if modes.is_empty() {
        ["flow", "code", "gemini"]
            .iter()
            .map(|m| AutomationMode {
                mode: (*m).to_string(),
                ..Default::default()
            })
            .collect()
    } else {
        modes.clone()
    };

    let mut recent: Vec<&EpisodeBrief> = episodes.iter().collect();
    recent.sort_by(|a, b| {
        let ka = parse_iso_epoch_secs(&a.updated_at).unwrap_or(i64::MIN);
        let kb = parse_iso_epoch_secs(&b.updated_at).unwrap_or(i64::MIN);
        kb.cmp(&ka)
    });
    recent.truncate(5);

    // ── Hero (active production or CTA) ─────────────────────────────────────
    let hero = if let (Some(mode), Some(cur)) = (active_mode, active_ep) {
        let mode_raw = mode.mode.as_str();
        let (_, mode_tone) = mode_visual(mode_raw);
        let status = cur.status.as_str();
        let blocked = cur.blocked_reason.as_deref().unwrap_or("");
        let pct = cur
            .progress
            .as_ref()
            .and_then(|p| p.percent)
            .map(|v| v.round().clamp(0.0, 100.0) as i64)
            .unwrap_or(status_percent(status) as i64);
        let scene_total = matched_ep.map(|e| e.scene_count).unwrap_or(0);
        let pct_sub = if scene_total > 0 {
            format!("hoàn tất · scene {scene_total}")
        } else {
            "hoàn tất".to_string()
        };
        let quota_block = blocked.contains("flow_quota_wait");
        let sub = if quota_block {
            "Pipeline tự chạy 7 bước. Đang chờ quota Google Flow — sẽ tự thử lại, không cần làm gì."
                .to_string()
        } else {
            "Pipeline tự chạy 7 bước — các cổng tự động duyệt, bạn chỉ cần xem khi tập sẵn sàng."
                .to_string()
        };
        let blocker_text = humanize_blocker(blocked, now);
        let updated = matched_ep
            .map(|e| e.updated_at.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| cdata.map(|c| c.generated_at.as_str()).filter(|s| !s.is_empty()));
        let cost = matched_ep.map(|e| e.cost_total);
        let current_step = cur
            .progress
            .as_ref()
            .and_then(|p| p.current_step.clone())
            .filter(|s| !s.is_empty());
        let thumb = matched_ep
            .and_then(|e| e.thumbnail_url.clone())
            .filter(|s| !s.is_empty());
        let timeline = &cur.stage_timeline;

        html! {
            <section class="ns-card ns-hero" aria-label="Tập đang sản xuất">
                <div class="ns-hero-top">
                    <Chip tone="ember" dot={true}>{ "Đang sản xuất" }</Chip>
                    <Chip tone={AttrValue::from(mode_tone)}>{ mode_short_name(mode_raw) }</Chip>
                    <StatusChip
                        status={AttrValue::from(status.to_string())}
                        blocked_reason={AttrValue::from(blocked.to_string())}
                    />
                    <Chip tone="muted">{ format!("Tập #{}", short_id(&cur.id)) }</Chip>
                </div>

                <div class="ns-hero-grid">
                    <div>
                        <h2 class="ns-hero-title">{ cur.title.clone() }</h2>
                        <p class="ns-hero-sub">{ sub }</p>
                    </div>
                    <div class="ns-hero-pct">
                        <b>{ format!("{pct}%") }</b>
                        <span>{ pct_sub }</span>
                    </div>
                </div>

                { if !timeline.is_empty() {
                    html! {
                        <div class="ns-spine-wrap">
                            <ol class="ns-spine">
                                { for timeline.iter().map(|st| {
                                    let cls = classes!("ns-step", stage_class(&st.state));
                                    let label = stage_label(&st.step, st.label.as_deref());
                                    let sub = if stage_class(&st.state) == "ns-blocked" && quota_block {
                                        "chờ quota"
                                    } else {
                                        stage_sub(&st.state)
                                    };
                                    html! {
                                        <li key={st.step.clone()} class={cls}>
                                            <span class="ns-node"></span>
                                            <span class="ns-st-name">{ label }</span>
                                            <span class="ns-st-sub">{ sub }</span>
                                        </li>
                                    }
                                })}
                            </ol>
                        </div>
                    }
                } else {
                    html! {}
                }}

                <div class="ns-hero-meta">
                    { if scene_total > 0 {
                        html! { <span>{ "Scene " }<b>{ scene_total }</b></span> }
                    } else {
                        html! {}
                    }}
                    { if let Some(step) = current_step {
                        html! { <span>{ "Bước " }<b>{ step }</b></span> }
                    } else {
                        html! {}
                    }}
                    { if let Some(c) = cost {
                        html! { <span>{ "Chi phí " }<b>{ format!("${c:.2}") }</b></span> }
                    } else {
                        html! {}
                    }}
                    { if let Some(u) = updated {
                        html! { <span>{ "Cập nhật " }<b>{ short_stamp(Some(u)) }</b></span> }
                    } else {
                        html! {}
                    }}
                    { if let Some(t) = blocker_text {
                        html! { <span class="ns-warn">{ format!("⚠ {t}") }</span> }
                    } else {
                        html! {}
                    }}
                    { if kill_active {
                        html! { <span class="ns-warn">{ "⚠ Hệ thống đang tạm dừng (công tắc dừng khẩn)" }</span> }
                    } else {
                        html! {}
                    }}
                </div>

                <div class="ns-strip" aria-hidden="true">
                    { for (0..5).map(|i| {
                        let cls = match i {
                            0 => "ns-frame",
                            1 => "ns-frame ns-f2",
                            2 => "ns-frame ns-f3",
                            3 => "ns-frame ns-f4",
                            _ => "ns-frame ns-f5",
                        };
                        match thumb.as_ref().filter(|_| i == 0) {
                            Some(url) => html! {
                                <div class={cls}>
                                    <img
                                        src={url.clone()}
                                        alt=""
                                        style="position:absolute;inset:0;width:100%;height:100%;object-fit:cover"
                                    />
                                </div>
                            },
                            None => html! { <div class={cls}></div> },
                        }
                    })}
                </div>

                <div class="ns-actions">
                    <AppLink route={Route::EpisodeDetail { id: cur.id.clone() }} class="ns-btn ns-primary">
                        { "Mở buồng sản xuất " }
                        <span aria-hidden="true">{ "→" }</span>
                    </AppLink>
                    <AppLink route={Route::Schedule} class="ns-btn ns-ghost">
                        { "Xem lịch chạy" }
                    </AppLink>
                    <button
                        type="button"
                        class="ns-btn ns-danger"
                        disabled={*stopping}
                        onclick={on_toggle_pipeline.clone()}
                    >
                        { if *stopping {
                            "Đang gửi…"
                        } else if kill_active {
                            "Mở lại hệ thống"
                        } else {
                            "Dừng pipeline"
                        }}
                    </button>
                </div>
            </section>
        }
    } else {
        let next_enabled = modes.iter().find(|m| m.enabled && m.next_run_at.is_some());
        let cta_sub = match next_enabled {
            Some(m) => format!(
                "Lần chạy kế tiếp: {} — {}.",
                mode_display_name(&m.mode),
                mode_time_text(true, m.next_run_at.as_deref(), now, off)
            ),
            None => "Không có lịch nào đang bật — bật Mode trong mục Lịch để pipeline tự chạy."
                .to_string(),
        };
        html! {
            <section class="ns-card ns-hero" aria-label="Chưa có tập đang chạy">
                <div class="ns-hero-top">
                    <Chip tone="muted" dot={true}>{ "Chưa sản xuất" }</Chip>
                    { if kill_active {
                        html! { <Chip tone="gold" dot={true}>{ "Hệ thống tạm dừng" }</Chip> }
                    } else {
                        html! {}
                    }}
                </div>
                <div class="ns-hero-grid">
                    <div>
                        <h2 class="ns-hero-title">{ "Chưa có tập nào đang chạy" }</h2>
                        <p class="ns-hero-sub">{ cta_sub }</p>
                    </div>
                </div>
                <div class="ns-actions">
                    <AppLink route={Route::Episodes} class="ns-btn ns-primary">
                        { "Mở danh sách tập " }
                        <span aria-hidden="true">{ "→" }</span>
                    </AppLink>
                    <AppLink route={Route::Schedule} class="ns-btn ns-ghost">
                        { "Xem lịch chạy" }
                    </AppLink>
                    { if kill_active {
                        html! {
                            <button
                                type="button"
                                class="ns-btn ns-danger"
                                disabled={*stopping}
                                onclick={on_toggle_pipeline.clone()}
                            >
                                { if *stopping { "Đang gửi…" } else { "Mở lại hệ thống" } }
                            </button>
                        }
                    } else {
                        html! {}
                    }}
                </div>
            </section>
        }
    };

    // ── Rhythm card (right column of hero row) ──────────────────────────────
    let rhythm = html! {
        <section class="ns-card ns-card-pad" aria-label="Nhịp hôm nay">
            <div class="ns-section-head">
                <h2 class="ns-h2">{ "Nhịp hôm nay" }</h2>
                <span class="ns-eyebrow">{ tz_label }</span>
            </div>
            <div class="ns-ruler" aria-hidden="true">
                <div class="ns-ruler-line"></div>
                { for [("0%", "00"), ("25%", "06"), ("50%", "12"), ("75%", "18"), ("100%", "24")]
                    .iter()
                    .map(|(left, label)| html! {
                        <div class="ns-ruler-tick" style={format!("left:{left}")}>
                            <span>{ *label }</span>
                        </div>
                    })
                }
                <div class="ns-marker ns-now" style={format!("left:{now_pct:.1}%")}>
                    <em>{ format!("{now_h:02}:{now_m:02}") }</em>
                </div>
                { if let Some((h, m)) = prod_hm {
                    html! {
                        <div class="ns-marker ns-prod" style={format!("left:{:.1}%", pct_of_day(h, m))}>
                            <em>{ format!("{h:02}:{m:02} · SX") }</em><i></i>
                        </div>
                    }
                } else {
                    html! {}
                }}
                { if let Some((h, m)) = pub_hm {
                    html! {
                        <div class="ns-marker ns-pub" style={format!("left:{:.1}%", pct_of_day(h, m))}>
                            <em>{ format!("{h:02}:{m:02} · Đăng") }</em><i></i>
                        </div>
                    }
                } else {
                    html! {}
                }}
            </div>
            { for mode_rows.iter().map(|m| {
                let on = m.enabled;
                html! {
                    <div key={m.mode.clone()} class={classes!("ns-mode-row", on.then_some("ns-on"))}>
                        <span class="ns-sw" aria-hidden="true"></span>
                        <span class="ns-mname">{ mode_display_name(&m.mode) }</span>
                        <span class="ns-mtime">{ mode_time_text(on, m.next_run_at.as_deref(), now, off) }</span>
                    </div>
                }
            })}
        </section>
    };

    // ── Needs attention ─────────────────────────────────────────────────────
    let mut attn_rows: Vec<Html> = Vec::new();
    if awaiting_final > 0 {
        attn_rows.push(attn_row(
            awaiting_final,
            "ns-ember",
            format!("{awaiting_final} tập chờ bạn duyệt cuối"),
            "Đã có master · chờ bạn xem",
            "/episodes?trangthai=awaiting_final_review",
        ));
    }
    if awaiting_asset > 0 {
        attn_rows.push(attn_row(
            awaiting_asset,
            "ns-gold",
            format!("{awaiting_asset} tập chờ duyệt ảnh"),
            "Ảnh khởi đầu cần duyệt",
            "/episodes?trangthai=awaiting_asset_review",
        ));
    }
    if ready_count > 0 {
        attn_rows.push(attn_row(
            ready_count,
            "ns-sage",
            format!("{ready_count} tập sẵn sàng đóng gói"),
            "Tạo SEO + thumbnail + lên lịch",
            "/schedule",
        ));
    }
    if blocked_count > 0 {
        attn_rows.push(attn_row(
            blocked_count,
            "ns-gold",
            format!("{blocked_count} tập đang bị chặn"),
            "Xem lý do và thử lại",
            "/episodes?trangthai=blocked",
        ));
    }
    let attention = html! {
        <section class="ns-card ns-card-pad" aria-label="Cần bạn xử lý">
            <div class="ns-section-head">
                <h2 class="ns-h2">{ "Cần bạn xử lý" }</h2>
                { if attn_total > 0 {
                    html! { <Chip tone="ember">{ attn_total }</Chip> }
                } else {
                    html! {}
                }}
            </div>
            { if attn_rows.is_empty() {
                html! {
                    <p class="ns-empty" style="padding:14px 4px;text-align:left">
                        { "Không có việc nào cần bạn — pipeline đang tự lo." }
                    </p>
                }
            } else {
                html! { <ul class="ns-list">{ for attn_rows }</ul> }
            }}
        </section>
    };

    // ── KPIs ────────────────────────────────────────────────────────────────
    let kpis = html! {
        <div class="ns-kpis">
            <div class="ns-card ns-kpi">
                <div class="ns-k-label">{ "Trong studio" }</div>
                <div class="ns-k-val">
                    <b>{ episode_count }</b>
                    <small>{ format!("tập · {project_count} kênh") }</small>
                </div>
                <div class="ns-k-foot">
                    { format!("{} đã đăng · {} sẵn sàng", sc.published, sc.ready) }
                </div>
            </div>
            <div class="ns-card ns-kpi ns-ember">
                <div class="ns-k-label">{ "Đang sản xuất" }</div>
                <div class="ns-k-val">
                    <b>{ in_pipeline }</b>
                    <small>{ "tập" }</small>
                </div>
                <div class="ns-k-foot">
                    { if sc.producing == 0 {
                        "Chưa có tập nào đang sản xuất".to_string()
                    } else {
                        sc.producing_breakdown()
                    } }
                </div>
            </div>
            <div class="ns-card ns-kpi ns-gold">
                <div class="ns-k-label">{ "Chờ duyệt cuối" }</div>
                <div class="ns-k-val">
                    <b>{ awaiting_final }</b>
                    <small>{ "tập" }</small>
                </div>
                <div class="ns-k-foot">{ "Chờ bạn xem trước khi đăng" }</div>
            </div>
            <div class="ns-card ns-kpi ns-sage">
                <div class="ns-k-label">{ "Chi phí tích luỹ" }</div>
                <div class="ns-k-val">
                    <b>{ format!("${cost_total:.2}") }</b>
                </div>
                <div class="ns-k-foot">{ format!("Toàn bộ {episode_count} tập") }</div>
            </div>
        </div>
    };

    // ── Recent episodes ─────────────────────────────────────────────────────
    let recent_card = html! {
        <section class="ns-card ns-card-pad" aria-label="Tập gần đây">
            <div class="ns-section-head">
                <h2 class="ns-h2">{ "Tập gần đây" }</h2>
                <a class="ns-link" href="/episodes">{ format!("Xem tất cả {episode_count} tập →") }</a>
            </div>
            { if recent.is_empty() {
                html! {
                    <EmptyNote
                        title="Chưa có tập nào"
                        hint={Some(AttrValue::from("Thêm truyện hoặc chạy lịch để bắt đầu."))}
                    />
                }
            } else {
                html! {
                    <div class="ns-table" role="table" aria-label="Tập gần đây">
                        <div class="ns-t-row ns-head" role="row">
                            <span>{ "Tập" }</span>
                            <span>{ "Mode" }</span>
                            <span>{ "Trạng thái" }</span>
                            <span class="ns-c-prog">{ "Tiến độ" }</span>
                            <span class="ns-c-date" style="text-align:right">{ "Ngày" }</span>
                        </div>
                        { for recent.iter().map(|ep| {
                            let mode_raw = ep.production_mode.as_deref().unwrap_or("");
                            let (chip_label, tone) = mode_visual(mode_raw);
                            let mode_txt = mode_short_name(mode_raw);
                            let (pct, bar_cls, prog_text) = if ep.status == "published" {
                                let when = ep
                                    .youtube
                                    .as_ref()
                                    .and_then(|y| y.publish_at.as_deref())
                                    .and_then(parse_iso_epoch_secs)
                                    .map(|e| format!("{} · YouTube", hhmm_local(e, off)));
                                (
                                    100u8,
                                    "ns-bar ns-sage",
                                    when.unwrap_or_else(|| "Đã đăng · YouTube".to_string()),
                                )
                            } else {
                                let pct = current_pct
                                    .get(ep.id.as_str())
                                    .copied()
                                    .unwrap_or_else(|| status_percent(&ep.status));
                                let label = status_label(&ep.status);
                                let bar = if pct >= 95 {
                                    "ns-bar ns-sage"
                                } else if !ep.blocked_reason.is_empty()
                                    || ep.status.starts_with("awaiting_")
                                {
                                    "ns-bar ns-gold"
                                } else {
                                    "ns-bar"
                                };
                                (pct, bar, format!("{pct}% · {label}"))
                            };
                            let date = parse_iso_epoch_secs(&ep.updated_at)
                                .map(|e| ddmm_local(e, off))
                                .unwrap_or_else(|| "—".to_string());
                            html! {
                                <AppLink
                                    key={ep.id.clone()}
                                    route={Route::EpisodeDetail { id: ep.id.clone() }}
                                    class="ns-t-row"
                                >
                                    <span class="ns-t-title">
                                        <b title={ep.title.clone()}>{ ep.title.clone() }</b>
                                        <span>{ format!("{} · {}", short_id(&ep.id), mode_txt) }</span>
                                    </span>
                                    <span>
                                        <Chip tone={AttrValue::from(tone)}>{ chip_label }</Chip>
                                    </span>
                                    <span>
                                        <StatusChip
                                            status={AttrValue::from(ep.status.clone())}
                                            blocked_reason={AttrValue::from(ep.blocked_reason.clone())}
                                        />
                                    </span>
                                    <span class="ns-bar-row ns-c-prog">
                                        <span>{ prog_text }</span>
                                        <span class={bar_cls}>
                                            <i style={format!("width:{pct}%")}></i>
                                        </span>
                                    </span>
                                    <span class="ns-t-date ns-c-date">{ date }</span>
                                </AppLink>
                            }
                        })}
                    </div>
                }
            }}
        </section>
    };

    html! {
        <>
            <h1 class="ns-sr">{ "Tổng quan" }</h1>
            { for errors.iter().map(|e| html! { <ErrorNote message={AttrValue::from(e.clone())} /> }) }
            { if !action_error.is_empty() {
                html! { <ErrorNote message={(*action_error).clone()} /> }
            } else {
                html! {}
            }}
            { if !action_notice.is_empty() {
                html! { <p class="ns-loading" role="status">{ (*action_notice).clone() }</p> }
            } else {
                html! {}
            }}
            <div class="ns-grid-2">
                { hero }
                <div class="ns-stack">
                    { attention }
                    { rhythm }
                </div>
            </div>
            { kpis }
            { recent_card }
        </>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_percent_matches_documented_table() {
        let cases = [
            ("discovered", 0),
            ("script_ready", 8),
            ("assets_ready", 18),
            ("assets_approved", 35),
            ("awaiting_asset_review", 40),
            ("audio_ready", 55),
            ("awaiting_final_review", 85),
            ("final_approved", 95),
            ("completed", 98),
            ("published", 100),
            ("unknown_stage", 0),
        ];
        for (status, expected) in cases {
            assert_eq!(status_percent(status), expected, "{status}");
        }
    }

    #[test]
    fn mode_labels_and_tones() {
        assert_eq!(mode_visual("flow"), ("Mode A", "ember"));
        assert_eq!(mode_visual("code"), ("Mode B", "steel"));
        assert_eq!(mode_visual("gemini"), ("Mode C", "violet"));
        assert_eq!(mode_visual("other"), ("Khác", "muted"));
        assert_eq!(mode_short_name("flow"), "Mode A · Flow");
        assert_eq!(mode_display_name("code"), "Mode B · HyperFrames");
        assert_eq!(mode_display_name("gemini"), "Mode C · Gemini");
    }

    #[test]
    fn parses_iso_timestamps_and_formats_local() {
        // 2026-12-31T02:00:00Z == 09:00 in UTC+7
        let epoch = parse_iso_epoch_secs("2026-12-31T02:00:00Z").expect("epoch");
        assert_eq!(epoch, 1_798_682_400);
        assert_eq!(hhmm_local(epoch, 420), "09:00");
        assert_eq!(hhmm_local(epoch, 0), "02:00");
        assert_eq!(ddmm_local(epoch, 420), "31/12");

        // offsets equivalent: 09:00+07:00 == 02:00Z
        let plus7 = parse_iso_epoch_secs("2026-12-31T09:00:00+07:00").expect("plus7");
        assert_eq!(plus7, epoch);
        let frac = parse_iso_epoch_secs("2026-12-30T13:21:40.108190+00:00").expect("frac");
        assert_eq!(frac, 1_798_636_900);
        assert_eq!(ddmm_local(frac, 420), "30/12");
        assert_eq!(parse_iso_epoch_secs("not-a-date"), None);
        assert_eq!(parse_iso_epoch_secs(""), None);
    }

    #[test]
    fn countdown_and_mode_time_text() {
        assert_eq!(countdown_label(0), "sắp chạy");
        assert_eq!(countdown_label(30), "dưới 1 phút");
        assert_eq!(countdown_label(5 * 60), "còn 5 phút");
        assert_eq!(countdown_label(7 * 3600 + 34 * 60), "còn 7 giờ 34 phút");
        assert_eq!(countdown_label(2 * 3600), "còn 2 giờ");
        assert_eq!(countdown_label(26 * 3600), "còn 1 ngày 2 giờ");

        let next = "2026-12-31T02:00:00Z";
        let now = 1_798_682_400 - (7 * 3600 + 34 * 60);
        assert_eq!(mode_time_text(true, Some(next), now, 420), "09:00 · còn 7 giờ 34 phút");
        assert_eq!(mode_time_text(false, Some(next), now, 420), "tắt");
        assert_eq!(mode_time_text(true, None, now, 420), "chưa có lịch");
        assert_eq!(
            mode_time_text(true, Some(next), 1_798_682_500, 420),
            "09:00 · sắp chạy"
        );
    }

    #[test]
    fn humanizes_blockers() {
        let now = 1_798_640_000_i64;
        let until = now + 15 * 60;
        let text = humanize_blocker(&format!("flow_quota_wait:video:{until}"), now).expect("text");
        assert!(text.contains("Video"), "{text}");
        assert!(text.contains("quota Google Flow"), "{text}");
        assert!(text.contains("15 phút"), "{text}");

        let image = humanize_blocker(&format!("flow_quota_wait:image:{}", now + 3600), now)
            .expect("image text");
        assert!(image.contains("Ảnh"), "{image}");
        assert!(image.contains("1 giờ"), "{image}");

        assert_eq!(humanize_blocker("", now), None);
        assert_eq!(
            humanize_blocker("some raw reason", now).as_deref(),
            Some("Đang chờ xử lý tự động")
        );
    }

    #[test]
    fn stage_helpers_and_cron() {
        assert_eq!(stage_label("rewrite", None), "Viết lời");
        assert_eq!(stage_label("assemble", None), "Dựng final");
        assert_eq!(stage_label("video", Some("Video")), "Video");
        assert_eq!(stage_label("my_step", None), "Khác");
        assert_eq!(
            humanize_blocker("starting_frame_unavailable: scene 4", 0).as_deref(),
            Some("Thiếu ảnh khởi đầu")
        );
        assert_eq!(humanize_blocker("gemini_quota", 0).as_deref(), Some("Chờ quota Gemini"));
        assert_eq!(
            humanize_blocker("missing_scene_spec", 0).as_deref(),
            Some("Thiếu đặc tả scene")
        );
        assert_eq!(
            humanize_blocker("episode status is failed", 0).as_deref(),
            Some("Tập đang ở trạng thái lỗi")
        );
        assert_eq!(
            humanize_blocker(
                "Provider error: HTTP 402 từ https://api.example/v1/tts: {\"error\":\"insufficient credits\"}",
                0
            )
            .as_deref(),
            Some("Hết credit nhà cung cấp")
        );
        assert_eq!(stage_class("done"), "ns-done");
        assert_eq!(stage_class("current"), "ns-active");
        assert_eq!(stage_class("failed"), "ns-blocked");
        assert_eq!(stage_class("pending"), "ns-pending");
        assert_eq!(stage_sub("done"), "xong");

        assert_eq!(parse_cron_hm("0 9 * * *"), Some((9, 0)));
        assert_eq!(parse_cron_hm("15 6 * * *"), Some((6, 15)));
        assert_eq!(parse_cron_hm("* * * * *"), None);
        assert_eq!(parse_cron_hm("90 9 * * *"), None);
        assert!((pct_of_day(9, 0) - 37.5).abs() < 1e-9);
        assert!((pct_of_day(17, 0) - 70.833).abs() < 0.01);
    }

    #[test]
    fn pipeline_count_uses_shared_buckets() {
        let mut map = HashMap::new();
        for (k, v) in [
            ("discovered", 3u64),
            ("assets_ready", 8),
            ("assets_approved", 2),
            ("awaiting_asset_review", 2),
            ("awaiting_final_review", 8),
            ("audio_ready", 4),
            ("final_approved", 7),
            ("published", 1),
        ] {
            map.insert(k.to_string(), v);
        }
        let c = counts_from_map(&map);
        // Producing: discovered + assets_ready + assets_approved + audio_ready.
        assert_eq!(c.producing, 17);
        assert_eq!(c.review, 10);
        assert_eq!(c.ready, 7);
        assert_eq!(c.published, 1);
        assert_eq!(c.awaiting_final_review, 8);
        assert_eq!(c.awaiting_asset_review, 2);
        assert_eq!(short_id("d61b0c1f-385f-42bb"), "d61b0c1f");
        assert_eq!(short_id("abc"), "abc");
    }
}
