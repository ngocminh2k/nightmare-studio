use gloo_timers::callback::Timeout;
use serde::Serialize;
use serde_json::Value;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{HtmlSelectElement, HtmlTextAreaElement};
use yew::prelude::*;

use crate::api::{post_json, use_query_param, use_resource};
use crate::components::storyboard::StoryboardGrid;
use crate::components::ui::data_table::{Align, Column, DataTable, KeyValue, KvItem};
use crate::components::ui::panel::{Field, Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge, StatusBadge};
use crate::components::youtube_oauth::YouTubeOAuthControl;
use crate::format::{format_vn_int, label_for, stamp, tone_for_status, Tone};
use crate::types::{ActivityEntry, Episode, Review, ReviewPayload};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewTab {
    Script,
    Qc,
    Feedback,
    Details,
}

#[derive(Serialize)]
struct FeedbackBody<'a> {
    note: &'a str,
}

#[derive(Serialize)]
struct ReviewPublishBody {
    thumbnail_variant: &'static str,
    title_variant: &'static str,
    privacy: String,
    schedule_vn_hour: u32,
}

#[derive(Serialize)]
struct ResumeBody {
    approve_all: bool,
}

/// Pick the episode shown in the review cockpit: an explicit selection wins, then
/// `?episode=<id>` when it exists in the list, else the first episode.
fn resolve_active_episode_id(initial_episode: &str, ids: &[String], selected: &str) -> String {
    if !selected.is_empty() {
        return selected.to_string();
    }
    if !initial_episode.is_empty() && ids.iter().any(|id| id == initial_episode) {
        return initial_episode.to_string();
    }
    ids.first().cloned().unwrap_or_default()
}

fn can_resume_status(status: &str) -> bool {
    matches!(status, "audio_ready" | "assets_ready" | "failed")
}

