use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{FormData, HtmlFormElement, HtmlInputElement};
use yew::prelude::*;

use crate::api::{post_empty_json, post_json, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::data_table::Meter;
use crate::components::ui::panel::{Field, Modal, Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge, StatusBadge};
use crate::format::{clock_delay, label_for, label_for_job, stamp, Tone};
use crate::mode_c::{
    build_mode_c_payload, describe_mode_c_start, validate_mode_c_input, ModeCStartInput,
    ModeCStartedEpisode, MODE_C_ENDPOINT,
};
use crate::routes::Route;
use crate::types::{ControlPayload, EpisodeBrief, ProductionSchedules};

fn schedule_summary(schedules: Option<&ProductionSchedules>) -> String {
    let Some(s) = schedules else {
        return "chưa có dữ liệu lịch theo Mode (xem trang Schedule)".to_string();
    };
    let rows = [
        ("Mode A (flow)", &s.flow),
        ("Mode B (code)", &s.code),
        ("Mode C (gemini)", &s.gemini),
    ];
    let enabled: Vec<String> = rows
        .iter()
        .filter(|(_, e)| e.enabled)
        .map(|(name, e)| {
            let cron = e.cron_local.trim();
            format!("{name}: {}", if cron.is_empty() { "—" } else { cron })
        })
        .collect();
    if enabled.is_empty() {
        "chưa bật Mode nào".to_string()
    } else {
        enabled.join(" · ")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterKey {
    All,
    Youtube,
    Rendered,
    Review,
    Active,
}

fn form_string(form_data: &FormData, name: &str) -> String {
    form_data.get(name).as_string().unwrap_or_default()
}

/// Default publish body matching `POST /api/episodes/{id}/youtube/publish` in schedule view:
/// title A, thumbnail A, private + auto-public at the cadence hour (pipeline default).
#[derive(serde::Serialize)]
struct YouTubePublishBody {
    thumbnail_variant: String,
    title_variant: String,
    privacy: String,
    schedule_vn_hour: u32,
}

impl Default for YouTubePublishBody {
    fn default() -> Self {
        Self {
            thumbnail_variant: "a".to_string(),
            title_variant: "a".to_string(),
            privacy: "private".to_string(),
            schedule_vn_hour: 17,
        }
    }
}

fn matches_filter(ep: &EpisodeBrief, filter: FilterKey) -> bool {
    match filter {
        FilterKey::All => true,
        FilterKey::Youtube => {
            ep.youtube
                .as_ref()
                .and_then(|y| y.youtube_video_id.as_deref())
                .is_some_and(|s| !s.is_empty())
                || ep.status == "published"
        }
        FilterKey::Rendered => ep
            .master_video_url
            .as_deref()
            .is_some_and(|s| !s.is_empty()),
        FilterKey::Review => ep.status.contains("review") || ep.status == "final_approved",
        FilterKey::Active => {
            ep.open_jobs > 0 || ep.status == "audio_ready" || ep.status == "video_ready"
        }
    }
}

/// Control (`/`): Read-only Autonomous 8-Agent Studio Observatory + Mode C start trigger.
#[function_component(ControlView)]
pub fn control_view() -> Html {
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(30_000));
    let filter = use_state(|| FilterKey::All);
    let query = use_state(String::new);
    let show_legacy_alerts = use_state(|| false);
    let mode_c_open = use_state(|| false);
    let mode_c_busy = use_state(|| false);
    let mode_c_error = use_state(String::new);
    let mode_c_fallback = use_state(|| false);
    let mode_c_approve_all = use_state(|| true);
    let notice = use_state(String::new);
    let publish_error = use_state(String::new);
    let publish_busy_id = use_state(String::new);

    let start_youtube_publish = {
        let publish_busy_id = publish_busy_id.clone();
        let publish_error = publish_error.clone();
        let notice = notice.clone();
        let refresh = control.refresh.clone();
        Callback::from(move |episode_id: String| {
            if !publish_busy_id.is_empty() {
                return;
            }
            publish_busy_id.set(format!("pub:{episode_id}"));
            publish_error.set(String::new());
            notice.set(String::new());
            let publish_busy_id = publish_busy_id.clone();
            let publish_error = publish_error.clone();
            let notice = notice.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_json::<_, serde_json::Value>(
                    &format!("episodes/{episode_id}/youtube/publish"),
                    &crate::views::control::YouTubePublishBody::default(),
                )
                .await
                {
                    Ok(_) => {
                        notice.set(
                            "Đã gửi lệnh tự tạo gói SEO/Thumb (nếu thiếu) & đăng lên YouTube (đang chạy nền).".to_string(),
                        );
                        refresh.emit(());
                    }
                    Err(msg) => {
                        publish_error.set(if msg.is_empty() {
                            "Không thể đăng YouTube — kiểm tra OAuth ở tab Settings".to_string()
                        } else {
                            msg
                        });
                    }
                }
                publish_busy_id.set(String::new());
            });
        })
    };

    let start_mode_c_quick = {
        let mode_c_busy = mode_c_busy.clone();
        let mode_c_error = mode_c_error.clone();
        let mode_c_fallback = mode_c_fallback.clone();
        let notice = notice.clone();
        let refresh = control.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if *mode_c_busy {
                return;
            }
            mode_c_busy.set(true);
            mode_c_error.set(String::new());
            notice.set(String::new());
            let mode_c_busy = mode_c_busy.clone();
            let mode_c_error = mode_c_error.clone();
            let mode_c_fallback = mode_c_fallback.clone();
            let notice = notice.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_empty_json::<ModeCStartedEpisode>(MODE_C_ENDPOINT).await {
                    Ok(episode) => {
                        mode_c_fallback.set(false);
                        notice.set(describe_mode_c_start(&episode));
                        refresh.emit(());
                    }
                    Err(err) => {
                        mode_c_error.set(err);
                        mode_c_fallback.set(true);
                    }
                }
                mode_c_busy.set(false);
            });
        })
    };

    let open_manual_mode_c = {
        let mode_c_error = mode_c_error.clone();
        let mode_c_open = mode_c_open.clone();
        let mode_c_approve_all = mode_c_approve_all.clone();
        Callback::from(move |_: MouseEvent| {
            mode_c_error.set(String::new());
            mode_c_approve_all.set(true);
            mode_c_open.set(true);
        })
    };

    let close_manual_mode_c = {
        let mode_c_busy = mode_c_busy.clone();
        let mode_c_open = mode_c_open.clone();
        let mode_c_error = mode_c_error.clone();
        Callback::from(move |()| {
            if *mode_c_busy {
                return;
            }
            mode_c_open.set(false);
            mode_c_error.set(String::new());
        })
    };

    let close_manual_click = {
        let close = close_manual_mode_c.clone();
        Callback::from(move |_: MouseEvent| close.emit(()))
    };

    let on_toggle_approve_all = {
        let mode_c_approve_all = mode_c_approve_all.clone();
        Callback::from(move |e: Event| {
            if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
                mode_c_approve_all.set(input.checked());
            }
        })
    };

    let submit_manual_mode_c = {
        let mode_c_busy = mode_c_busy.clone();
        let mode_c_error = mode_c_error.clone();
        let mode_c_open = mode_c_open.clone();
        let mode_c_fallback = mode_c_fallback.clone();
        let mode_c_approve_all = mode_c_approve_all.clone();
        let notice = notice.clone();
        let refresh = control.refresh.clone();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *mode_c_busy {
                return;
            }
            let Some(form) = event
                .target()
                .and_then(|t| t.dyn_into::<HtmlFormElement>().ok())
            else {
                return;
            };
            let Ok(form_data) = FormData::new_with_form(&form) else {
                mode_c_error.set("Không đọc được dữ liệu biểu mẫu.".to_string());
                return;
            };
            let input = ModeCStartInput {
                title: form_string(&form_data, "title"),
                source_url: form_string(&form_data, "source_url"),
                source_text: form_string(&form_data, "source_text"),
                approve_all: *mode_c_approve_all,
            };
            let invalid = validate_mode_c_input(&input);
            if !invalid.is_empty() {
                mode_c_error.set(invalid.to_string());
                return;
            }
            let payload = build_mode_c_payload(&input);
            mode_c_busy.set(true);
            mode_c_error.set(String::new());
            let mode_c_busy = mode_c_busy.clone();
            let mode_c_error = mode_c_error.clone();
            let mode_c_open = mode_c_open.clone();
            let mode_c_fallback = mode_c_fallback.clone();
            let notice = notice.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_json::<_, ModeCStartedEpisode>(MODE_C_ENDPOINT, &payload).await {
                    Ok(episode) => {
                        mode_c_open.set(false);
                        mode_c_fallback.set(false);
                        notice.set(describe_mode_c_start(&episode));
                        refresh.emit(());
                    }
                    Err(err) => {
                        mode_c_error.set(err);
                    }
                }
                mode_c_busy.set(false);
            });
        })
    };

    let on_refresh = {
        let refresh = control.refresh.clone();
        Callback::from(move |_: MouseEvent| refresh.emit(()))
    };

    let on_search = {
        let query = query.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
                query.set(input.value());
            }
        })
    };

    let on_toggle_legacy = {
        let show = show_legacy_alerts.clone();
        Callback::from(move |_: MouseEvent| show.set(!*show))
    };

    let data = control.data.as_ref();
    let episodes = data.map(|d| d.episodes.as_slice()).unwrap_or(&[]);
    let active_jobs = data.map(|d| d.active_jobs.as_slice()).unwrap_or(&[]);
    let running = active_jobs.first();
    let blocked = data.map(|d| d.blocked.as_slice()).unwrap_or(&[]);
    let assets = data.and_then(|d| d.studio_assets.as_ref());

    let q_lower = query.trim().to_lowercase();
    let filtered_episodes: Vec<&EpisodeBrief> = episodes
        .iter()
        .filter(|ep| {
            if !q_lower.is_empty()
                && !ep.title.to_lowercase().contains(&q_lower)
                && !ep.id.to_lowercase().contains(&q_lower)
            {
                return false;
            }
            matches_filter(ep, *filter)
        })
        .collect();

    let count_all = episodes.len();
    let count_youtube = episodes
        .iter()
        .filter(|e| matches_filter(e, FilterKey::Youtube))
        .count();
    let count_rendered = episodes
        .iter()
        .filter(|e| matches_filter(e, FilterKey::Rendered))
        .count();
    let count_review = episodes
        .iter()
        .filter(|e| matches_filter(e, FilterKey::Review))
        .count();
    let count_active = episodes
        .iter()
        .filter(|e| matches_filter(e, FilterKey::Active))
        .count();

    let publish_hour_vn = data
        .and_then(|d| d.schedule.as_ref())
        .and_then(|s| s.publish_hour_vn)
        .unwrap_or(17);
    let publish_hour_str = format!("{publish_hour_vn:02}:00");
    let cron_summary = schedule_summary(
        data.and_then(|d| {
            d.production_schedules.as_ref().or_else(|| {
                d.schedule
                    .as_ref()
                    .and_then(|s| s.production_schedules.as_ref())
            })
        }),
    );
    let youtube_configured = data
        .and_then(|d| d.providers.get("youtube"))
        .and_then(|p| p.configured)
        .unwrap_or(false);
    let mode_b_gpu = assets.is_some_and(|a| a.mode_b_gpu);
    let agent_roles = assets.map(|a| a.agent_roles).unwrap_or(8);
    let templates_total = assets.map(|a| a.templates_total).unwrap_or(16);
    let action_templates = assets.map(|a| a.action_templates).unwrap_or(9);
    let bgm_tracks = assets.map(|a| a.bgm_tracks).unwrap_or(0);
    let published_count = data.map(|d| d.counts.published).unwrap_or(0);
    let rendered_masters = data.and_then(|d| d.counts.rendered_masters).unwrap_or(0);

    let tabs = [
        (FilterKey::All, format!("Tất cả ({count_all})")),
        (
            FilterKey::Youtube,
            format!("Đã lên YouTube ({count_youtube})"),
        ),
        (
            FilterKey::Rendered,
            format!("Có video master ({count_rendered})"),
        ),
        (
            FilterKey::Review,
            format!("Chờ duyệt / Đã duyệt ({count_review})"),
        ),
        (FilterKey::Active, format!("Đang xử lý ({count_active})")),
    ];

    html! {
        <>
            <ErrorNote message={control.error.clone()} />
            { if !publish_error.is_empty() {
                html! { <ErrorNote message={(*publish_error).clone()} /> }
            } else {
                html! {}
            }}
            { if !*mode_c_open {
                html! { <ErrorNote message={(*mode_c_error).clone()} /> }
            } else {
                html! {}
            }}
            { if !notice.is_empty() {
                html! {
                    <p class="notice" role="status">
                        { format!("{} ", *notice) }
                        <AppLink route={Route::Monitor} style="text-decoration: underline">
                            { "Mở Monitor" }
                        </AppLink>
                    </p>
                }
            } else {
                html! {}
            }}

            // 1. Autonomous Status Header + manual Mode C trigger
            <Panel class_name="hero" aria_label="Trạng thái vận hành tự động">
                <div style="min-width: 0">
                    <p class="eyebrow">{ "Autonomous 8-Agent Studio · Tổng quan" }</p>
                    <h2>{ "Mr. Kane's Horror Stories vận hành tự động qua Orca Automation" }</h2>
                    <p class="muted">
                        { "8 Agent tự chọn truyện, viết kịch bản Victor Kane, dựng hình " }
                        <strong>{ "Mode A (Google Flow)" }</strong>
                        { " hoặc " }
                        <strong>{ "Mode B (HyperFrames GPU)" }</strong>
                        { ", phản biện Thumbnail và xếp lịch đăng lúc " }
                        <strong>{ format!("{publish_hour_str} GMT+7") }</strong>
                        { " mỗi ngày." }
                    </p>
                </div>
                <div class="row wrap" style="justify-content: flex-end">
                    <StateBadge tone={Tone::Ok}>{ format!("{agent_roles} Agents") }</StateBadge>
                    <StateBadge tone={if mode_b_gpu { Tone::Ok } else { Tone::Warn }}>
                        { if mode_b_gpu { "GPU NVENC: Bật" } else { "CPU Mode" } }
                    </StateBadge>
                    <StateBadge tone={if youtube_configured { Tone::Ok } else { Tone::Warn }}>
                        { if youtube_configured {
                            "YouTube API: Kết nối"
                        } else {
                            "YouTube: Chưa kết nối"
                        }}
                    </StateBadge>
                    <button
                        type="button"
                        class="button primary"
                        disabled={*mode_c_busy}
                        onclick={start_mode_c_quick}
                    >
                        { if *mode_c_busy {
                            "Đang bắt đầu Mode C…"
                        } else {
                            "▶ Tạo video bằng Mode C"
                        }}
                    </button>
                    { if *mode_c_fallback {
                        html! {
                            <button
                                type="button"
                                class="button"
                                disabled={*mode_c_busy}
                                onclick={open_manual_mode_c}
                            >
                                { "Dán truyện" }
                            </button>
                        }
                    } else {
                        html! {}
                    }}
                    <button type="button" class="button" onclick={on_refresh}>
                        { "Làm mới" }
                    </button>
                </div>
            </Panel>

            // 2. Four Real-Data KPI Cards
            <section
                aria-label="Chỉ số thực tế"
                style="display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 12px"
            >
                <article class="card">
                    <p class="eyebrow">{ "Trạng thái xưởng" }</p>
                    <h3>
                        { if let Some(job) = running {
                            label_for_job(Some(&job.kind))
                        } else {
                            "Đang chờ lịch kế tiếp".to_string()
                        }}
                    </h3>
                    { if let Some(job) = running {
                        html! {
                            <div class="card-detail">
                                <span>
                                    { job.episode_title.as_deref()
                                        .or(job.episode_id.as_deref())
                                        .unwrap_or("") }
                                </span>
                                <Meter value={job.progress.unwrap_or(0.0)} label="Tiến độ" />
                            </div>
                        }
                    } else {
                        html! {
                            <p class="card-detail">
                                { format!("Không có job chạy tay. Lịch tự động theo Mode: {cron_summary}.") }
                            </p>
                        }
                    }}
                    <div class="card-actions">
                        <AppLink class="button" route={Route::Monitor}>{ "Mở Monitor" }</AppLink>
                        <AppLink class="button" route={Route::Schedule}>{ "Lịch tự động theo Mode" }</AppLink>
                    </div>
                </article>

                <article class="card">
                    <p class="eyebrow">{ "Phát hành YouTube" }</p>
                    <h3>{ format!("{published_count} tập trên kênh · {rendered_masters} master") }</h3>
                    <p class="card-detail">
                        { "Nhịp xuất bản tự động " }
                        <strong>{ format!("1 tập / ngày lúc {publish_hour_str} VN") }</strong>
                        { ". Giám sát 12h · 24h · 48h." }
                    </p>
                    <div class="card-actions">
                        <AppLink class="button" route={Route::Schedule}>{ "Xem lịch đăng" }</AppLink>
                        <AppLink class="button" route={Route::Analytics}>{ "Analytics" }</AppLink>
                    </div>
                </article>

                <article class="card">
                    <p class="eyebrow">{ "Tài nguyên Mode B (0 Credit)" }</p>
                    <h3>{ format!("{templates_total} template · {bgm_tracks} nhạc nền") }</h3>
                    <p class="card-detail">
                        { "Gồm " }
                        <strong>{ format!("{action_templates} template hành động") }</strong>
                        { " (tự mở rộng qua Novel Action Synthesis) và kho nhạc Horror BGM auto-ducking." }
                    </p>
                    <div class="card-actions">
                        <AppLink class="button" route={Route::Library}>{ "Mở Thư viện" }</AppLink>
                    </div>
                </article>

                <article class={if blocked.is_empty() { "card" } else { "card warn" }}>
                    <p class="eyebrow">{ "Tình trạng hệ thống" }</p>
                    <h3>
                        { if blocked.is_empty() {
                            "Sạch — 0 tập bị chặn".to_string()
                        } else {
                            format!("{} tập cũ dang dở", blocked.len())
                        }}
                    </h3>
                    <p class="card-detail">
                        { if blocked.is_empty() {
                            "Không có tập nào lỗi hay bị kẹt trong hàng đợi."
                        } else {
                            "Chỉ có bản ghi Flow cũ từ tháng 11 chưa chạy tiếp; pipeline Mode B mới đang sạch."
                        }}
                    </p>
                    { if !blocked.is_empty() {
                        html! {
                            <div class="card-actions">
                                <button type="button" class="button" onclick={on_toggle_legacy}>
                                    { if *show_legacy_alerts {
                                        "Ẩn chi tiết cũ".to_string()
                                    } else {
                                        format!("Xem {} mục cũ", blocked.len())
                                    }}
                                </button>
                            </div>
                        }
                    } else {
                        html! {}
                    }}
                </article>
            </section>

            // Optional collapsible legacy alerts
            { if *show_legacy_alerts && !blocked.is_empty() {
                html! {
                    <Panel class_name="block" aria_label="Chi tiết tập dang dở lịch sử">
                        <PanelHead
                            eyebrow="Lịch sử cũ"
                            title={html! { { format!("Các tập dang dở từ pipeline cũ ({})", blocked.len()) } }}
                            level={3}
                        />
                        <ul class="alert-list">
                            { for blocked.iter().map(|ep| html! {
                                <li key={ep.id.clone()} class="alert-row">
                                    <div style="min-width: 0">
                                        <strong>{ &ep.title }</strong>
                                        <p class="job-error" style="margin: 4px 0; font-size: 12.5px; overflow-wrap: anywhere">
                                            { crate::format::format_blocked_reason(&ep.blocked_reason) }
                                        </p>
                                        <small class="muted">
                                            { format!(
                                                "Trạng thái: {} · cập nhật {}",
                                                label_for(Some(&ep.status)),
                                                stamp(Some(&ep.updated_at))
                                            )}
                                        </small>
                                    </div>
                                    <div class="alert-actions">
                                        <AppLink class="button" route={Route::Review} episode={Some(ep.id.clone())}>
                                            { "Xem tập" }
                                        </AppLink>
                                    </div>
                                </li>
                            })}
                        </ul>
                    </Panel>
                }
            } else {
                html! {}
            }}

            // 3. Clean Read-Only Episode Feed
            <Panel class_name="block" aria_label="Danh sách tập đã sản xuất">
                <div class="panel-head" style="flex-wrap: wrap; align-items: center">
                    <div>
                        <p class="eyebrow">{ "Hồ sơ toàn bộ tập · studio.db" }</p>
                        <h2>{ format!("Danh sách tập ({}/{})", filtered_episodes.len(), episodes.len()) }</h2>
                    </div>
                    <div class="row wrap" style="gap: 8px">
                        <input
                            type="search"
                            value={(*query).clone()}
                            oninput={on_search}
                            placeholder="Tìm tên tập…"
                            style="padding: 7px 11px; border-radius: 6px; border: 1px solid var(--line-strong); background: var(--night); color: var(--paper); width: 220px"
                        />
                        { if let Some(d) = data {
                            html! {
                                <span class="muted" style="font-size: 12px">
                                    { format!("Đồng bộ {}", clock_delay(Some(&d.generated_at))) }
                                </span>
                            }
                        } else {
                            html! {}
                        }}
                    </div>
                </div>

                <div class="workspace-tabs" role="tablist">
                    { for tabs.into_iter().map(|(key, label)| {
                        let active = *filter == key;
                        let filter_handle = filter.clone();
                        let onclick = Callback::from(move |_: MouseEvent| filter_handle.set(key));
                        html! {
                            <button
                                type="button"
                                role="tab"
                                aria-selected={if active { "true" } else { "false" }}
                                class={if active { "workspace-tab active" } else { "workspace-tab" }}
                                onclick={onclick}
                            >
                                { label }
                            </button>
                        }
                    })}
                </div>

                { if !filtered_episodes.is_empty() {
                    html! {
                        <div style="display: grid; gap: 10px">
                            { for filtered_episodes.into_iter().map(|ep| {
                                let has_thumb = ep.thumbnail_url.as_deref().is_some_and(|s| !s.is_empty());
                                let grid_cols = if has_thumb {
                                    "display: grid; grid-template-columns: 168px minmax(0, 1fr) auto; gap: 14px; align-items: center; padding: 12px 14px; border: 1px solid var(--line); border-radius: 8px; background: var(--panel2)"
                                } else {
                                    "display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 14px; align-items: center; padding: 12px 14px; border: 1px solid var(--line); border-radius: 8px; background: var(--panel2)"
                                };
                                let yt_live = ep.youtube.as_ref().and_then(|y| y.youtube_video_id.as_deref()).is_some_and(|s| !s.is_empty());
                                let yt_watch = ep.youtube.as_ref().and_then(|y| y.watch_url.as_deref()).filter(|s| !s.is_empty());
                                html! {
                                    <article key={ep.id.clone()} style={grid_cols}>
                                        { if let Some(thumb) = ep.thumbnail_url.as_deref().filter(|s| !s.is_empty()) {
                                            html! {
                                                <AppLink route={Route::Review} episode={Some(ep.id.clone())}>
                                                    <img
                                                        src={thumb.to_string()}
                                                        alt={ep.title.clone()}
                                                        style="width: 168px; aspect-ratio: 16/9; object-fit: cover; border-radius: 6px; border: 1px solid var(--line); display: block"
                                                    />
                                                </AppLink>
                                            }
                                        } else {
                                            html! {}
                                        }}

                                        <div style="min-width: 0; display: grid; gap: 5px">
                                            <div class="row wrap" style="gap: 6px">
                                                <StatusBadge status={Some(ep.status.clone())} />
                                                { if yt_live {
                                                    html! { <StateBadge tone={Tone::Ok}>{ "YouTube Live" }</StateBadge> }
                                                } else {
                                                    html! {}
                                                }}
                                                { if let Some(qc) = ep.qc_overall.filter(|&v| v > 0.0) {
                                                    html! { <StateBadge tone={Tone::Ok}>{ format!("QC {qc}/10") }</StateBadge> }
                                                } else {
                                                    html! {}
                                                }}
                                                { if ep.master_video_url.as_deref().is_some_and(|s| !s.is_empty()) {
                                                    html! { <StateBadge tone={Tone::Idle}>{ "Có MP4" }</StateBadge> }
                                                } else {
                                                    html! {}
                                                }}
                                            </div>
                                            <AppLink
                                                route={Route::Review}
                                                episode={Some(ep.id.clone())}
                                                style="font-weight: 600; font-size: 14.5px; line-height: 1.35"
                                            >
                                                { ep.title.as_str() }
                                            </AppLink>
                                            <div class="muted" style="font-size: 12px; display: flex; flex-wrap: wrap; gap: 8px">
                                                <span>
                                                    { if ep.scene_count > 0 {
                                                        format!("{} scene", ep.scene_count)
                                                    } else {
                                                        "Chưa chia scene".to_string()
                                                    }}
                                                </span>
                                                { if let Some(dur) = ep.duration_seconds.filter(|&d| d > 0.0) {
                                                    html! { <span>{ format!("· {:.1} phút", dur / 60.0) }</span> }
                                                } else {
                                                    html! {}
                                                }}
                                                { if let Some(sz) = ep.size_mb.filter(|&s| s > 0.0) {
                                                    html! { <span>{ format!("· {sz} MB") }</span> }
                                                } else {
                                                    html! {}
                                                }}
                                                <span>{ format!("· Cập nhật {}", stamp(Some(&ep.updated_at))) }</span>
                                            </div>
                                        </div>

                                        <div class="row wrap" style="justify-content: flex-end; gap: 6px">
                                            <AppLink
                                                class="button primary"
                                                route={Route::Review}
                                                episode={Some(ep.id.clone())}
                                            >
                                                { "Xem & Hậu kiểm" }
                                            </AppLink>
                                            { if let Some(watch_url) = yt_watch {
                                                html! {
                                                    <a class="button" href={watch_url.to_string()} target="_blank" rel="noreferrer">
                                                        { "YouTube" }
                                                    </a>
                                                }
                                            } else if !yt_live && ep.master_video_url.as_deref().is_some_and(|s| !s.is_empty()) {
                                                let pub_id = ep.id.clone();
                                                let pub_busy = *publish_busy_id == format!("pub:{}", ep.id);
                                                html! {
                                                    <button
                                                        type="button"
                                                        class="button"
                                                        disabled={pub_busy || !(*publish_busy_id).is_empty() && !pub_busy}
                                                        onclick={start_youtube_publish.reform(move |_: MouseEvent| pub_id.clone())}
                                                    >
                                                        { if pub_busy { "Đang đăng…" } else { "Đăng YouTube" } }
                                                    </button>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                        </div>
                                    </article>
                                }
                            })}
                        </div>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Không có tập phù hợp bộ lọc"
                            reason={Some("Thử chuyển sang thẻ Tất cả hoặc xóa từ khóa tìm kiếm.".to_string())}
                        />
                    }
                }}
            </Panel>

            { if *mode_c_open {
                html! {
                    <Modal title="Dán truyện để tạo tập Mode C" on_close={close_manual_mode_c}>
                        <form class="form" onsubmit={submit_manual_mode_c}>
                            <Field label="Tiêu đề tập">
                                <input name="title" required={true} maxlength="200" />
                            </Field>
                            <Field
                                label="URL nguồn (tuỳ chọn)"
                                hint={html! { "Dán link Reddit / nguồn truyện nếu có." }}
                            >
                                <input
                                    name="source_url"
                                    maxlength="2000"
                                    placeholder="https://www.reddit.com/r/nosleep/comments/..."
                                />
                            </Field>
                            <Field
                                label="Nội dung truyện"
                                hint={html! { "Mode C nén nội dung này thành beats rồi viết lời tường thuật Victor Kane." }}
                            >
                                <textarea name="source_text" required={true} maxlength="100000" />
                            </Field>
                            <label class="row" style="cursor: pointer; padding-top: 4px">
                                <input
                                    type="checkbox"
                                    name="approve_all"
                                    checked={*mode_c_approve_all}
                                    onchange={on_toggle_approve_all}
                                    style="width: 16px; height: 16px"
                                />
                                <span>{ "Tự duyệt các cổng (chạy liền tới bước hậu kiểm cuối)" }</span>
                            </label>
                            { if !mode_c_error.is_empty() {
                                html! { <ErrorNote message={(*mode_c_error).clone()} /> }
                            } else {
                                html! {}
                            }}
                            <div class="action-row">
                                <button
                                    type="button"
                                    class="button"
                                    disabled={*mode_c_busy}
                                    onclick={close_manual_click}
                                >
                                    { "Huỷ" }
                                </button>
                                <button class="button primary" type="submit" disabled={*mode_c_busy}>
                                    { if *mode_c_busy {
                                        "Đang bắt đầu…"
                                    } else {
                                        "Bắt đầu Mode C"
                                    }}
                                </button>
                            </div>
                        </form>
                    </Modal>
                }
            } else {
                html! {}
            }}
        </>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ProductionScheduleEntry;

    fn entry(enabled: bool, cron: &str) -> ProductionScheduleEntry {
        ProductionScheduleEntry {
            enabled,
            cron_local: cron.to_string(),
        }
    }

    #[test]
    fn schedule_summary_lists_enabled_modes_and_handles_missing_data() {
        assert!(schedule_summary(None).contains("chưa có dữ liệu"));

        let none_enabled = ProductionSchedules {
            flow: entry(false, "15 6 * * *"),
            code: entry(false, ""),
            gemini: entry(false, ""),
        };
        assert_eq!(schedule_summary(Some(&none_enabled)), "chưa bật Mode nào");

        let some_enabled = ProductionSchedules {
            flow: entry(true, "15 6 * * *"),
            code: entry(false, ""),
            gemini: entry(true, "0 12 * * *"),
        };
        let text = schedule_summary(Some(&some_enabled));
        assert!(text.contains("Mode A (flow): 15 6 * * *"));
        assert!(text.contains("Mode C (gemini): 0 12 * * *"));
        assert!(!text.contains("Mode B"));
    }
}
