//! Danh sách tập (`/episodes`) — "Tập": tìm kiếm, lọc trạng thái/mode, bảng tập và phân trang
//! (docs/product/UI_REDESIGN_2026.md §4, mockup 03).
//!
//! Data source: `GET /api/control` → `episodes[]` (`EpisodeBrief`), polled every 30s.
//! Lọc/sắp xếp/phân trang hoàn toàn client-side. Query param `trangthai` (bucket trạng thái
//! hoặc raw API status) và `mode` (flow|code|gemini) khởi tạo bộ lọc khi vào từ màn Tổng quan.

use serde_json::Value;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement, KeyboardEvent, MouseEvent};
use yew::prelude::*;
use yew_router::prelude::{use_navigator, Navigator};

use crate::api::{post_json, use_query_param, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::noir::{
    mode_label, status_display, Chip, EmptyNote, ErrorNote, LoadingNote, PageHead, StatusChip,
};
use crate::format::format_vn_int;
use crate::routes::Route;
use crate::types::{AutomationMode, ControlPayload, EpisodeBrief, SchedulePayload};
use crate::views::status_counts::{bucket_of, counts, Bucket};

const PAGE_SIZE: usize = 8;

// ── pure helpers (unit-tested on host) ──────────────────────────────────────

/// Filter chips in display order; `None` = "Tất cả". Buckets come from `status_counts` (FIX-04).
const BUCKET_CHIPS: [(&str, Option<Bucket>); 5] = [
    ("Tất cả", None),
    ("Đang sản xuất", Some(Bucket::Producing)),
    ("Chờ duyệt", Some(Bucket::Review)),
    ("Sẵn sàng", Some(Bucket::Ready)),
    ("Đã đăng", Some(Bucket::Published)),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StatusFilter {
    All,
    Bucket(Bucket),
    Raw(String),
}

impl StatusFilter {
    fn from_param(raw: &str) -> Self {
        // Chỉ các status thuộc đúng bucket đặt tên (Chờ duyệt / Sẵn sàng / Đã đăng) mới gộp vào
        // bucket; status lẻ trong pipeline (assets_ready, audio_ready…) giữ thành filter raw.
        match raw.trim() {
            "" => Self::All,
            "awaiting_final_review" | "awaiting_asset_review" | "awaiting_script_review" => {
                Self::Bucket(Bucket::Review)
            }
            "final_approved" | "completed" | "scheduled" => Self::Bucket(Bucket::Ready),
            "published" => Self::Bucket(Bucket::Published),
            other => Self::Raw(other.to_string()),
        }
    }
}

fn matches_status(ep: &EpisodeBrief, filter: &StatusFilter) -> bool {
    match filter {
        StatusFilter::All => true,
        StatusFilter::Bucket(bucket) => bucket_of(&ep.status) == *bucket,
        StatusFilter::Raw(raw) => match raw.as_str() {
            // Overview links `?trangthai=blocked` — match anything the UI would flag as blocked.
            "blocked" => {
                !ep.blocked_reason.is_empty() || matches!(ep.status.as_str(), "failed" | "error")
            }
            _ => ep.status == *raw,
        },
    }
}

fn raw_label(raw: &str) -> String {
    if raw == "blocked" {
        return "Bị chặn".to_string();
    }
    status_display(raw, "").0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeFilter {
    All,
    Flow,
    Code,
    Gemini,
}

impl ModeFilter {
    const ALL: [ModeFilter; 4] = [Self::All, Self::Flow, Self::Code, Self::Gemini];

    fn label(self) -> &'static str {
        match self {
            Self::All => "Mọi mode",
            Self::Flow => "A · Flow",
            Self::Code => "B · Code",
            Self::Gemini => "C · Gemini",
        }
    }

    fn from_param(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "flow" => Self::Flow,
            "code" => Self::Code,
            "gemini" => Self::Gemini,
            _ => Self::All,
        }
    }

    fn matches(self, mode: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Flow => mode == Some("flow"),
            Self::Code => mode == Some("code"),
            Self::Gemini => mode == Some("gemini"),
        }
    }
}

/// (label, tone) cho mode chip. `None`/lạ → "—" muted.
pub fn mode_chip(mode: Option<&str>) -> (&'static str, &'static str) {
    match mode {
        Some("flow") => ("Mode A", "ember"),
        Some("code") => ("Mode B", "steel"),
        Some("gemini") => ("Mode C", "violet"),
        _ => ("—", "muted"),
    }
}