/// Review (`/review`): compact broadcast cockpit with tabbed lower workspace.
#[function_component(ReviewView)]
pub fn review_view() -> Html {
    let initial_episode = use_query_param("episode");
    let episodes = use_resource::<Vec<Episode>>(Some("episodes".to_string()), Some(30_000));
    let episode_id = use_state(String::new);
    let active_tab = use_state(|| ReviewTab::Script);
    let copied = use_state(|| false);
    let reset_timer = use_mut_ref(|| None::<Timeout>);
    let note = use_state(String::new);
    let sending = use_state(|| false);
    let sent = use_state(String::new);
    let error = use_state(String::new);
    let uploading = use_state(|| false);
    let resuming = use_state(|| false);
    let publish_privacy = use_state(|| "private".to_string());

    let episode_list = episodes.data.as_deref().unwrap_or(&[]);
    let episode_ids: Vec<String> = episode_list.iter().map(|item| item.id.clone()).collect();
    let active_episode_id =
        resolve_active_episode_id(&initial_episode, &episode_ids, episode_id.as_str());

    let review_path = if active_episode_id.is_empty() {
        None
    } else {
        Some(format!("episodes/{active_episode_id}/review"))
    };
    let review = use_resource::<ReviewPayload>(review_path, Some(30_000));

    let on_select_episode = {
        let episode_id = episode_id.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                episode_id.set(sel.value());
            }
        })
    };

    let on_note_input = {
        let note = note.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(area) = e.target_dyn_into::<HtmlTextAreaElement>() {
                note.set(area.value());
            }
        })
    };

    let submit_feedback = {
        let active_episode_id = active_episode_id.clone();
        let note = note.clone();
        let sending = sending.clone();
        let sent = sent.clone();
        let error = error.clone();
        let refresh = review.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if active_episode_id.is_empty() || note.trim().is_empty() {
                return;
            }
            let ep = active_episode_id.clone();
            let note_text = (*note).clone();
            sending.set(true);
            error.set(String::new());
            sent.set(String::new());
            let note = note.clone();
            let sending = sending.clone();
            let sent = sent.clone();
            let error = error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = FeedbackBody { note: &note_text };
                match post_json::<_, Value>(&format!("episodes/{ep}/review"), &body).await {
                    Ok(_) => {
                        sent.set("Đã ghi góp ý và xếp vào hàng đợi orchestrator.".to_string());
                        note.set(String::new());
                        refresh.emit(());
                    }
                    Err(err) => {
                        error.set(err);
                    }
                }
                sending.set(false);
            });
        })
    };

    let payload = review.data.as_ref();
    let episode = payload.map(|p| &p.episode);
    let active_status = episode_list
        .iter()
        .find(|item| item.id == active_episode_id)
        .map(|item| item.status.clone())
        .or_else(|| episode.map(|e| e.status.clone()))
        .unwrap_or_default();
    let show_resume = !active_episode_id.is_empty() && can_resume_status(&active_status);
    let on_resume = {
        let active_episode_id = active_episode_id.clone();
        let resuming = resuming.clone();
        let sent = sent.clone();
        let error = error.clone();
        let episodes_refresh = episodes.refresh.clone();
        let review_refresh = review.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if active_episode_id.is_empty() || *resuming {
                return;
            }
            let ep = active_episode_id.clone();
            let resuming = resuming.clone();
            let sent = sent.clone();
            let error = error.clone();
            let episodes_refresh = episodes_refresh.clone();
            let review_refresh = review_refresh.clone();
            resuming.set(true);
            error.set(String::new());
            sent.set(String::new());
            spawn_local(async move {
                match post_json::<_, Value>(
                    &format!("episodes/{ep}/resume"),
                    &ResumeBody { approve_all: true },
                )
                .await
                {
                    Ok(_) => {
                        sent.set("Đã yêu cầu tiếp tục sản xuất.".to_string());
                        episodes_refresh.emit(());
                        review_refresh.emit(());
                    }
                    Err(err) => {
                        error.set(err);
                    }
                }
                resuming.set(false);
            });
        })
    };
    let verdict = payload.and_then(|p| p.verdict.as_ref());
    let verdict_is_empty =
        verdict.is_some_and(|v| v.state.as_deref() == Some("empty") || v.overall.is_none());
    let script_text = episode
        .and_then(|e| {
            e.script_final
                .as_deref()
                .filter(|s| !s.is_empty())
                .or(e.script_draft.as_deref())
        })
        .unwrap_or("")
        .to_string();
    let word_count = script_text.split_whitespace().count();

    let copy_script = {
        let script_text = script_text.clone();
        let copied = copied.clone();
        let reset_timer = reset_timer.clone();
        Callback::from(move |_: MouseEvent| {
            if script_text.is_empty() {
                return;
            }
            let Some(window) = web_sys::window() else {
                copied.set(false);
                return;
            };
            let clipboard = window.navigator().clipboard();
            let promise = clipboard.write_text(&script_text);
            let copied = copied.clone();
            let reset_timer = reset_timer.clone();
            spawn_local(async move {
                if JsFuture::from(promise).await.is_ok() {
                    copied.set(true);
                    let copied_reset = copied.clone();
                    *reset_timer.borrow_mut() = Some(Timeout::new(1_800, move || {
                        copied_reset.set(false);
                    }));
                } else {
                    copied.set(false);
                }
            });
        })
    };

    let top_error = if !episodes.error.is_empty() {
        episodes.error.clone()
    } else if !review.error.is_empty() {
        review.error.clone()
    } else {
        (*error).clone()
    };

    let review_columns = vec![
        Column::<Review> {
            key: "gate",
            label: "Mục",
            align: Align::Start,
            render: Callback::from(|r: Review| html! { { r.gate } }),
        },
        Column::<Review> {
            key: "decision",
            label: "Trạng thái",
            align: Align::Start,
            render: Callback::from(|r: Review| html! { { label_for(Some(&r.decision)) } }),
        },
        Column::<Review> {
            key: "note",
            label: "Nội dung",
            align: Align::Start,
            render: Callback::from(|r: Review| html! { { r.note } }),
        },
        Column::<Review> {
            key: "created_at",
            label: "Lúc",
            align: Align::Start,
            render: Callback::from(|r: Review| html! { { stamp(Some(&r.created_at)) } }),
        },
    ];

    let activity_columns = vec![
        Column::<ActivityEntry> {
            key: "created_at",
            label: "Thời điểm",
            align: Align::Start,
            render: Callback::from(|a: ActivityEntry| html! { { stamp(Some(&a.created_at)) } }),
        },
        Column::<ActivityEntry> {
            key: "level",
            label: "Mức",
            align: Align::Start,
            render: Callback::from(|a: ActivityEntry| html! { { a.level } }),
        },
        Column::<ActivityEntry> {
            key: "message",
            label: "Nội dung",
            align: Align::Start,
            render: Callback::from(|a: ActivityEntry| html! { { a.message } }),
        },
    ];

    let qc_frames = payload
        .and_then(|p| p.media.as_ref())
        .map(|m| m.qc_frames.as_slice())
        .unwrap_or(&[]);

    html! {
        <>
            // 1. Compact Control Bar
            <Panel class_name="review-toolbar" aria_label="Chọn tập hậu kiểm">
                <label class="field inline">
                    <span>{ "Tập" }</span>
                    <select value={active_episode_id.clone()} onchange={on_select_episode}>
                        { for episode_list.iter().map(|item| html! {
                            <option
                                key={item.id.clone()}
                                value={item.id.clone()}
                                selected={item.id == active_episode_id}
                            >
                                { format!("{} ({})", item.title, label_for(Some(&item.status))) }
                            </option>
                        })}
                    </select>
                </label>

                <div class="row wrap">
                    { if let Some(ep) = episode {
                        html! { <StatusBadge status={Some(ep.status.clone())} /> }
                    } else {
                        html! {}
                    }}
                    { if show_resume {
                        html! {
                            <button
                                type="button"
                                class="button primary"
                                disabled={*resuming}
                                onclick={on_resume}
                            >
                                { if *resuming { "Đang tiếp tục..." } else { "Tiếp tục sản xuất" } }
                            </button>
                        }
                    } else {
                        html! {}
                    }}
                    { if let Some(dur) = payload.and_then(|p| p.media.as_ref()).and_then(|m| m.duration_seconds).filter(|&d| d > 0.0) {
                        html! { <StateBadge tone={Tone::Ok}>{ format!("{:.1} phút", dur / 60.0) }</StateBadge> }
                    } else {
                        html! {}
                    }}
                    { if let Some(sz) = payload.and_then(|p| p.media.as_ref()).and_then(|m| m.size_mb).filter(|&s| s > 0.0) {
                        html! { <StateBadge tone={Tone::Idle}>{ format!("{sz} MB") }</StateBadge> }
                    } else {
                        html! {}
                    }}
                    { if let Some(url) = payload.and_then(|p| p.media.as_ref()).and_then(|m| m.youtube.as_ref()).and_then(|y| y.watch_url.as_deref()).filter(|s| !s.is_empty()) {
                        html! {
                            <a class="button primary" href={url.to_string()} target="_blank" rel="noreferrer">
                                { "Xem YouTube" }
                            </a>
                        }
                    } else {
                        html! {}
                    }}
                    { if let Some(url) = payload.and_then(|p| p.media.as_ref()).and_then(|m| m.youtube.as_ref()).and_then(|y| y.studio_url.as_deref()).filter(|s| !s.is_empty()) {
                        html! {
                            <a class="button" href={url.to_string()} target="_blank" rel="noreferrer">
                                { "YouTube Studio" }
                            </a>
                        }
                    } else {
                        html! {}
                    }}
                    <YouTubeOAuthControl compact={true} on_reauthed={review.refresh.clone()} />
                    { {
                        let has_master = payload
                            .and_then(|p| p.media.as_ref())
                            .and_then(|m| m.master_video_url.as_deref())
                            .is_some_and(|s| !s.is_empty());
                        let already_yt = payload
                            .and_then(|p| p.media.as_ref())
                            .and_then(|m| m.youtube.as_ref())
                            .and_then(|y| y.watch_url.as_deref())
                            .is_some_and(|s| !s.is_empty());
                        if has_master && !already_yt && !active_episode_id.is_empty() {
                            let priv_state = publish_privacy.clone();
                            let on_priv = Callback::from(move |e: Event| {
                                if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                                    priv_state.set(sel.value());
                                }
                            });
                            let ep_pub = active_episode_id.clone();
                            let priv_val = (*publish_privacy).clone();
                            let uploading_cb = uploading.clone();
                            let sent_cb = sent.clone();
                            let error_cb = error.clone();
                            let refresh_cb = review.refresh.clone();
                            let on_upload = Callback::from(move |_: MouseEvent| {
                                uploading_cb.set(true);
                                error_cb.set(String::new());
                                sent_cb.set(String::new());
                                let ep_pub = ep_pub.clone();
                                let priv_val = priv_val.clone();
                                let uploading_cb = uploading_cb.clone();
                                let sent_cb = sent_cb.clone();
                                let error_cb = error_cb.clone();
                                let refresh_cb = refresh_cb.clone();
                                spawn_local(async move {
                                    let body = ReviewPublishBody {
                                        thumbnail_variant: "a",
                                        title_variant: "a",
                                        privacy: priv_val.clone(),
                                        schedule_vn_hour: 17,
                                    };
                                    match post_json::<_, Value>(
                                        &format!("episodes/{ep_pub}/youtube/publish"),
                                        &body,
                                    )
                                    .await
                                    {
                                        Ok(_) => {
                                            sent_cb.set(if priv_val == "public" {
                                                "Đã gửi lệnh tải lên & Public ngay lên YouTube.".to_string()
                                            } else if priv_val == "unlisted" {
                                                "Đã gửi lệnh tải lên Unlisted lên YouTube.".to_string()
                                            } else {
                                                "Đã gửi lệnh tải lên & hẹn giờ 17:00 VN lên YouTube.".to_string()
                                            });
                                            refresh_cb.emit(());
                                        }
                                        Err(msg) => error_cb.set(msg),
                                    }
                                    uploading_cb.set(false);
                                });
                            });
                            html! {
                                <>
                                    <select
                                        value={(*publish_privacy).clone()}
                                        onchange={on_priv}
                                        aria-label="Chế độ đăng YouTube"
                                        style="min-width: 160px;"
                                    >
                                        <option value="private" selected={*publish_privacy == "private"}>
                                            { "Hẹn giờ 17:00 VN" }
                                        </option>
                                        <option value="public" selected={*publish_privacy == "public"}>
                                            { "Đăng Public ngay" }
                                        </option>
                                        <option value="unlisted" selected={*publish_privacy == "unlisted"}>
                                            { "Unlisted" }
                                        </option>
                                    </select>
                                    <button
                                        type="button"
                                        class="button primary"
                                        disabled={*uploading}
                                        onclick={on_upload}
                                    >
                                        { if *uploading { "Đang tải lên YouTube..." } else { "Tải lên YouTube" } }
                                    </button>
                                </>
                            }
                        } else {
                            html! {}
                        }
                    }}
                </div>
            </Panel>

            <ErrorNote message={top_error} />

            { if episode_list.is_empty() {
                html! {
                    <Panel class_name="block" aria_label="Chưa có tập">
                        <EmptyState
                            title="Chưa có tập nào trong studio.db"
                            reason={Some("Bảng episodes đang trống.".to_string())}
                        />
                    </Panel>
                }
            } else {
                html! {}
            }}

            { if let (Some(ep), Some(pl)) = (episode, payload) {
                let scene_count = pl
                    .media
                    .as_ref()
                    .and_then(|m| m.scene_count)
                    .filter(|&n| n > 0)
                    .unwrap_or_else(|| ep.storyboard.as_ref().map_or(0, |s| s.len() as u64));
                let feedback_count = pl.decisions.len() + pl.reviews.len();

                let mut score_entries: Vec<(&String, &Value)> = verdict
                    .and_then(|v| v.scores.as_ref())
                    .map(|m| m.iter().collect())
                    .unwrap_or_default();
                score_entries.sort_by_key(|(k, _)| *k);

                let mut rig_entries: Vec<(&String, &u64)> = pl
                    .acting_direction
                    .as_ref()
                    .map(|a| a.rig_counts.iter().collect())
                    .unwrap_or_default();
                rig_entries.sort_by_key(|(k, _)| *k);

                let tab_script = {
                    let t = active_tab.clone();
                    Callback::from(move |_: MouseEvent| t.set(ReviewTab::Script))
                };
                let tab_qc = {
                    let t = active_tab.clone();
                    Callback::from(move |_: MouseEvent| t.set(ReviewTab::Qc))
                };
                let tab_feedback = {
                    let t = active_tab.clone();
                    Callback::from(move |_: MouseEvent| t.set(ReviewTab::Feedback))
                };
                let tab_details = {
                    let t = active_tab.clone();
                    Callback::from(move |_: MouseEvent| t.set(ReviewTab::Details))
                };

                html! {
                    <>
                        // 2. Above-the-Fold Split Cockpit
                        <Panel class_name="block" aria_label="Bàn duyệt tổng quan">
                            <div class="review-hero">
                                <div>
                                    { if let Some(video_url) = pl.media.as_ref().and_then(|m| m.master_video_url.as_deref()).filter(|s| !s.is_empty()) {
                                        html! {
                                            <video
                                                controls={true}
                                                preload="metadata"
                                                poster={pl.media.as_ref().and_then(|m| m.thumbnail_url.clone())}
                                                src={video_url.to_string()}
                                                style="width: 100%; aspect-ratio: 16/9; border-radius: 8px; background: #08090c; border: 1px solid var(--line); display: block"
                                            />
                                        }
                                    } else {
                                        html! {
                                            <EmptyState
                                                title="Chưa có video master"
                                                reason={Some("Chưa có final_master_with_voiceover.mp4.".to_string())}
                                            />
                                        }
                                    }}

                                    { if let Some(tasks) = pl.agent_tasks.as_ref().filter(|t| !t.is_empty()) {
                                        html! {
                                            <div class="agent-strip">
                                                { for tasks.iter().map(|t| html! {
                                                    <StateBadge key={t.id.clone()} tone={if t.status == "submitted" { Tone::Ok } else { Tone::Warn }}>
                                                        { format!("{}: {}", t.role, t.status) }
                                                    </StateBadge>
                                                })}
                                            </div>
                                        }
                                    } else {
                                        html! {}
                                    }}
                                </div>

                                <div class="stack">
                                    <div class="verdict">
                                        <div class="row wrap" style="justify-content: space-between">
                                            <span class="eyebrow" style="margin: 0">{ "Channel Manager · Packaging" }</span>
                                            { if let Some(pr) = &pl.packaging_review {
                                                html! {
                                                    <StateBadge tone={if pr.verdict == "approve" { Tone::Ok } else { Tone::Warn }}>
                                                        { format!("{} · {}/10", pr.verdict.to_uppercase(), pr.score) }
                                                    </StateBadge>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                        </div>
                                        <div class="thumb-pair">
                                            { if let Some(thumb) = pl.media.as_ref().and_then(|m| m.thumbnail_url.as_deref()).filter(|s| !s.is_empty()) {
                                                html! {
                                                    <figure>
                                                        <a href={thumb.to_string()} target="_blank" rel="noreferrer">
                                                            <img src={thumb.to_string()} alt="Thumbnail chính" />
                                                        </a>
                                                        <figcaption>{ "Thumbnail chính (Live)" }</figcaption>
                                                    </figure>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                            { if let Some(thumb_b) = pl.media.as_ref().and_then(|m| m.backup_thumbnail_url.as_deref()).filter(|s| !s.is_empty()) {
                                                html! {
                                                    <figure>
                                                        <a href={thumb_b.to_string()} target="_blank" rel="noreferrer">
                                                            <img src={thumb_b.to_string()} alt="Thumbnail dự phòng B" />
                                                        </a>
                                                        <figcaption>{ "Bản dự phòng B (12h A/B)" }</figcaption>
                                                    </figure>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                        </div>
                                        { if let Some(notes) = pl.packaging_review.as_ref().map(|p| p.critique_notes.as_str()).filter(|s| !s.is_empty()) {
                                            html! {
                                                <p class="muted" style="margin: 0; font-size: 12px">{ notes }</p>
                                            }
                                        } else {
                                            html! {}
                                        }}
                                    </div>

                                    <div class="verdict">
                                        <div class="row wrap" style="justify-content: space-between">
                                            <span class="eyebrow" style="margin: 0">{ "QC & Acting Director" }</span>
                                            { if let Some(v) = verdict.filter(|_| !verdict_is_empty) {
                                                html! {
                                                    <StateBadge tone={tone_for_status(v.verdict.as_deref())}>
                                                        { format!(
                                                            "{}/10 · {}",
                                                            v.overall.unwrap_or(0.0),
                                                            label_for(v.verdict.as_deref())
                                                        )}
                                                    </StateBadge>
                                                }
                                            } else {
                                                html! { <StateBadge tone={Tone::Idle}>{ "Chưa chấm QC" }</StateBadge> }
                                            }}
                                        </div>
                                        { if !verdict_is_empty && !score_entries.is_empty() {
                                            html! {
                                                <ul class="kv-list">
                                                    { for score_entries.into_iter().map(|(dim, val)| {
                                                        let text = match val {
                                                            Value::Object(_) | Value::Array(_) => serde_json::to_string(val).unwrap_or_default(),
                                                            Value::String(s) => s.clone(),
                                                            other => other.to_string(),
                                                        };
                                                        html! {
                                                            <li key={dim.clone()}>
                                                                <span class="muted">{ dim }</span>
                                                                <strong>{ text }</strong>
                                                            </li>
                                                        }
                                                    })}
                                                </ul>
                                            }
                                        } else {
                                            html! {}
                                        }}
                                        { if !rig_entries.is_empty() {
                                            html! {
                                                <div class="row wrap" style="gap: 5px; margin-top: 4px">
                                                    { for rig_entries.into_iter().map(|(mode, count)| html! {
                                                        <StateBadge
                                                            key={mode.clone()}
                                                            tone={if mode == "uncanny_horror_rig" { Tone::Warn } else { Tone::Idle }}
                                                        >
                                                            { format!("{mode}: {count}") }
                                                        </StateBadge>
                                                    })}
                                                </div>
                                            }
                                        } else {
                                            html! {}
                                        }}
                                    </div>
                                </div>
                            </div>
                        </Panel>

                        // 2b. Storyboard (Mode A only) — REVISED 3 §11.3
                        { if ep.production_mode.as_deref() == Some("flow") {
                            html! { <StoryboardGrid key={active_episode_id.clone()} episode_id={active_episode_id.clone()} /> }
                        } else {
                            html! {}
                        }}

                        // 3. Tabbed Detail Workspace
                        <Panel class_name="block" aria_label="Chi tiết tập theo thẻ">
                            <div class="workspace-tabs" role="tablist">
                                <button
                                    type="button"
                                    role="tab"
                                    aria-selected={if *active_tab == ReviewTab::Script { "true" } else { "false" }}
                                    class={if *active_tab == ReviewTab::Script { "workspace-tab active" } else { "workspace-tab" }}
                                    onclick={tab_script}
                                >
                                    { format!("Kịch bản đầy đủ ({} từ)", format_vn_int(word_count)) }
                                </button>
                                <button
                                    type="button"
                                    role="tab"
                                    aria-selected={if *active_tab == ReviewTab::Qc { "true" } else { "false" }}
                                    class={if *active_tab == ReviewTab::Qc { "workspace-tab active" } else { "workspace-tab" }}
                                    onclick={tab_qc}
                                >
                                    { format!("Khung hình QC ({})", qc_frames.len()) }
                                </button>
                                <button
                                    type="button"
                                    role="tab"
                                    aria-selected={if *active_tab == ReviewTab::Feedback { "true" } else { "false" }}
                                    class={if *active_tab == ReviewTab::Feedback { "workspace-tab active" } else { "workspace-tab" }}
                                    onclick={tab_feedback}
                                >
                                    { format!("Góp ý & Quyết định ({feedback_count})") }
                                </button>
                                <button
                                    type="button"
                                    role="tab"
                                    aria-selected={if *active_tab == ReviewTab::Details { "true" } else { "false" }}
                                    class={if *active_tab == ReviewTab::Details { "workspace-tab active" } else { "workspace-tab" }}
                                    onclick={tab_details}
                                >
                                    { "Thông số & Nhật ký" }
                                </button>
                            </div>

                            { match *active_tab {
                                ReviewTab::Script => html! {
                                    <div class="stack">
                                        <div class="row wrap" style="justify-content: space-between">
                                            <div class="row wrap">
                                                <strong>{ &ep.title }</strong>
                                                <span class="muted">
                                                    { format!("· {scene_count} scene · {} từ", format_vn_int(word_count)) }
                                                </span>
                                            </div>
                                            { if !script_text.is_empty() {
                                                html! {
                                                    <button type="button" class="button" onclick={copy_script}>
                                                        { if *copied { "Đã chép kịch bản" } else { "Chép toàn bộ kịch bản" } }
                                                    </button>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                        </div>
                                        <div class="script-reader-box">
                                            <pre class="script-prose">
                                                { if script_text.is_empty() {
                                                    "Chưa có kịch bản trong studio.db cho tập này."
                                                } else {
                                                    &script_text
                                                }}
                                            </pre>
                                        </div>
                                    </div>
                                },
                                ReviewTab::Qc => {
                                    if !qc_frames.is_empty() {
                                        html! {
                                            <div class="qc-grid">
                                                { for qc_frames.iter().map(|src| {
                                                    let file_name = src.rsplit('/').next().unwrap_or("frame.png");
                                                    html! {
                                                        <a key={src.clone()} class="qc-card" href={src.clone()} target="_blank" rel="noreferrer">
                                                            <img src={src.clone()} alt={file_name.to_string()} loading="lazy" />
                                                            <span>{ file_name }</span>
                                                        </a>
                                                    }
                                                })}
                                            </div>
                                        }
                                    } else {
                                        html! {
                                            <EmptyState
                                                title="Chưa có ảnh QC"
                                                reason={Some("Thư mục qc_frames của tập này đang trống.".to_string())}
                                            />
                                        }
                                    }
                                }
                                ReviewTab::Feedback => html! {
                                    <div class="columns-2">
                                        <div class="stack">
                                            <Field label="Gửi góp ý cho Orchestrator">
                                                <textarea
                                                    value={(*note).clone()}
                                                    maxlength="4000"
                                                    oninput={on_note_input}
                                                    placeholder="Ví dụ: đoạn mở đầu tập này cần cắt gọn hơn, đẩy cao nhịp ở scene 15."
                                                />
                                            </Field>
                                            <div class="action-row">
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    onclick={submit_feedback}
                                                    disabled={*sending || note.trim().is_empty()}
                                                >
                                                    { if *sending { "Đang gửi…" } else { "Gửi góp ý" } }
                                                </button>
                                                { if !sent.is_empty() {
                                                    html! { <span class="notice">{ (*sent).clone() }</span> }
                                                } else {
                                                    html! {}
                                                }}
                                            </div>
                                            <DataTable<Review>
                                                caption="Lịch sử góp ý"
                                                rows={pl.reviews.clone()}
                                                row_key={Callback::from(|r: Review| r.id)}
                                                columns={review_columns}
                                                empty={html! {
                                                    <EmptyState
                                                        title="Chưa có góp ý"
                                                        reason={Some("Chưa có dòng nào trong bảng reviews.".to_string())}
                                                    />
                                                }}
                                            />
                                        </div>

                                        <div class="stack">
                                            <PanelHead
                                                eyebrow="Agent Decisions"
                                                title={html! { { format!("{} quyết định", pl.decisions.len()) } }}
                                                level={3}
                                            />
                                            { if !pl.decisions.is_empty() {
                                                html! {
                                                    <ul class="decision-list">
                                                        { for pl.decisions.iter().map(|d| html! {
                                                            <li key={d.id.clone()}>
                                                                <div class="row" style="justify-content: space-between">
                                                                    <strong>{ &d.decision_type }</strong>
                                                                    <StateBadge tone={if d.evidence_strength == "strong" { Tone::Ok } else { Tone::Idle }}>
                                                                        { d.evidence_strength.as_str() }
                                                                    </StateBadge>
                                                                </div>
                                                                <p>{ &d.rationale }</p>
                                                            </li>
                                                        })}
                                                    </ul>
                                                }
                                            } else {
                                                html! {
                                                    <EmptyState
                                                        title="Chưa có quyết định riêng"
                                                        reason={Some("Bảng agent_decisions chưa có dòng nào cho tập này.".to_string())}
                                                    />
                                                }
                                            }}
                                        </div>
                                    </div>
                                },
                                ReviewTab::Details => {
                                    let kv_items = vec![
                                        KvItem { label: "Episode ID".to_string(), value: html! { <code>{ &ep.id }</code> } },
                                        KvItem { label: "Trạng thái".to_string(), value: html! { <StatusBadge status={Some(ep.status.clone())} /> } },
                                        KvItem { label: "Số scene".to_string(), value: html! { { scene_count.to_string() } } },
                                        KvItem {
                                            label: "Đường dẫn output".to_string(),
                                            value: html! {
                                                <code>{ ep.output_path.as_deref().filter(|s| !s.is_empty()).unwrap_or("chưa có") }</code>
                                            },
                                        },
                                        KvItem {
                                            label: "Nguồn truyện".to_string(),
                                            value: html! {
                                                { ep.source_url.as_deref().filter(|s| !s.is_empty()).unwrap_or("không có nguồn") }
                                            },
                                        },
                                        KvItem { label: "Cập nhật".to_string(), value: html! { { stamp(ep.updated_at.as_deref()) } } },
                                    ];
                                    let evidence_lines = verdict
                                        .and_then(|v| v.evidence.as_deref())
                                        .unwrap_or(&[]);
                                    html! {
                                        <div class="stack">
                                            <KeyValue items={kv_items} />
                                            { if !evidence_lines.is_empty() {
                                                html! {
                                                    <div>
                                                        <p class="eyebrow">{ "Bằng chứng QC" }</p>
                                                        <ul class="evidence-list">
                                                            { for evidence_lines.iter().enumerate().map(|(idx, line)| {
                                                                let text = match line {
                                                                    Value::String(s) => s.clone(),
                                                                    other => serde_json::to_string(other).unwrap_or_default(),
                                                                };
                                                                html! { <li key={idx}>{ text }</li> }
                                                            })}
                                                        </ul>
                                                    </div>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                            <DataTable<ActivityEntry>
                                                caption="Nhật ký hoạt động gần nhất"
                                                rows={pl.activity.clone()}
                                                row_key={Callback::from(|a: ActivityEntry| a.id)}
                                                columns={activity_columns}
                                                empty={html! {
                                                    <EmptyState
                                                        title="Chưa có nhật ký"
                                                        reason={Some("Không có dòng activity cho tập này.".to_string())}
                                                    />
                                                }}
                                            />
                                        </div>
                                    }
                                }
                            }}
                        </Panel>
                    </>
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

    #[test]
    fn active_episode_prefers_url_param_over_first_episode() {
        let ids = vec!["first".to_string(), "wanted".to_string()];
        assert_eq!(resolve_active_episode_id("wanted", &ids, ""), "wanted");
        assert_eq!(resolve_active_episode_id("missing", &ids, ""), "first");
        assert_eq!(resolve_active_episode_id("", &ids, ""), "first");
        assert_eq!(resolve_active_episode_id("wanted", &ids, "picked"), "picked");
        assert_eq!(resolve_active_episode_id("wanted", &[], ""), "");
    }

    #[test]
    fn resume_button_only_for_resumable_statuses() {
        assert!(can_resume_status("audio_ready"));
        assert!(can_resume_status("assets_ready"));
        assert!(can_resume_status("failed"));
        assert!(!can_resume_status("review"));
        assert!(!can_resume_status("published"));
    }
}
