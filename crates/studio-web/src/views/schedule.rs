use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;

use crate::api::{post_empty_json, post_json, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::data_table::Meter;
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge};
use crate::components::youtube_oauth::YouTubeOAuthControl;
use crate::format::{format_blocked_reason, format_vn_schedule, stamp, tone_for_status, Tone};
use crate::routes::Route;
use crate::types::{
    AutomationCurrentEpisode, AutomationGate, AutomationMode, AutomationProgress, ScheduleItem,
    SchedulePayload,
};

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct SeoRefreshResponse {
    videos_analyzed: u64,
    top_tags_count: u64,
}

#[derive(Serialize)]
struct PrepareBody {
    schedule_vn_hour: u32,
    overwrite_thumbnails: bool,
}

#[derive(Serialize)]
struct PublishBody {
    thumbnail_variant: String,
    title_variant: String,
    privacy: String,
    schedule_vn_hour: u32,
}

fn format_duration_minutes(seconds: Option<f64>) -> String {
    match seconds.filter(|s| s.is_finite() && *s > 0.0) {
        Some(s) => format!("{:.1} phút", s / 60.0),
        None => "—".to_string(),
    }
}

fn format_size_mb(size_mb: Option<f64>) -> String {
    match size_mb.filter(|n| n.is_finite()) {
        Some(n) => format!("{n} MB"),
        None => "— MB".to_string(),
    }
}

fn selected_variant(map: &HashMap<String, String>, id: &str) -> &'static str {
    match map.get(id).map(String::as_str) {
        Some("b") => "b",
        _ => "a",
    }
}

fn with_variant(
    map: &HashMap<String, String>,
    episode_id: &str,
    variant: &str,
) -> HashMap<String, String> {
    let mut next = map.clone();
    next.insert(episode_id.to_string(), variant.to_string());
    next
}

fn automation_state_label(state: &str) -> (&'static str, Tone) {
    match state {
        "disabled" => ("Đã tắt lịch", Tone::Idle),
        "waiting" => ("Đang chờ", Tone::Warn),
        "cooling_down" => ("Chờ hạ nhiệt", Tone::Warn),
        "running" => ("Đang chạy", Tone::Ok),
        "succeeded" => ("Thành công", Tone::Ok),
        "failed" => ("Thất bại", Tone::Bad),
        _ => ("Chưa rõ", Tone::Idle),
    }
}

fn mode_title(mode: &AutomationMode) -> String {
    mode.label
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match mode.mode.as_str() {
            "flow" => "Mode A · Google Flow".to_string(),
            "code" => "Mode B · HyperFrames (code)".to_string(),
            "gemini" => "Mode C · Gemini API".to_string(),
            other => other.to_string(),
        })
}

fn mode_route(mode: &str) -> Route {
    match mode {
        "flow" | "code" => Route::ModeA,
        _ => Route::Review,
    }
}

fn gate_label(code: &str) -> &'static str {
    match code {
        "kill_switch" => "Kill switch đang bật",
        "invalid_cron" => "Cron không hợp lệ",
        "pipeline_busy" => "Pipeline khác đang chạy",
        "mode_in_flight" => "Mode đang có episode chạy",
        "discover_failed" => "Không tìm được nguồn truyện",
        "starting" => "Đang khởi động",
        _ => "Cổng đang chặn",
    }
}

fn gate_text(gate: &AutomationGate) -> String {
    let code = gate.code.as_deref().filter(|s| !s.is_empty());
    let mut text = code
        .map(|c| format!("{} ({c})", gate_label(c)))
        .unwrap_or_else(|| "Cổng đang chặn".to_string());
    if let Some(detail) = gate.detail.as_deref().filter(|s| !s.is_empty()) {
        text.push_str(": ");
        text.push_str(detail);
    }
    if let Some(retry) = gate.retry_at.as_deref().filter(|s| !s.is_empty()) {
        text.push_str(&format!(" · Thử lại lúc: {}", stamp(Some(retry))));
    }
    text
}

fn run_status_label(status: Option<&str>) -> String {
    match status {
        Some("succeeded") => "Thành công".to_string(),
        Some("failed") => "Thất bại".to_string(),
        Some("running") => "Đang chạy".to_string(),
        Some("waiting") => "Đang chờ".to_string(),
        Some(other) if !other.is_empty() => other.to_string(),
        _ => "chưa rõ".to_string(),
    }
}

fn run_tone(status: Option<&str>) -> Tone {
    match status {
        Some("succeeded") => Tone::Ok,
        Some("failed") => Tone::Bad,
        Some("running") => Tone::Ok,
        _ => Tone::Warn,
    }
}

fn trigger_label(trigger: Option<&str>) -> String {
    match trigger {
        Some("cron") => "Theo lịch".to_string(),
        Some("manual") => "Chạy ngay".to_string(),
        Some(other) if !other.is_empty() => other.to_string(),
        _ => "—".to_string(),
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

fn mode_is_active(mode: &AutomationMode) -> bool {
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
        .map(|c| format!("{} ({c})", gate_label(c)))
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

fn timeline_class(state: &str) -> &'static str {
    match state {
        "done" | "succeeded" | "completed" | "complete" | "ok" => "done",
        "current" | "running" | "active" | "in_progress" => "current",
        _ => "pending",
    }
}

fn timeline_label(class: &str) -> &'static str {
    match class {
        "done" => "Đã xong",
        "current" => "Đang làm",
        _ => "Chưa tới",
    }
}

fn timeline_marker(class: &str) -> &'static str {
    match class {
        "done" => "✓",
        "current" => "▶",
        _ => "○",
    }
}

fn progress_percent(progress: &AutomationProgress) -> Option<f64> {
    progress.percent.or_else(|| match (progress.completed_jobs, progress.total_steps) {
        (Some(done), Some(total)) if total > 0 => Some(done as f64 / total as f64 * 100.0),
        _ => None,
    })
}

