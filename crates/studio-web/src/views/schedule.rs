use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;

use crate::api::{post_empty_json, post_json, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge};
use crate::components::youtube_oauth::YouTubeOAuthControl;
use crate::format::{format_vn_schedule, stamp, Tone};
use crate::routes::Route;
use crate::types::{ScheduleItem, SchedulePayload};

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
    let schedule = use_resource::<SchedulePayload>(Some("schedule".to_string()), Some(15_000));
    let busy_id = use_state(String::new);
    let seo_busy = use_state(|| false);
    let notice = use_state(String::new);
    let action_error = use_state(String::new);
    let thumb_choice = use_state(HashMap::<String, String>::new);
    let title_choice = use_state(HashMap::<String, String>::new);
    let privacy_choice = use_state(HashMap::<String, String>::new);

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

            <Panel class_name="block" aria_label="Nhịp xuất bản & Bằng chứng SEO">
                <PanelHead
                    eyebrow="Channel Manager Cadence"
                    title={html! { "Lịch sản xuất, SEO bằng chứng & đăng tự động" }}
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
}