/// Progress percent fallback — cùng bảng với overview (`views/overview.rs`).
pub fn status_percent(status: &str) -> u8 {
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

/// Nhãn ngắn cho cột Tiến độ (cột chỉ rộng 100px).
fn progress_label(ep: &EpisodeBrief) -> String {
    if ep.blocked_reason.contains("flow_quota_wait") {
        return "chờ quota".to_string();
    }
    match ep.status.as_str() {
        "awaiting_final_review" => "chờ bạn duyệt".to_string(),
        "awaiting_asset_review" => "chờ duyệt ảnh".to_string(),
        "final_approved" | "completed" => "sẵn sàng".to_string(),
        _ => status_display(&ep.status, &ep.blocked_reason).0,
    }
}

/// (percent, bar class, progress text) cho một dòng bảng.
pub fn percent_for(ep: &EpisodeBrief, offset_min: i64) -> (u8, &'static str, String) {
    if ep.status == "published" {
        let when = ep
            .youtube
            .as_ref()
            .and_then(|y| y.publish_at.as_deref())
            .and_then(parse_iso_epoch_secs)
            .map(|e| format!("{} · YouTube", hhmm_local(e, offset_min)));
        return (
            100,
            "ns-bar ns-sage",
            when.unwrap_or_else(|| "Đã đăng · YouTube".to_string()),
        );
    }
    let pct = status_percent(&ep.status);
    let bar = if matches!(ep.status.as_str(), "final_approved" | "completed" | "scheduled") {
        "ns-bar ns-sage"
    } else if ep.status.starts_with("awaiting_") || !ep.blocked_reason.is_empty() {
        "ns-bar ns-gold"
    } else {
        // running / failed / error / still producing → ember (default `.ns-bar i`).
        "ns-bar"
    };
    let label = if let Some(qc) = ep.qc_overall {
        format!("{pct}% · QC {qc:.1}/10")
    } else {
        format!("{pct}% · {}", progress_label(ep))
    };
    (pct, bar, label)
}

/// Lọc + sắp xếp `updated_at` giảm dần. Tìm kiếm không phân biệt hoa thường theo title hoặc id.
pub(crate) fn filter_episodes<'a>(
    episodes: &'a [EpisodeBrief],
    status: &StatusFilter,
    mode: ModeFilter,
    query: &str,
) -> Vec<&'a EpisodeBrief> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<&EpisodeBrief> = episodes
        .iter()
        .filter(|ep| matches_status(ep, status))
        .filter(|ep| mode.matches(ep.production_mode.as_deref()))
        .filter(|ep| {
            q.is_empty() || ep.title.to_lowercase().contains(&q) || ep.id.to_lowercase().contains(&q)
        })
        .collect();
    out.sort_by(|a, b| {
        let ka = parse_iso_epoch_secs(&a.updated_at).unwrap_or(i64::MIN);
        let kb = parse_iso_epoch_secs(&b.updated_at).unwrap_or(i64::MIN);
        kb.cmp(&ka)
    });
    out
}

fn distinct_projects(episodes: &[EpisodeBrief]) -> usize {
    let mut ids: Vec<&str> = episodes.iter().map(|e| e.project_id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.len()
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

// ── date helpers (cùng thuật toán với overview) ─────────────────────────────

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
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

/// Parse ISO-8601 `YYYY-MM-DDTHH:MM[:SS[.fff]](Z|±HH:MM)` → epoch giây (UTC).
fn parse_iso_epoch_secs(raw: &str) -> Option<i64> {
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

fn hhmm_local(epoch_secs: i64, offset_min: i64) -> String {
    let sod = (epoch_secs + offset_min * 60).rem_euclid(86_400);
    format!("{:02}:{:02}", sod / 3600, (sod % 3600) / 60)
}

fn ddmm_local(epoch_secs: i64, offset_min: i64) -> String {
    let days = (epoch_secs + offset_min * 60).div_euclid(86_400);
    let (_, month, day) = civil_from_days(days);
    format!("{day:02}/{month:02}")
}

/// Minutes east of UTC cho múi giờ người xem (VN = 420).
#[cfg(target_arch = "wasm32")]
fn local_offset_minutes() -> i64 {
    -(js_sys::Date::new_0().get_timezone_offset() as i64)
}
#[cfg(not(target_arch = "wasm32"))]
fn local_offset_minutes() -> i64 {
    420
}

// ── tạo tập mới ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateMode {
    Flow,
    Code,
    Gemini,
}

impl CreateMode {
    fn slug(self) -> &'static str {
        match self {
            Self::Flow => "flow",
            Self::Code => "code",
            Self::Gemini => "gemini",
        }
    }
    fn from_slug(s: &str) -> Self {
        match s {
            "gemini" => Self::Gemini,
            "code" => Self::Code,
            _ => Self::Flow,
        }
    }
    fn endpoint(self) -> &'static str {
        match self {
            Self::Flow => "episodes/mode-a",
            Self::Code => "episodes",
            Self::Gemini => "episodes/mode-c",
        }
    }
}

/// FIX-21: Mode B (code) tạo tập thường rồi dựng bằng mã — cần project hiện có.
#[derive(serde::Serialize)]
struct CodeCreateBody {
    project_id: String,
    title: String,
    source_url: String,
    source_text: String,
    production_mode: &'static str,
}

#[derive(serde::Serialize)]
struct AutoRunBody {
    approve_all: bool,
}

/// Project hiện tại suy từ danh sách tập (server tạo tập cần project tồn tại).
/// FIX-25: `?taomoi=1` mở hộp thoại Tập mới.
pub(crate) fn wants_create_dialog(param: &str) -> bool {
    param.trim() == "1"
}