fn progress_summary(progress: &AutomationProgress) -> String {
    let mut parts = Vec::new();
    if let Some(step) = progress.current_step.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("Bước hiện tại: {step}"));
    }
    if let (Some(done), Some(total)) = (progress.completed_jobs, progress.total_steps) {
        parts.push(format!("{done}/{total} bước hoàn tất"));
    }
    parts.join(" · ")
}

fn render_current_episode(ep: &AutomationCurrentEpisode, mode: &str) -> Html {
    let status_text = ep
        .status_label
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ep.status.clone());
    let blocked = ep
        .blocked_reason
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(format_blocked_reason);
    html! {
        <div class="card-detail" style="gap: 0.4rem;">
            <strong>{ "Episode đang chạy" }</strong>
            <div class="row wrap" style="gap: 0.45rem; align-items: center;">
                <span>{ &ep.title }</span>
                <StateBadge tone={tone_for_status(Some(ep.status.as_str()))}>
                    { status_text }
                </StateBadge>
                <code>{ &ep.id }</code>
            </div>
            { if let Some(reason) = blocked {
                html! { <p class="caution" style="margin: 0;">{ format!("Bị chặn: {reason}") }</p> }
            } else {
                html! {}
            }}
            { if let Some(progress) = ep.progress.as_ref() {
                let summary = progress_summary(progress);
                html! {
                    <>
                        { if let Some(percent) = progress_percent(progress) {
                            html! { <Meter value={percent} label={AttrValue::from("Tiến độ pipeline")} /> }
                        } else {
                            html! {}
                        }}
                        { if !summary.is_empty() {
                            html! { <span class="muted" style="font-size: 0.82rem;">{ summary }</span> }
                        } else {
                            html! {}
                        }}
                    </>
                }
            } else {
                html! {}
            }}
            { if !ep.stage_timeline.is_empty() {
                html! {
                    <ol class="timeline" style="margin: 0.25rem 0 0; padding-left: 1.25rem; display: grid; gap: 0.15rem;">
                        { for ep.stage_timeline.iter().map(|stage| {
                            let class = timeline_class(&stage.state);
                            let label = stage.label.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| stage.step.clone());
                            html! {
                                <li key={stage.step.clone()} class={class} data-state={class} aria-current={if class == "current" { Some("step") } else { None }}>
                                    <span aria-hidden="true">{ timeline_marker(class) }</span>
                                    { format!(" {label} — {}", timeline_label(class)) }
                                </li>
                            }
                        })}
                    </ol>
                }
            } else {
                html! {}
            }}
            <div class="row wrap" style="gap: 0.5rem;">
                <AppLink route={mode_route(mode)} episode={Some(ep.id.clone())} class="button">
                    { "Xem episode →" }
                </AppLink>
            </div>
        </div>
    }
}

fn render_mode_card(
    mode: &AutomationMode,
    run_busy: &str,
    run_feedback: &HashMap<String, (bool, String)>,
    on_run_now: &Callback<String>,
) -> Html {
    let (state_text, state_tone) = automation_state_label(&mode.state);
    let active = mode_is_active(mode);
    let sending = run_busy == mode.mode || !run_busy.is_empty();
    let disabled = sending || active;
    let button_label = if run_busy == mode.mode {
        "Đang gửi..."
    } else if active {
        "Đang chạy..."
    } else {
        "Chạy ngay"
    };
    let mode_id = mode.mode.clone();
    let on_click = {
        let on_run_now = on_run_now.clone();
        Callback::from(move |_: MouseEvent| on_run_now.emit(mode_id.clone()))
    };
    let next_run_text = if !mode.enabled || mode.state == "disabled" {
        "Lịch đang tắt — không tự chạy.".to_string()
    } else if let Some(next) = mode.next_run_at.as_deref().filter(|s| !s.is_empty()) {
        format!("Chạy kế tiếp: {}", stamp(Some(next)))
    } else {
        "Chưa tính được giờ chạy kế tiếp.".to_string()
    };
    let timezone = mode
        .timezone
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("—");
    let card_class = match state_tone {
        Tone::Bad => "card bad",
        Tone::Warn => "card warn",
        _ => "card",
    };

    html! {
        <article class={card_class} aria-label={format!("Tự động sản xuất {}", mode_title(mode))}>
            <div class="row wrap" style="justify-content: space-between; align-items: center; gap: 0.5rem;">
                <div>
                    <h4 style="margin: 0;">{ mode_title(mode) }</h4>
                    <code>{ &mode.mode }</code>
                </div>
                <StateBadge tone={state_tone}>{ state_text }</StateBadge>
            </div>

            <div class="card-detail">
                <div>
                    { format!(
                        "{} · Cron: {} · {}",
                        if mode.enabled { "Đang bật lịch" } else { "Đang tắt lịch" },
                        if mode.cron_local.trim().is_empty() { "—" } else { mode.cron_local.trim() },
                        timezone
                    ) }
                </div>
                <div>{ next_run_text }</div>
            </div>

            { if let Some(gate) = mode.gate.as_ref().filter(|g| {
                g.code.as_deref().is_some_and(|s| !s.is_empty())
                    || g.detail.as_deref().is_some_and(|s| !s.is_empty())
            }) {
                html! {
                    <div class="notice" role="status" style="display: grid; gap: 0.25rem;">
                        <StateBadge tone={Tone::Warn}>{ "Đang chờ cổng" }</StateBadge>
                        <span>{ gate_text(gate) }</span>
                    </div>
                }
            } else {
                html! {}
            }}

            <div class="card-detail">
                <strong>{ "Lần chạy gần nhất" }</strong>
                { if let Some(last) = mode.last_run.as_ref() {
                    html! {
                        <>
                            <div class="row wrap" style="gap: 0.45rem; align-items: center;">
                                <StateBadge tone={run_tone(last.status.as_deref())}>
                                    { run_status_label(last.status.as_deref()) }
                                </StateBadge>
                                <span>{ trigger_label(last.trigger.as_deref()) }</span>
                                { if let Some(started) = last.started_at.as_deref().filter(|s| !s.is_empty()) {
                                    html! { <span class="muted">{ format!("Bắt đầu: {}", stamp(Some(started))) }</span> }
                                } else {
                                    html! {}
                                }}
                                { if let Some(finished) = last.finished_at.as_deref().filter(|s| !s.is_empty()) {
                                    html! { <span class="muted">{ format!("Kết thúc: {}", stamp(Some(finished))) }</span> }
                                } else {
                                    html! {}
                                }}
                            </div>
                            { if let Some(title) = last.episode_title.as_deref().filter(|s| !s.is_empty()) {
                                html! { <span>{ format!("Episode: {title}") }</span> }
                            } else if let Some(id) = last.episode_id.as_deref().filter(|s| !s.is_empty()) {
                                html! { <span>{ format!("Episode: {id}") }</span> }
                            } else {
                                html! {}
                            }}
                            { if let Some(err) = last.error.as_deref().filter(|s| !s.is_empty()) {
                                html! { <p class="caution" style="margin: 0;">{ format!("Lỗi/lý do: {err}") }</p> }
                            } else {
                                html! {}
                            }}
                        </>
                    }
                } else {
                    html! { <span class="muted">{ "Chưa có lần chạy nào — scheduler sẽ ghi nhận khi đến lịch hoặc khi bấm Chạy ngay." }</span> }
                }}
            </div>

            { if let Some(ep) = mode.current_episode.as_ref() {
                render_current_episode(ep, &mode.mode)
            } else {
                html! { <div class="card-detail"><span class="muted">{ "Không có episode nào đang chạy." }</span></div> }
            }}

            { if !mode.stalled_episodes.is_empty() {
                html! {
                    <div class="card-detail">
                        <strong>{ format!("Tập bị kẹt ({})", mode.stalled_episodes.len()) }</strong>
                        <ul style="margin: 0; padding-left: 1.1rem; display: grid; gap: 0.25rem;">
                            { for mode.stalled_episodes.iter().map(|ep| {
                                html! {
                                    <li key={ep.id.clone()}>
                                        <span>{ &ep.title }</span>
                                        { " · " }
                                        <StateBadge tone={Tone::Warn}>{ ep.status.clone() }</StateBadge>
                                        { if let Some(updated) = ep.updated_at.as_deref().filter(|s| !s.is_empty()) {
                                            html! { <span class="muted">{ format!(" · {}", stamp(Some(updated))) }</span> }
                                        } else {
                                            html! {}
                                        }}
                                    </li>
                                }
                            })}
                        </ul>
                    </div>
                }
            } else {
                html! {}
            }}

            <div class="row wrap" style="gap: 0.5rem; align-items: center;">
                <button
                    type="button"
                    class="button primary"
                    disabled={disabled}
                    aria-busy={if run_busy == mode.mode { Some("true") } else { None }}
                    onclick={on_click}
                >
                    { button_label }
                </button>
                { if let Some((ok, msg)) = run_feedback.get(&mode.mode) {
                    html! {
                        <span role={if *ok { "status" } else { "alert" }} style={if *ok { "" } else { "color: #f87171;" }}>
                            { msg }
                        </span>
                    }
                } else {
                    html! {}
                }}
            </div>
        </article>
    }
}

fn render_queue_links(item: &ScheduleItem) -> Html {
    html! {
        <div class="row wrap" style="gap: 0.5rem;">
            <AppLink route={Route::Review} episode={Some(item.id.clone())} class="button">
                { "Xem chi tiết" }
            </AppLink>
            { if let Some(watch_url) = item.watch_url.as_deref().filter(|s| !s.is_empty()) {
                html! {
                    <a class="button primary" href={watch_url.to_string()} target="_blank" rel="noreferrer">
                        { "Xem YouTube ↗" }
                    </a>
                }
            } else {
                html! {}
            }}
            { if let Some(studio_url) = item.studio_url.as_deref().filter(|s| !s.is_empty()) {
                html! {
                    <a class="button" href={studio_url.to_string()} target="_blank" rel="noreferrer">
                        { "YouTube Studio ↗" }
                    </a>
                }
            } else {
                html! {}
            }}
        </div>
    }
}