/// Hộp thoại Tập mới (dựng được cả khi `/api/control` chưa trả về — vd. mở `/mode-a` lúc API chậm).
fn create_dialog_html(
    create_open: &UseStateHandle<bool>,
    refresh: Callback<()>,
    navigator: Option<Navigator>,
    default_mode: CreateMode,
    project_id: String,
) -> Html {
    if !**create_open {
        return html! {};
    }
    let on_close = {
        let create_open = create_open.clone();
        Callback::from(move |_: ()| create_open.set(false))
    };
    let on_created = {
        let create_open = create_open.clone();
        Callback::from(move |ep: CreatedEpisode| {
            create_open.set(false);
            refresh.emit(());
            if let Some(nav) = navigator.clone() {
                if !ep.id.is_empty() {
                    nav.push(&Route::EpisodeDetail { id: ep.id.clone() });
                }
            }
            let _ = ep.title;
        })
    };
    html! { <CreateDialog on_close={on_close} on_created={on_created} {default_mode} {project_id} /> }
}

pub(crate) fn current_project_id(episodes: &[crate::types::EpisodeBrief]) -> String {
    episodes
        .iter()
        .map(|e| e.project_id.trim())
        .find(|id| !id.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Mode mặc định cho dialog tạo tập: lấy mode đang bật trong `/api/schedule`
/// (ưu tiên Flow, rồi Gemini; không có dữ liệu → Flow).
pub(crate) fn default_create_mode(modes: &[AutomationMode]) -> CreateMode {
    let enabled = |slug: &str| modes.iter().any(|m| m.enabled && m.mode == slug);
    if enabled("flow") || !enabled("gemini") {
        CreateMode::Flow
    } else {
        CreateMode::Gemini
    }
}

pub fn validate_create_input(title: &str, source_text: &str) -> &'static str {
    if title.trim().is_empty() {
        return "Cần có tiêu đề tập.";
    }
    if source_text.trim().is_empty() {
        return "Cần có nội dung truyện.";
    }
    ""
}

#[derive(serde::Serialize)]
struct FlowCreateBody {
    project_id: String,
    title: String,
    source_url: String,
    source_text: String,
}

#[derive(serde::Serialize)]
struct GeminiCreateBody {
    title: String,
    source_url: String,
    source_text: String,
    approve_all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
struct CreatedEpisode {
    id: String,
    title: String,
}

#[derive(Properties, PartialEq)]
struct CreateDialogProps {
    on_close: Callback<()>,
    on_created: Callback<CreatedEpisode>,
    default_mode: CreateMode,
    project_id: String,
}

#[function_component(CreateDialog)]
fn create_dialog(props: &CreateDialogProps) -> Html {
    let mode = use_state(|| props.default_mode);
    let title = use_state(String::new);
    let source_url = use_state(String::new);
    let source_text = use_state(String::new);
    let auto_run = use_state(|| true);
    let busy = use_state(|| false);
    let error = use_state(String::new);
    let title_ref = use_node_ref();

    {
        let title_ref = title_ref.clone();
        use_effect_with((), move |_| {
            if let Some(input) = title_ref.cast::<HtmlInputElement>() {
                let _ = input.focus();
            }
            || ()
        });
    }

    let on_mode = {
        let mode = mode.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                mode.set(CreateMode::from_slug(&sel.value()));
            }
        })
    };
    let on_title = {
        let title = title.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(el) = e.target_dyn_into::<HtmlInputElement>() {
                title.set(el.value());
            }
        })
    };
    let on_url = {
        let source_url = source_url.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(el) = e.target_dyn_into::<HtmlInputElement>() {
                source_url.set(el.value());
            }
        })
    };
    let on_text = {
        let source_text = source_text.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(el) = e.target_dyn_into::<HtmlTextAreaElement>() {
                source_text.set(el.value());
            }
        })
    };

    let on_auto_run = {
        let auto_run = auto_run.clone();
        Callback::from(move |e: Event| {
            if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
                auto_run.set(input.checked());
            }
        })
    };

    let on_submit = {
        let mode = mode.clone();
        let title = title.clone();
        let source_url = source_url.clone();
        let source_text = source_text.clone();
        let auto_run = auto_run.clone();
        let project_id = props.project_id.clone();
        let busy = busy.clone();
        let error = error.clone();
        let on_created = props.on_created.clone();
        Callback::from(move |e: SubmitEvent| {
            e.prevent_default();
            if *busy {
                return;
            }
            let invalid = validate_create_input(&title, &source_text);
            if !invalid.is_empty() {
                error.set(invalid.to_string());
                return;
            }
            let chosen = *mode;
            let t = title.trim().to_string();
            let url = source_url.trim().to_string();
            let text = source_text.trim().to_string();
            let run_now = *auto_run && chosen == CreateMode::Flow;
            let project_id = project_id.clone();
            let busy = busy.clone();
            let error = error.clone();
            let on_created = on_created.clone();
            busy.set(true);
            error.set(String::new());
            spawn_local(async move {
                let result = match chosen {
                    CreateMode::Flow => {
                        let body = FlowCreateBody { project_id: String::new(), title: t, source_url: url, source_text: text };
                        let created = post_json::<_, CreatedEpisode>(chosen.endpoint(), &body).await;
                        if let (Ok(ep), true) = (&created, run_now) {
                            if !ep.id.is_empty() {
                                let _ = post_json::<_, Value>(
                                    &format!("episodes/{}/resume", ep.id),
                                    &AutoRunBody { approve_all: true },
                                )
                                .await;
                            }
                        }
                        created
                    }
                    CreateMode::Code => {
                        let body = CodeCreateBody {
                            project_id,
                            title: t,
                            source_url: url,
                            source_text: text,
                            production_mode: "code",
                        };
                        post_json::<_, CreatedEpisode>(chosen.endpoint(), &body).await
                    }
                    CreateMode::Gemini => {
                        let body = GeminiCreateBody { title: t, source_url: url, source_text: text, approve_all: true };
                        post_json::<_, CreatedEpisode>(chosen.endpoint(), &body).await
                    }
                };
                match result {
                    Ok(ep) => on_created.emit(ep),
                    Err(msg) => error.set(msg),
                }
                busy.set(false);
            });
        })
    };

    let on_close = {
        let on_close = props.on_close.clone();
        Callback::from(move |_: MouseEvent| on_close.emit(()))
    };
    let on_key = {
        let on_close = props.on_close.clone();
        Callback::from(move |e: KeyboardEvent| {
            if e.key() == "Escape" {
                on_close.emit(());
            }
        })
    };
    let stop = Callback::from(|e: MouseEvent| e.stop_propagation());

    html! {
        <div class="ns-palette-backdrop ns-create-backdrop" onclick={on_close.clone()} onkeydown={on_key}>
            <form
                class="ns-create"
                role="dialog"
                aria-modal="true"
                aria-label="Tạo tập mới"
                onsubmit={on_submit}
                onclick={stop.clone()}
                onkeydown={{
                    let on_close = props.on_close.clone();
                    Callback::from(move |e: KeyboardEvent| {
                        if e.key() == "Escape" {
                            on_close.emit(());
                        }
                        e.stop_propagation();
                    })
                }}
            >
                <div class="ns-section-head">
                    <h2 class="ns-h2">{ "Tập mới" }</h2>
                    <span class="ns-eyebrow">{ "nhập truyện để bắt đầu" }</span>
                </div>
                <div class="ns-create-field">
                    <label for="create-mode">{ "Cách sản xuất" }</label>
                    <select id="create-mode" class="ns-edit-input ns-create-input" onchange={on_mode}>
                        <option value="flow" selected={*mode == CreateMode::Flow}>{ "Mode A · Google Flow" }</option>
                        <option value="code" selected={*mode == CreateMode::Code}>{ "Mode B · dựng bằng mã" }</option>
                        <option value="gemini" selected={*mode == CreateMode::Gemini}>{ "Mode C · Gemini (code + LLM)" }</option>
                    </select>
                </div>
                { if *mode == CreateMode::Flow {
                    html! {
                        <label class="ns-create-check">
                            <input type="checkbox" checked={*auto_run} onchange={on_auto_run} />
                            <span>{ "Tự chạy ngay sau khi tạo (không chờ duyệt)" }</span>
                        </label>
                    }
                } else {
                    html! {}
                }}
                <div class="ns-create-field">
                    <label for="create-title">{ "Tiêu đề tập" }</label>
                    <input
                        ref={title_ref}
                        id="create-title"
                        class="ns-edit-input ns-create-input"
                        type="text"
                        required={true}
                        maxlength="200"
                        value={(*title).clone()}
                        oninput={on_title}
                        placeholder="Tiêu đề horror episode"
                    />
                </div>
                <div class="ns-create-field">
                    <label for="create-source-url">{ "URL nguồn (tuỳ chọn)" }</label>
                    <input
                        id="create-source-url"
                        class="ns-edit-input ns-create-input"
                        type="text"
                        maxlength="2000"
                        value={(*source_url).clone()}
                        oninput={on_url}
                    />
                </div>
                <div class="ns-create-field">
                    <label for="create-content">{ "Nội dung truyện" }</label>
                    <textarea
                        id="create-content"
                        class="ns-edit-input ns-create-input ns-create-text"
                        rows="8"
                        required={true}
                        maxlength="100000"
                        value={(*source_text).clone()}
                        oninput={on_text}
                        placeholder="Dán nội dung truyện hoặc brief episode"
                    ></textarea>
                </div>
                { if error.is_empty() { html! {} } else { html! { <p class="ns-create-err" role="alert">{ (*error).clone() }</p> } } }
                <div class="ns-create-actions">
                    <button type="button" class="ns-btn ns-ghost" onclick={on_close}>{ "Huỷ" }</button>
                    <button type="submit" class="ns-btn ns-primary" disabled={*busy}>
                        { if *busy { "Đang tạo tập…" } else { "Tạo tập" } }
                    </button>
                </div>
            </form>
        </div>
    }
}