/// Schedule (`/schedule`): empirical SEO evidence, A/B thumbnail selector, 1-click YouTube scheduling & live queue.
#[function_component(ScheduleView)]
pub fn schedule_view() -> Html {
    let schedule = use_resource::<SchedulePayload>(Some("schedule".to_string()), Some(30_000));
    let busy_id = use_state(String::new);
    let seo_busy = use_state(|| false);
    let notice = use_state(String::new);
    let action_error = use_state(String::new);
    let thumb_choice = use_state(HashMap::<String, String>::new);
    let title_choice = use_state(HashMap::<String, String>::new);
    let privacy_choice = use_state(HashMap::<String, String>::new);
    let run_busy = use_state(String::new);
    let run_feedback = use_state(HashMap::<String, (bool, String)>::new);

    let on_run_now = {
        let run_busy = run_busy.clone();
        let run_feedback = run_feedback.clone();
        let refresh = schedule.refresh.clone();
        Callback::from(move |mode: String| {
            if !run_busy.is_empty() {
                return;
            }
            run_busy.set(mode.clone());
            let run_busy = run_busy.clone();
            let run_feedback = run_feedback.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let result = post_json::<_, Value>("schedule/run", &json!({ "mode": mode })).await;
                let mut next = (*run_feedback).clone();
                let entry = match result {
                    Ok(value) => match run_now_verdict(&value) {
                        Ok(msg) => (true, msg),
                        Err(msg) => (false, msg),
                    },
                    Err(msg) => (
                        false,
                        if msg.is_empty() {
                            "Không thể chạy ngay.".to_string()
                        } else {
                            msg
                        },
                    ),
                };
                let ok = entry.0;
                next.insert(mode, entry);
                run_feedback.set(next);
                run_busy.set(String::new());
                if ok {
                    refresh.emit(());
                }
            });
        })
    };

    let data = schedule.data.as_ref();
    let ready_items = data
        .and_then(|d| d.ready.as_ref())
        .map(|b| b.items.as_slice())
        .unwrap_or(&[]);
    let due_items = data
        .and_then(|d| d.due.as_ref())
        .map(|b| b.items.as_slice())
        .unwrap_or(&[]);
    let published_items = data.map(|d| d.published.items.as_slice()).unwrap_or(&[]);
    let cadence = data.and_then(|d| d.cadence.as_ref());
    let seo = data.and_then(|d| d.seo_evidence.as_ref());
    let publish_hour_vn = cadence.and_then(|c| c.publish_hour_vn).unwrap_or(17);

    let on_refresh_seo = {
        let seo_busy = seo_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = schedule.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            seo_busy.set(true);
            action_error.set(String::new());
            notice.set(String::new());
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
                    Err(msg) => {
                        action_error.set(if msg.is_empty() {
                            "Không thể cập nhật bằng chứng SEO".to_string()
                        } else {
                            msg
                        });
                    }
                }
                seo_busy.set(false);
            });
        })
    };

    let trigger_prepare = {
        let busy_id = busy_id.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = schedule.refresh.clone();
        Callback::from(move |(episode_id, overwrite_thumbs): (String, bool)| {
            busy_id.set(format!("prep:{episode_id}"));
            action_error.set(String::new());
            notice.set(String::new());
            let busy_id = busy_id.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = PrepareBody {
                    schedule_vn_hour: publish_hour_vn,
                    overwrite_thumbnails: overwrite_thumbs,
                };
                match post_json::<_, Value>(
                    &format!("episodes/{episode_id}/youtube/prepare"),
                    &body,
                )
                .await
                {
                    Ok(_) => {
                        notice.set(
                            "Đã sinh gói SEO có bằng chứng + phụ đề .srt + cặp Thumbnail A/B."
                                .to_string(),
                        );
                        refresh.emit(());
                    }
                    Err(msg) => {
                        action_error.set(if msg.is_empty() {
                            "Không thể tạo gói xuất bản YouTube".to_string()
                        } else {
                            msg
                        });
                    }
                }
                busy_id.set(String::new());
            });
        })
    };

    let trigger_publish = {
        let busy_id = busy_id.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = schedule.refresh.clone();
        let thumb_choice = thumb_choice.clone();
        let title_choice = title_choice.clone();
        let privacy_choice = privacy_choice.clone();
        Callback::from(move |episode_id: String| {
            busy_id.set(format!("pub:{episode_id}"));
            action_error.set(String::new());
            notice.set(String::new());
            let thumb_var = selected_variant(&thumb_choice, &episode_id).to_string();
            let title_var = selected_variant(&title_choice, &episode_id).to_string();
            let privacy_val = privacy_choice
                .get(&episode_id)
                .cloned()
                .unwrap_or_else(|| "private".to_string());
            let busy_id = busy_id.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = PublishBody {
                    thumbnail_variant: thumb_var,
                    title_variant: title_var,
                    privacy: privacy_val.clone(),
                    schedule_vn_hour: publish_hour_vn,
                };
                match post_json::<_, Value>(
                    &format!("episodes/{episode_id}/youtube/publish"),
                    &body,
                )
                .await
                {
                    Ok(_) => {
                        let msg = if privacy_val == "public" {
                            "Đã gửi lệnh tự chuẩn bị SEO/Thumb (nếu thiếu) & đăng Public ngay lên YouTube.".to_string()
                        } else if privacy_val == "unlisted" {
                            "Đã gửi lệnh upload Unlisted lên YouTube (đang chạy nền).".to_string()
                        } else {
                            format!(
                                "Đã gửi lệnh upload & hẹn giờ {:02}:00 VN lên YouTube (đang chạy nền).",
                                publish_hour_vn
                            )
                        };
                        notice.set(msg);
                        refresh.emit(());
                    }
                    Err(msg) => {
                        action_error.set(if msg.is_empty() {
                            "Không thể đăng YouTube".to_string()
                        } else {
                            msg
                        });
                    }
                }
                busy_id.set(String::new());
            });
        })
    };

    let combined_error = if !schedule.error.is_empty() {
        schedule.error.clone()
    } else {
        (*action_error).clone()
    };

    let cadence_enabled = cadence.and_then(|c| c.enabled).unwrap_or(false);
    let seo_available = seo.is_some_and(|s| s.available);
    // Never present stale automation state as live when the schedule fetch failed.
    let automation = if schedule.error.is_empty() {
        data.and_then(|d| d.automation.as_ref())
    } else {
        None
    };
    let automation_loading = schedule.data.is_none() && schedule.error.is_empty();

    html! {
        <>
            <ErrorNote message={combined_error} />
            { if !notice.is_empty() {
                html! {
                    <Panel class_name="block" aria_label="Thông báo">
                        <div class="row wrap" style="gap: 0.5rem; align-items: center;">
                            <StateBadge tone={Tone::Ok}>{ "Thành công" }</StateBadge>
                            <span>{ (*notice).clone() }</span>
                        </div>
                    </Panel>
                }
            } else {
                html! {}
            }}

            <Panel class_name="block" aria_label="Tự động sản xuất">
                <PanelHead
                    eyebrow="Auto Production Scheduler · theo Mode"
                    title={html! { "Tự động sản xuất" }}
                    level={2}
                />
                <p class="muted" style="margin-top: 0; margin-bottom: 0.75rem;">
                    { "Mỗi Mode có lịch sản xuất riêng (cấu hình ở Settings). Trạng thái tự cập nhật mỗi 30 giây." }
                </p>
                { if automation_loading {
                    html! {
                        <EmptyState
                            title="Đang tải trạng thái tự động sản xuất…"
                            reason={Some("Đang lấy dữ liệu từ /api/schedule.".to_string())}
                        />
                    }
                } else if !schedule.error.is_empty() {
                    html! {
                        <EmptyState
                            title="Không tải được trạng thái tự động sản xuất"
                            reason={Some("Dữ liệu cũ đã ẩn để tránh hiểu nhầm scheduler đang chạy. Kiểm tra kết nối rồi thử lại.".to_string())}
                        />
                    }
                } else if let Some(block) = automation.filter(|b| !b.modes.is_empty()) {
                    html! {
                        <>
                            <div class="columns-3">
                                { for block.modes.iter().map(|mode| render_mode_card(
                                    mode,
                                    &run_busy,
                                    &run_feedback,
                                    &on_run_now,
                                )) }
                            </div>
                            { if let Some(recovery) = block.recovery.as_ref() {
                                html! {
                                    <div class="muted" style="margin-top: 0.75rem; font-size: 0.82rem;">
                                        { format!(
                                            "Recovery worker: {} · quét gần nhất: {} · thao tác gần nhất: {}",
                                            if recovery.enabled { "đang bật" } else { "đang tắt" },
                                            stamp(recovery.last_scan_at.as_deref()),
                                            recovery
                                                .last_action
                                                .as_ref()
                                                .filter(|v| !v.is_null())
                                                .map(|v| v.to_string())
                                                .unwrap_or_else(|| "—".to_string())
                                        ) }
                                        { if let Some(err) = recovery.last_error.as_deref().filter(|s| !s.is_empty()) {
                                            html! { <span class="caution">{ format!(" · Lỗi gần nhất: {err}") }</span> }
                                        } else {
                                            html! {}
                                        }}
                                    </div>
                                }
                            } else {
                                html! {}
                            }}
                        </>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Chưa có trạng thái tự động sản xuất"
                            reason={Some("API /api/schedule chưa trả khối automation hoặc chưa từng có lần chạy nào.".to_string())}
                            next_step={Some("Bật lịch từng Mode trong Settings hoặc bấm Chạy ngay khi dữ liệu về.".to_string())}
                        />
                    }
                }}
            </Panel>

            <Panel class_name="block" aria_label="Nhịp xuất bản YouTube & Bằng chứng SEO">
                <PanelHead
                    eyebrow="Channel Manager Cadence · YouTube"
                    title={html! { "Nhịp đăng YouTube, SEO bằng chứng & đăng tự động" }}
                    level={2}
                />
                <div class="row wrap" style="gap: 0.75rem; align-items: center; justify-content: space-between;">
                    <div class="row wrap" style="gap: 0.75rem; align-items: center;">
                        <StateBadge tone={if cadence_enabled { Tone::Ok } else { Tone::Warn }}>
                            { if cadence_enabled { "Đang bật 1 tập / ngày" } else { "Tạm tắt" } }
                        </StateBadge>
                        <strong>
                            { format!("Giờ Public cố định: {:02}:00 GMT+7", publish_hour_vn) }
                        </strong>
                        <StateBadge tone={if seo_available { Tone::Ok } else { Tone::Warn }}>
                            { if let Some(s) = seo.filter(|s| s.available) {
                                format!("SEO bằng chứng: {} video · {} tags", s.videos_analyzed, s.top_tags_count)
                            } else {
                                "Chưa có bằng chứng SEO".to_string()
                            }}
                        </StateBadge>
                    </div>
                    <div class="row wrap" style="gap: 0.5rem; align-items: center;">
                        <YouTubeOAuthControl compact={true} on_reauthed={schedule.refresh.clone()} />
                        <button
                            type="button"
                            class="button"
                            disabled={*seo_busy}
                            onclick={on_refresh_seo}
                        >
                            { if *seo_busy { "Đang quét YouTube..." } else { "Cập nhật bằng chứng SEO" } }
                        </button>
                    </div>
                </div>
                { if let Some(detail) = data
                    .and_then(|d| d.planned.as_ref())
                    .and_then(|p| p.detail.as_deref())
                    .filter(|s| !s.is_empty())
                {
                    html! { <p class="muted" style="margin-top: 0.5rem;">{ detail }</p> }
                } else {
                    html! {}
                }}
            </Panel>

            <Panel class_name="block" aria_label="Sẵn sàng đăng YouTube">
                <PanelHead
                    eyebrow="Ready to Package & Publish"
                    title={html! { format!("Tập đã dựng xong — Chờ duyệt & Đăng YouTube ({})", ready_items.len()) }}
                    level={3}
                />
                { if !ready_items.is_empty() {
                    html! {
                        <ul class="queue-list">
                            { for ready_items.iter().map(|item| {
                                let pkg = item.youtube_package.as_ref();
                                let sel_thumb = selected_variant(&thumb_choice, &item.id);
                                let sel_title = selected_variant(&title_choice, &item.id);
                                let sel_privacy = privacy_choice
                                    .get(&item.id)
                                    .cloned()
                                    .unwrap_or_else(|| "private".to_string());
                                let id_priv = item.id.clone();
                                let privacy_choice_cb = privacy_choice.clone();
                                let on_privacy_change = Callback::from(move |e: Event| {
                                    if let Some(sel) = e.target_dyn_into::<web_sys::HtmlSelectElement>() {
                                        privacy_choice_cb.set(with_variant(&privacy_choice_cb, &id_priv, &sel.value()));
                                    }
                                });
                                let task_state = item.active_task.as_ref().and_then(|t| t.state.as_deref());
                                let is_preparing = *busy_id == format!("prep:{}", item.id);
                                let is_uploading = *busy_id == format!("pub:{}", item.id) || task_state == Some("running");
                                let tags_count = pkg.and_then(|p| p.tags.as_ref()).map_or(0, Vec::len);
                                let srt_note = if item.subtitles_url.as_deref().is_some_and(|s| !s.is_empty()) {
                                    " · có .srt"
                                } else {
                                    ""
                                };

                                let id_prep = item.id.clone();
                                let has_thumb = item.thumbnail_url.as_deref().is_some_and(|s| !s.is_empty());
                                let trigger_prepare = trigger_prepare.clone();
                                let on_prepare = Callback::from(move |_: MouseEvent| {
                                    trigger_prepare.emit((id_prep.clone(), has_thumb));
                                });

                                let id_pub = item.id.clone();
                                let trigger_publish = trigger_publish.clone();
                                let on_publish = Callback::from(move |_: MouseEvent| {
                                    trigger_publish.emit(id_pub.clone());
                                });

                                let id_ta = item.id.clone();
                                let title_choice_a = title_choice.clone();
                                let on_title_a = Callback::from(move |_: Event| {
                                    title_choice_a.set(with_variant(&title_choice_a, &id_ta, "a"));
                                });
                                let id_tb = item.id.clone();
                                let title_choice_b = title_choice.clone();
                                let on_title_b = Callback::from(move |_: Event| {
                                    title_choice_b.set(with_variant(&title_choice_b, &id_tb, "b"));
                                });

                                let id_tha = item.id.clone();
                                let thumb_choice_a = thumb_choice.clone();
                                let on_thumb_a = Callback::from(move |_: MouseEvent| {
                                    thumb_choice_a.set(with_variant(&thumb_choice_a, &id_tha, "a"));
                                });
                                let id_thb = item.id.clone();
                                let thumb_choice_b = thumb_choice.clone();
                                let on_thumb_b = Callback::from(move |_: MouseEvent| {
                                    thumb_choice_b.set(with_variant(&thumb_choice_b, &id_thb, "b"));
                                });

                                let thumb_a_style = if sel_thumb == "a" {
                                    "padding: 4px; border-radius: 8px; border: 2px solid #ef4444; background: transparent; cursor: pointer;"
                                } else {
                                    "padding: 4px; border-radius: 8px; border: 1px solid #334155; background: transparent; cursor: pointer;"
                                };
                                let thumb_b_style = if sel_thumb == "b" {
                                    "padding: 4px; border-radius: 8px; border: 2px solid #ef4444; background: transparent; cursor: pointer;"
                                } else {
                                    "padding: 4px; border-radius: 8px; border: 1px solid #334155; background: transparent; cursor: pointer;"
                                };

                                html! {
                                    <li key={item.id.clone()} style="flex-direction: column; align-items: stretch; gap: 0.65rem;">
                                        <div class="row wrap" style="justify-content: space-between; gap: 0.5rem;">
                                            <div>
                                                <strong>{ &item.title }</strong>
                                                <div class="muted" style="font-size: 0.82rem; margin-top: 0.15rem;">
                                                    { format!(
                                                        "{} · {} · {} tags SEO{}",
                                                        format_duration_minutes(item.duration_seconds),
                                                        format_size_mb(item.size_mb),
                                                        tags_count,
                                                        srt_note
                                                    ) }
                                                </div>
                                            </div>
                                            <div class="row wrap" style="gap: 0.45rem;">
                                                <button
                                                    type="button"
                                                    class="button"
                                                    disabled={is_preparing || is_uploading}
                                                    onclick={on_prepare}
                                                >
                                                    { if is_preparing {
                                                        "Đang tạo gói..."
                                                    } else if pkg.is_some() {
                                                        "Tạo lại SEO + Thumb A/B"
                                                    } else {
                                                        "Tạo gói SEO + Thumb A/B"
                                                    }}
                                                </button>
                                                <select
                                                    value={sel_privacy.clone()}
                                                    onchange={on_privacy_change}
                                                    aria-label="Chế độ đăng YouTube"
                                                    style="min-width: 170px;"
                                                >
                                                    <option value="private" selected={sel_privacy == "private"}>
                                                        { format!("Hẹn giờ {:02}:00 VN", publish_hour_vn) }
                                                    </option>
                                                    <option value="public" selected={sel_privacy == "public"}>
                                                        { "Đăng Public ngay" }
                                                    </option>
                                                    <option value="unlisted" selected={sel_privacy == "unlisted"}>
                                                        { "Unlisted (Không công khai)" }
                                                    </option>
                                                </select>
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    disabled={is_uploading || is_preparing}
                                                    onclick={on_publish}
                                                >
                                                    { if is_uploading {
                                                        "Đang upload YouTube..."
                                                    } else if sel_privacy == "public" {
                                                        "Tải lên & Public ngay"
                                                    } else if sel_privacy == "unlisted" {
                                                        "Tải lên Unlisted"
                                                    } else {
                                                        "Tải lên YouTube"
                                                    }}
                                                </button>
                                            </div>
                                        </div>

                                        { if let Some(err) = item
                                            .active_task
                                            .as_ref()
                                            .and_then(|t| t.error.as_deref())
                                            .filter(|s| !s.is_empty())
                                        {
                                            html! {
                                                <div class="muted" style="color: #f87171; font-size: 0.85rem;">
                                                    { format!("Lỗi upload: {err}") }
                                                </div>
                                            }
                                        } else {
                                            html! {}
                                        }}

                                        { if let Some(p) = pkg {
                                            html! {
                                                <div class="row wrap" style="gap: 0.75rem; align-items: flex-start;">
                                                    <div style="flex: 1 1 260px; display: grid; gap: 0.35rem;">
                                                        <label style="display: flex; gap: 0.4rem; cursor: pointer; font-size: 0.88rem;">
                                                            <input
                                                                type="radio"
                                                                name={format!("title-{}", item.id)}
                                                                checked={sel_title == "a"}
                                                                onchange={on_title_a}
                                                            />
                                                            <span>
                                                                <strong>{ "Title A: " }</strong>
                                                                { p.title_a.as_deref().unwrap_or("") }
                                                            </span>
                                                        </label>
                                                        { if let Some(title_b) = p.title_b.as_deref().filter(|s| !s.is_empty()) {
                                                            html! {
                                                                <label style="display: flex; gap: 0.4rem; cursor: pointer; font-size: 0.88rem;">
                                                                    <input
                                                                        type="radio"
                                                                        name={format!("title-{}", item.id)}
                                                                        checked={sel_title == "b"}
                                                                        onchange={on_title_b}
                                                                    />
                                                                    <span>
                                                                        <strong>{ "Title B: " }</strong>
                                                                        { title_b }
                                                                    </span>
                                                                </label>
                                                            }
                                                        } else {
                                                            html! {}
                                                        }}
                                                    </div>

                                                    <div class="row wrap" style="gap: 0.6rem;">
                                                        { if let Some(url) = item.thumbnail_url.as_deref().filter(|s| !s.is_empty()) {
                                                            html! {
                                                                <button type="button" onclick={on_thumb_a} style={thumb_a_style}>
                                                                    <img
                                                                        src={url.to_string()}
                                                                        alt="Thumbnail A"
                                                                        style="width: 160px; aspect-ratio: 16/9; object-fit: cover; border-radius: 4px; display: block;"
                                                                    />
                                                                    <span class="muted" style="font-size: 0.75rem;">
                                                                        { if sel_thumb == "a" { "Thumb A ✓" } else { "Thumb A" } }
                                                                    </span>
                                                                </button>
                                                            }
                                                        } else {
                                                            html! {}
                                                        }}
                                                        { if let Some(url) = item.backup_thumbnail_url.as_deref().filter(|s| !s.is_empty()) {
                                                            html! {
                                                                <button type="button" onclick={on_thumb_b} style={thumb_b_style}>
                                                                    <img
                                                                        src={url.to_string()}
                                                                        alt="Thumbnail B"
                                                                        style="width: 160px; aspect-ratio: 16/9; object-fit: cover; border-radius: 4px; display: block;"
                                                                    />
                                                                    <span class="muted" style="font-size: 0.75rem;">
                                                                        { if sel_thumb == "b" { "Thumb B ✓" } else { "Thumb B" } }
                                                                    </span>
                                                                </button>
                                                            }
                                                        } else {
                                                            html! {}
                                                        }}
                                                    </div>
                                                </div>
                                            }
                                        } else {
                                            html! {}
                                        }}
                                    </li>
                                }
                            })}
                        </ul>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Không còn tập nào chờ đăng"
                            reason={Some("Khi tập mới dựng xong master video, tập sẽ tự hiện ở đây để tạo gói SEO + duyệt Thumbnail A/B và bấm đăng 1 chạm.".to_string())}
                        />
                    }
                }}
            </Panel>

            <div class="columns-2">
                <Panel class_name="block" aria_label="Đang xếp lịch">
                    <PanelHead
                        eyebrow="Scheduled Queue"
                        title={html! { format!("Chờ đến {:02}:00 VN ({})", publish_hour_vn, due_items.len()) }}
                        level={3}
                    />
                    { if !due_items.is_empty() {
                        html! {
                            <ul class="queue-list">
                                { for due_items.iter().map(|item| html! {
                                    <li key={item.id.clone()} style="flex-direction: column; align-items: stretch; gap: 0.5rem;">
                                        <div class="row" style="gap: 0.75rem; align-items: center;">
                                            { if let Some(url) = item.thumbnail_url.as_deref().filter(|s| !s.is_empty()) {
                                                html! {
                                                    <img
                                                        src={url.to_string()}
                                                        alt={item.title.clone()}
                                                        style="width: 136px; aspect-ratio: 16/9; object-fit: cover; border-radius: 6px;"
                                                    />
                                                }
                                            } else {
                                                html! {}
                                            }}
                                            <div style="flex: 1;">
                                                <strong>{ &item.title }</strong>
                                                <div class="row wrap" style="gap: 0.45rem; margin-top: 0.3rem; align-items: center;">
                                                    <StateBadge tone={Tone::Warn}>
                                                        { format!("Lên sóng: {}", format_vn_schedule(item.publish_at.as_deref())) }
                                                    </StateBadge>
                                                    { if let Some(vid) = item.youtube_video_id.as_deref().filter(|s| !s.is_empty()) {
                                                        html! { <span class="muted" style="font-size: 0.8rem;"><code>{ vid }</code></span> }
                                                    } else {
                                                        html! {}
                                                    }}
                                                </div>
                                            </div>
                                        </div>
                                        { render_queue_links(item) }
                                    </li>
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Chưa có video chờ hẹn giờ"
                                reason={Some("Bấm 'Lên lịch 17:00 VN & Đăng YouTube' ở danh sách trên để xếp lịch tự động.".to_string())}
                            />
                        }
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Đã phát hành">
                    <PanelHead
                        eyebrow="Published on YouTube"
                        title={html! { format!("Đã lên kênh ({})", published_items.len()) }}
                        level={3}
                    />
                    { if !published_items.is_empty() {
                        html! {
                            <ul class="queue-list">
                                { for published_items.iter().map(|item| {
                                    let yt_id = item.youtube_video_id.as_deref().unwrap_or("—");
                                    html! {
                                        <li key={item.id.clone()} style="flex-direction: column; align-items: stretch; gap: 0.5rem;">
                                            <div class="row" style="gap: 0.75rem; align-items: center;">
                                                { if let Some(url) = item.thumbnail_url.as_deref().filter(|s| !s.is_empty()) {
                                                    html! {
                                                        <img
                                                            src={url.to_string()}
                                                            alt={item.title.clone()}
                                                            style="width: 120px; aspect-ratio: 16/9; object-fit: cover; border-radius: 6px;"
                                                        />
                                                    }
                                                } else {
                                                    html! {}
                                                }}
                                                <div style="flex: 1;">
                                                    <strong>{ &item.title }</strong>
                                                    <div class="muted" style="font-size: 0.82rem; margin-top: 0.2rem;">
                                                        { "ID: " }
                                                        <code>{ yt_id }</code>
                                                        { format!(" · {}", stamp(Some(item.updated_at.as_str()))) }
                                                    </div>
                                                </div>
                                            </div>
                                            { render_queue_links(item) }
                                        </li>
                                    }
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Chưa có tập đã đăng"
                                reason={Some("Upload một tập lên YouTube để hiện danh sách tại đây.".to_string())}
                            />
                        }
                    }}
                </Panel>
            </div>
        </>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_duration_and_size_safely() {
        assert_eq!(format_duration_minutes(None), "—");
        assert_eq!(format_duration_minutes(Some(0.0)), "—");
        assert_eq!(format_duration_minutes(Some(900.0)), "15.0 phút");
        assert_eq!(format_duration_minutes(Some(f64::NAN)), "—");
        assert_eq!(format_size_mb(None), "— MB");
        assert_eq!(format_size_mb(Some(142.5)), "142.5 MB");
    }

    #[test]
    fn updates_variant_selection_immutably() {
        let base = HashMap::new();
        assert_eq!(selected_variant(&base, "ep1"), "a");
        let next = with_variant(&base, "ep1", "b");
        assert_eq!(selected_variant(&base, "ep1"), "a");
        assert_eq!(selected_variant(&next, "ep1"), "b");
    }

    #[test]
    fn maps_automation_states_to_vietnamese_labels_with_tone() {
        assert_eq!(automation_state_label("disabled"), ("Đã tắt lịch", Tone::Idle));
        assert_eq!(automation_state_label("waiting"), ("Đang chờ", Tone::Warn));
        assert_eq!(automation_state_label("cooling_down"), ("Chờ hạ nhiệt", Tone::Warn));
        assert_eq!(automation_state_label("running"), ("Đang chạy", Tone::Ok));
        assert_eq!(automation_state_label("succeeded"), ("Thành công", Tone::Ok));
        assert_eq!(automation_state_label("failed"), ("Thất bại", Tone::Bad));
        assert_eq!(automation_state_label("weird"), ("Chưa rõ", Tone::Idle));
    }

    #[test]
    fn describes_gate_with_code_label_detail_and_retry() {
        let gate = AutomationGate {
            code: Some("mode_in_flight".to_string()),
            detail: Some("ep-123 đang chạy video".to_string()),
            retry_at: None,
        };
        let text = gate_text(&gate);
        assert!(text.contains("Mode đang có episode chạy"));
        assert!(text.contains("mode_in_flight"));
        assert!(text.contains("ep-123 đang chạy video"));
        assert!(!text.contains("Thử lại"));
        assert_eq!(gate_label("kill_switch"), "Kill switch đang bật");
        assert_eq!(gate_label("pipeline_busy"), "Pipeline khác đang chạy");
        assert!(gate_text(&AutomationGate::default()).contains("Cổng đang chặn"));
    }

    #[test]
    fn detects_active_runs_across_json_shapes() {
        assert!(!has_active_run(&Value::Null));
        assert!(!has_active_run(&Value::Bool(false)));
        assert!(!has_active_run(&json!("")));
        assert!(!has_active_run(&json!({})));
        assert!(!has_active_run(&json!([])));
        assert!(has_active_run(&json!(true)));
        assert!(has_active_run(&json!("run-1")));
        assert!(has_active_run(&json!({ "id": "run-1", "status": "running" })));

        let running = AutomationMode {
            mode: "flow".to_string(),
            state: "running".to_string(),
            ..Default::default()
        };
        assert!(mode_is_active(&running));
        let disabled = AutomationMode {
            mode: "flow".to_string(),
            state: "disabled".to_string(),
            ..Default::default()
        };
        assert!(!mode_is_active(&disabled));
    }

    #[test]
    fn interprets_run_now_success_and_gate_block() {
        let ok = run_now_verdict(&json!({ "ok": true, "run": { "status": "running" } }));
        assert!(ok.is_ok());
        let ok_started = run_now_verdict(&json!({ "started": true, "mode": "gemini" }));
        assert!(ok_started.is_ok());

        let blocked = run_now_verdict(&json!({
            "ok": false,
            "gate": { "code": "pipeline_busy", "detail": "mode flow đang giữ guard" }
        }))
        .expect_err("must be blocked");
        assert!(blocked.contains("Pipeline khác đang chạy"));
        assert!(blocked.contains("mode flow đang giữ guard"));

        let kill = run_now_verdict(&json!({ "gate_code": "kill_switch" }))
            .expect_err("must be blocked");
        assert!(kill.contains("Kill switch"));

        let waiting = run_now_verdict(&json!({ "status": "waiting", "detail": "chờ cổng" }))
            .expect_err("waiting is not started");
        assert!(waiting.contains("chờ cổng"));
    }

    #[test]
    fn maps_timeline_states_and_progress() {
        assert_eq!(timeline_class("done"), "done");
        assert_eq!(timeline_class("current"), "current");
        assert_eq!(timeline_class("pending"), "pending");
        assert_eq!(timeline_class("xyz"), "pending");
        assert_eq!(timeline_label("done"), "Đã xong");
        assert_eq!(timeline_label("current"), "Đang làm");
        assert_eq!(timeline_label("pending"), "Chưa tới");

        let explicit = AutomationProgress {
            percent: Some(42.0),
            ..Default::default()
        };
        assert_eq!(progress_percent(&explicit), Some(42.0));
        let derived = AutomationProgress {
            completed_jobs: Some(2),
            total_steps: Some(8),
            current_step: Some("audio".to_string()),
            percent: None,
        };
        assert_eq!(progress_percent(&derived), Some(25.0));
        assert!(progress_summary(&derived).contains("audio"));
        assert!(progress_summary(&derived).contains("2/8"));
        assert_eq!(
            progress_percent(&AutomationProgress::default()),
            None
        );
    }

    #[test]
    fn maps_mode_links_without_new_routes() {
        assert_eq!(mode_route("flow"), Route::ModeA);
        assert_eq!(mode_route("code"), Route::ModeA);
        assert_eq!(mode_route("gemini"), Route::Review);
        assert_eq!(mode_route("unknown"), Route::Review);
    }
}