// ── component ───────────────────────────────────────────────────────────────

#[function_component(EpisodesView)]
pub fn episodes_view() -> Html {
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(30_000));
    let schedule = use_resource::<SchedulePayload>(Some("schedule".to_string()), Some(60_000));
    let create_open = use_state(|| false);
    let navigator = use_navigator();
    let q_status = use_query_param("trangthai");
    let q_mode = use_query_param("mode");
    let q_create = use_query_param("taomoi");

    let status_filter = use_state(|| StatusFilter::from_param(&q_status));
    let mode_filter = use_state(|| ModeFilter::from_param(&q_mode));
    let search = use_state(String::new);
    let page = use_state(|| 1usize);

    // Query param đổi (vd. link từ Tổng quan) → nạp lại bộ lọc tương ứng.
    {
        let status_filter = status_filter.clone();
        let page = page.clone();
        use_effect_with(q_status.clone(), move |q| {
            let next = StatusFilter::from_param(q);
            if *status_filter != next {
                status_filter.set(next);
                page.set(1);
            }
        });
    }
    {
        let mode_filter = mode_filter.clone();
        let page = page.clone();
        use_effect_with(q_mode.clone(), move |q| {
            let next = ModeFilter::from_param(q);
            if *mode_filter != next {
                mode_filter.set(next);
                page.set(1);
            }
        });
    }
    // FIX-25: `/mode-a` → `/episodes?taomoi=1` tự mở hộp thoại Tập mới (một lần theo giá trị param).
    {
        let create_open = create_open.clone();
        use_effect_with(q_create.clone(), move |q| {
            if wants_create_dialog(q) && !*create_open {
                create_open.set(true);
            }
        });
    }

    let error_note = if control.error.is_empty() {
        html! {}
    } else {
        html! { <ErrorNote message={AttrValue::from(control.error.clone())} /> }
    };
    let default_mode = default_create_mode(
        &schedule
            .data
            .as_ref()
            .and_then(|s| s.automation.as_ref())
            .map(|a| a.modes.as_slice())
            .unwrap_or(&[]),
    );

    let Some(cdata) = control.data.as_ref() else {
        let dialog = create_dialog_html(
            &create_open,
            control.refresh.clone(),
            navigator.clone(),
            default_mode,
            String::new(),
        );
        return html! {
            <>
                { error_note }
                { if control.loading { html! { <LoadingNote /> } } else { html! {} }}
                { dialog }
            </>
        };
    };

    let episodes = cdata.episodes.as_slice();
    let off = local_offset_minutes();
    let counts = counts(episodes);
    let project_count = if cdata.counts.projects > 0 {
        cdata.counts.projects as usize
    } else {
        distinct_projects(episodes)
    };
    let sub = format!(
        "{} tập · {} kênh · {} đang sản xuất · {} chờ bạn duyệt",
        format_vn_int(episodes.len()),
        format_vn_int(project_count),
        format_vn_int(counts.producing),
        format_vn_int(counts.review)
    );

    let open_create = {
        let create_open = create_open.clone();
        Callback::from(move |_: MouseEvent| create_open.set(true))
    };
    let head = html! {
        <PageHead title="Tập" sub={Some(AttrValue::from(sub))}>
            <button type="button" class="ns-btn ns-primary" onclick={open_create}>
                { "＋ Tập mới" }
            </button>
        </PageHead>
    };
    let dialog = create_dialog_html(
        &create_open,
        control.refresh.clone(),
        navigator.clone(),
        default_mode,
        current_project_id(episodes),
    );

    if episodes.is_empty() {
        return html! {
            <>
                { error_note }
                { head }
                { dialog }
                <EmptyNote
                    title="Chưa có tập nào — bắt đầu bằng ＋ Tập mới"
                    hint={Some(AttrValue::from("Nhập truyện hoặc bật lịch tự động trong mục Lịch."))}
                />
            </>
        };
    }

    let filtered = filter_episodes(episodes, &status_filter, *mode_filter, &search);
    let total_pages = filtered.len().div_ceil(PAGE_SIZE).max(1);
    let cur_page = (*page).clamp(1, total_pages);
    let start = (cur_page - 1) * PAGE_SIZE;
    let end = (start + PAGE_SIZE).min(filtered.len());

    // ── handlers ────────────────────────────────────────────────────────────
    let on_search = {
        let search = search.clone();
        let page = page.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
                search.set(input.value());
                page.set(1);
            }
        })
    };
    let make_status_cb = |target: StatusFilter| {
        let status_filter = status_filter.clone();
        let page = page.clone();
        Callback::from(move |_: MouseEvent| {
            status_filter.set(target.clone());
            page.set(1);
        })
    };
    let make_mode_cb = |target: ModeFilter| {
        let mode_filter = mode_filter.clone();
        let page = page.clone();
        Callback::from(move |_: MouseEvent| {
            mode_filter.set(target);
            page.set(1);
        })
    };
    let clear_filters = {
        let status_filter = status_filter.clone();
        let mode_filter = mode_filter.clone();
        let search = search.clone();
        let page = page.clone();
        Callback::from(move |_: MouseEvent| {
            status_filter.set(StatusFilter::All);
            mode_filter.set(ModeFilter::All);
            search.set(String::new());
            page.set(1);
        })
    };

    // ── filters ─────────────────────────────────────────────────────────────
    let filters = html! {
        <div class="ns-filters">
            <label class="ns-search">
                <span aria-hidden="true">{ "⌕" }</span>
                <input
                    type="text"
                    value={(*search).clone()}
                    oninput={on_search}
                    placeholder="Tìm tên tập, id…"
                    aria-label="Tìm tên tập, id"
                />
            </label>
            <div class="ns-seg" role="group" aria-label="Lọc theo trạng thái">
                { for BUCKET_CHIPS.iter().map(|(label, bucket)| {
                    let target = match bucket {
                        Some(b) => StatusFilter::Bucket(*b),
                        None => StatusFilter::All,
                    };
                    let active = *status_filter == target;
                    let count = bucket.map(|b| counts.count(b)).unwrap_or_else(|| counts.total());
                    let onclick = make_status_cb(target);
                    html! {
                        <button
                            key={*label}
                            type="button"
                            class={classes!(active.then_some("ns-on"))}
                            aria-pressed={active.to_string()}
                            onclick={onclick}
                        >
                            { *label }<small>{ count }</small>
                        </button>
                    }
                })}
                { if let StatusFilter::Raw(raw) = &*status_filter {
                    let onclick = make_status_cb(StatusFilter::All);
                    html! {
                        <button type="button" class="ns-on" aria-pressed="true" onclick={onclick}>
                            { format!("Trạng thái: {}", raw_label(raw)) }
                        </button>
                    }
                } else {
                    html! {}
                }}
            </div>
            <div class="ns-seg" role="group" aria-label="Lọc theo mode">
                { for ModeFilter::ALL.iter().map(|mode| {
                    let active = *mode_filter == *mode;
                    let onclick = make_mode_cb(*mode);
                    html! {
                        <button
                            key={mode.label()}
                            type="button"
                            class={classes!(active.then_some("ns-on"))}
                            aria-pressed={active.to_string()}
                            onclick={onclick}
                        >
                            { mode.label() }
                        </button>
                    }
                })}
            </div>
        </div>
    };

    // ── table rows ──────────────────────────────────────────────────────────
    let rows = filtered[start..end].iter().map(|ep| {
        let mode_raw = ep.production_mode.as_deref();
        let (chip_label, tone) = mode_chip(mode_raw);
        let mode_txt = mode_label(mode_raw.unwrap_or(""));
        let (pct, bar_cls, prog_text) = percent_for(ep, off);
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
                <span class="ns-c-mode">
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
                    <span class={bar_cls}><i style={format!("width:{pct}%")}></i></span>
                </span>
                <span class="ns-t-date ns-c-date">{ date }</span>
            </AppLink>
        }
    });

    // ── pager ───────────────────────────────────────────────────────────────
    let on_prev = {
        let page = page.clone();
        Callback::from(move |_: MouseEvent| page.set(cur_page.saturating_sub(1).max(1)))
    };
    let on_next = {
        let page = page.clone();
        Callback::from(move |_: MouseEvent| page.set((cur_page + 1).min(total_pages)))
    };

    let card_body = if filtered.is_empty() {
        html! {
            <div class="ns-empty">
                <strong>{ "Không có tập nào khớp bộ lọc" }</strong>
                <p>{ "Thử từ khoá khác hoặc xoá bộ lọc đang chọn." }</p>
                <button type="button" class="ns-btn ns-ghost ns-sm" onclick={clear_filters}>
                    { "Xoá bộ lọc" }
                </button>
            </div>
        }
    } else {
        html! {
            <>
                <div class="ns-table" role="table" aria-label="Danh sách tập">
                    <div class="ns-t-row ns-head" role="row">
                        <span>{ "Tập" }</span>
                        <span class="ns-c-mode">{ "Mode" }</span>
                        <span>{ "Trạng thái" }</span>
                        <span class="ns-c-prog">{ "Tiến độ" }</span>
                        <span class="ns-c-date" style="text-align:right">{ "Ngày" }</span>
                    </div>
                    { for rows }
                </div>
                <div class="ns-pager" style="margin-top:10px">
                    <span>{ format!("Hiển thị {}–{} trên {} tập", start + 1, end, filtered.len()) }</span>
                    { if total_pages > 1 {
                        html! {
                            <span style="display:flex;gap:6px">
                                <button type="button" disabled={cur_page <= 1} onclick={on_prev}>
                                    { "‹ Trước" }
                                </button>
                                <button type="button" disabled={cur_page >= total_pages} onclick={on_next}>
                                    { "Sau ›" }
                                </button>
                            </span>
                        }
                    } else {
                        html! {}
                    }}
                </div>
            </>
        }
    };

    html! {
        <>
            { error_note }
            { head }
            { dialog }
            { filters }
            <section class="ns-card ns-card-pad">{ card_body }</section>
        </>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::YoutubeLinkMeta;

    fn ep(id: &str, title: &str, status: &str, mode: Option<&str>, updated_at: &str) -> EpisodeBrief {
        EpisodeBrief {
            id: id.to_string(),
            project_id: "p1".to_string(),
            title: title.to_string(),
            status: status.to_string(),
            updated_at: updated_at.to_string(),
            production_mode: mode.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn create_dialog_validation_and_modes() {
        assert_eq!(validate_create_input("", "text"), "Cần có tiêu đề tập.");
        assert_eq!(validate_create_input("Title", "   "), "Cần có nội dung truyện.");
        assert_eq!(validate_create_input("Title", "text"), "");
        assert_eq!(CreateMode::from_slug("gemini").endpoint(), "episodes/mode-c");
        assert_eq!(CreateMode::from_slug("flow").endpoint(), "episodes/mode-a");
        // FIX-21: Mode B (code) dùng POST /api/episodes với production_mode "code".
        assert_eq!(CreateMode::from_slug("code"), CreateMode::Code);
        assert_eq!(CreateMode::Code.slug(), "code");
        assert_eq!(CreateMode::Code.endpoint(), "episodes");
        assert_eq!(CreateMode::from_slug("wat"), CreateMode::Flow);
        assert_eq!(current_project_id(&[]), "");
        assert_eq!(
            current_project_id(&[ep("a", "A", "queued", Some("flow"), "2026-12-30T10:00:00Z")]),
            "p1"
        );
        let mut blank = ep("b", "B", "queued", Some("code"), "2026-12-30T10:00:00Z");
        blank.project_id = " ".to_string();
        assert_eq!(current_project_id(&[blank]), "");
    }

    #[test]
    fn status_buckets_and_counts() {
        assert_eq!(bucket_of("awaiting_final_review"), Bucket::Review);
        assert_eq!(bucket_of("awaiting_asset_review"), Bucket::Review);
        assert_eq!(bucket_of("awaiting_script_review"), Bucket::Review);
        assert_eq!(bucket_of("final_approved"), Bucket::Ready);
        assert_eq!(bucket_of("scheduled"), Bucket::Ready);
        assert_eq!(bucket_of("published"), Bucket::Published);
        assert_eq!(bucket_of("assets_ready"), Bucket::Producing);
        assert_eq!(bucket_of("queued"), Bucket::Producing);
        assert_eq!(bucket_of("failed"), Bucket::Failed);
        assert_eq!(bucket_of("weird"), Bucket::Other);

        let eps = vec![
            ep("a", "A", "assets_ready", Some("flow"), "2026-12-30T10:00:00Z"),
            ep("b", "B", "awaiting_final_review", Some("code"), "2026-12-30T11:00:00Z"),
            ep("c", "C", "final_approved", Some("gemini"), "2026-12-30T12:00:00Z"),
            ep("d", "D", "published", Some("flow"), "2026-12-30T09:00:00Z"),
        ];
        let c = counts(&eps);
        assert_eq!(c.total(), 4);
        assert_eq!(c.count(Bucket::Producing), 1);
        assert_eq!(c.count(Bucket::Review), 1);
        assert_eq!(c.count(Bucket::Ready), 1);
        assert_eq!(c.count(Bucket::Published), 1);
    }

    #[test]
    fn filter_from_query_param() {
        assert_eq!(StatusFilter::from_param(""), StatusFilter::All);
        assert_eq!(
            StatusFilter::from_param("awaiting_final_review"),
            StatusFilter::Bucket(Bucket::Review)
        );
        assert_eq!(
            StatusFilter::from_param("published"),
            StatusFilter::Bucket(Bucket::Published)
        );
        assert_eq!(
            StatusFilter::from_param("assets_ready"),
            StatusFilter::Raw("assets_ready".to_string())
        );
        assert_eq!(raw_label("assets_ready"), "Chờ ảnh");
        assert_eq!(raw_label("audio_ready"), "Audio xong");
        assert_eq!(raw_label("blocked"), "Bị chặn");

        assert_eq!(ModeFilter::from_param("flow"), ModeFilter::Flow);
        assert_eq!(ModeFilter::from_param(" Code "), ModeFilter::Code);
        assert_eq!(ModeFilter::from_param("GEMINI"), ModeFilter::Gemini);
        assert_eq!(ModeFilter::from_param(""), ModeFilter::All);
        assert_eq!(ModeFilter::from_param("other"), ModeFilter::All);
    }

    #[test]
    fn taomoi_query_opens_create_dialog() {
        assert!(wants_create_dialog("1"));
        assert!(wants_create_dialog(" 1 "));
        assert!(!wants_create_dialog(""));
        assert!(!wants_create_dialog("0"));
        assert!(!wants_create_dialog("true"));
    }

    #[test]
    fn mode_chip_mapping() {
        assert_eq!(mode_chip(Some("flow")), ("Mode A", "ember"));
        assert_eq!(mode_chip(Some("code")), ("Mode B", "steel"));
        assert_eq!(mode_chip(Some("gemini")), ("Mode C", "violet"));
        assert_eq!(mode_chip(None), ("—", "muted"));
        assert_eq!(mode_chip(Some("")), ("—", "muted"));
    }

    #[test]
    fn filter_sorts_and_matches_query() {
        let mut blocked = ep("deadbeef-1", "The Lighthouse", "audio_ready", Some("flow"), "2026-12-30T08:00:00Z");
        blocked.blocked_reason = "flow_quota_wait".to_string();
        let eps = vec![
            ep("aaa11111-x", "Subway Rule", "assets_ready", Some("code"), "2026-12-29T08:00:00Z"),
            ep("bbb22222-x", "Lighthouse Keeper", "awaiting_final_review", Some("gemini"), "2026-12-30T12:00:00Z"),
            blocked,
            ep("ccc33333-x", "Published Tale", "published", Some("code"), "2026-12-28T08:00:00Z"),
        ];

        let all = filter_episodes(&eps, &StatusFilter::All, ModeFilter::All, "");
        assert_eq!(
            all.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["bbb22222-x", "deadbeef-1", "aaa11111-x", "ccc33333-x"]
        );

        let review = filter_episodes(
            &eps,
            &StatusFilter::from_param("awaiting_final_review"),
            ModeFilter::All,
            "",
        );
        assert_eq!(review.len(), 1);
        assert_eq!(review[0].id, "bbb22222-x");

        let raw = filter_episodes(&eps, &StatusFilter::Raw("assets_ready".to_string()), ModeFilter::All, "");
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].id, "aaa11111-x");

        let blocked_filtered = filter_episodes(&eps, &StatusFilter::Raw("blocked".to_string()), ModeFilter::All, "");
        assert_eq!(blocked_filtered.len(), 1);
        assert_eq!(blocked_filtered[0].id, "deadbeef-1");

        let by_mode = filter_episodes(&eps, &StatusFilter::All, ModeFilter::Code, "");
        assert_eq!(by_mode.len(), 2);
        assert!(by_mode.iter().all(|e| e.production_mode.as_deref() == Some("code")));

        let by_title = filter_episodes(&eps, &StatusFilter::All, ModeFilter::All, "lighthouse");
        assert_eq!(by_title.len(), 2);
        let by_id = filter_episodes(&eps, &StatusFilter::All, ModeFilter::All, "AAA111");
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].id, "aaa11111-x");
        assert!(filter_episodes(&eps, &StatusFilter::All, ModeFilter::All, "nope").is_empty());
    }

    #[test]
    fn percent_tones_and_text() {
        let mut approved = ep("a", "A", "final_approved", Some("gemini"), "2026-12-30T12:00:00Z");
        approved.qc_overall = Some(8.64);
        let (pct, bar, text) = percent_for(&approved, 420);
        assert_eq!((pct, bar, text.as_str()), (95, "ns-bar ns-sage", "95% · QC 8.6/10"));

        let awaiting = ep("b", "B", "awaiting_final_review", Some("gemini"), "2026-12-30T12:00:00Z");
        let (pct, bar, text) = percent_for(&awaiting, 420);
        assert_eq!((pct, bar), (85, "ns-bar ns-gold"));
        assert!(text.starts_with("85% · "), "{text}");

        let mut blocked = ep("c", "C", "audio_ready", Some("flow"), "2026-12-30T12:00:00Z");
        blocked.blocked_reason = "flow_quota_wait:video:1".to_string();
        let (pct, bar, text) = percent_for(&blocked, 420);
        assert_eq!((pct, bar), (55, "ns-bar ns-gold"));
        assert_eq!(text, "55% · chờ quota");

        let producing = ep("d", "D", "assets_ready", Some("code"), "2026-12-30T12:00:00Z");
        let (pct, bar, _) = percent_for(&producing, 420);
        assert_eq!((pct, bar), (18, "ns-bar"));

        let mut published = ep("e", "E", "published", Some("code"), "2026-12-30T12:00:00Z");
        assert_eq!(percent_for(&published, 420).2, "Đã đăng · YouTube");
        published.youtube = Some(YoutubeLinkMeta {
            publish_at: Some("2026-12-31T02:00:00Z".to_string()),
            ..Default::default()
        });
        let (pct, bar, text) = percent_for(&published, 420);
        assert_eq!((pct, bar, text.as_str()), (100, "ns-bar ns-sage", "09:00 · YouTube"));
    }

    #[test]
    fn default_mode_follows_enabled_schedule() {
        let mode = |m: &str, enabled: bool| AutomationMode {
            mode: m.to_string(),
            enabled,
            ..Default::default()
        };
        assert_eq!(default_create_mode(&[]), CreateMode::Flow);
        assert_eq!(default_create_mode(&[mode("flow", true), mode("gemini", true)]), CreateMode::Flow);
        assert_eq!(default_create_mode(&[mode("flow", false), mode("gemini", true)]), CreateMode::Gemini);
        assert_eq!(default_create_mode(&[mode("flow", false), mode("gemini", false)]), CreateMode::Flow);
        assert_eq!(default_create_mode(&[mode("code", true)]), CreateMode::Flow);
    }

    #[test]
    fn local_date_format() {
        let epoch = parse_iso_epoch_secs("2026-12-30T17:32:18+00:00").expect("epoch");
        assert_eq!(ddmm_local(epoch, 420), "31/12");
        assert_eq!(ddmm_local(epoch, 0), "30/12");
        assert_eq!(hhmm_local(epoch, 420), "00:32");
        assert_eq!(parse_iso_epoch_secs("not-a-date"), None);
        assert_eq!(short_id("d61b0c1f-385f"), "d61b0c1f");
    }
}

