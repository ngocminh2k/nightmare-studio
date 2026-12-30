use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;

use crate::api::{post_empty_json, post_json, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::data_table::{Align, Column, DataTable};
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge};
use crate::components::youtube_oauth::YouTubeOAuthControl;
use crate::format::{format_compact_number, stamp, Tone};
use crate::routes::Route;
use crate::types::{AnalyticsCheckpoint, AnalyticsPayload};

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct WatchdogRunResponse {
    checked_count: u64,
    error_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct BenchmarksRefreshResponse {
    channels: Vec<Value>,
}

#[derive(Serialize)]
struct AddLearningBody {
    category: String,
    lesson: String,
}

fn metric_views_display(metrics: &HashMap<String, Value>) -> String {
    match metrics.get("views") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => "—".to_string(),
    }
}

fn format_checkpoint_ctr_avp(metrics: &HashMap<String, Value>) -> String {
    let ctr = match metrics.get("ctr_pct") {
        Some(Value::Number(n)) => format!("{n}%"),
        Some(Value::String(s)) if !s.is_empty() => format!("{s}%"),
        _ => "—".to_string(),
    };
    let avp = metrics
        .get("avg_view_pct")
        .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse::<f64>().ok()))
        .filter(|n| n.is_finite())
        .map(|n| format!("{n:.1}%"))
        .unwrap_or_else(|| "—".to_string());
    format!("{ctr} / {avp}")
}

fn build_watchdog_body(
    single: bool,
    episode_id: &str,
    checkpoint_hours: &str,
    impressions: &str,
    ctr_pct: &str,
) -> Value {
    if !single {
        return json!({ "include_scheduled": true });
    }
    let mut map = serde_json::Map::new();
    if !episode_id.is_empty() {
        map.insert("episode_id".to_string(), json!(episode_id));
    }
    let hours = checkpoint_hours.parse::<u32>().unwrap_or(12);
    map.insert("checkpoint_hours".to_string(), json!(hours));
    if let Ok(imp) = impressions.trim().parse::<u64>() {
        map.insert("impressions".to_string(), json!(imp));
    }
    if let Ok(ctr) = ctr_pct.trim().parse::<f64>() {
        if ctr.is_finite() {
            map.insert("ctr_pct".to_string(), json!(ctr));
        }
    }
    Value::Object(map)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn checkpoint_columns() -> Vec<Column<AnalyticsCheckpoint>> {
    vec![
        Column {
            key: "checkpoint_hours",
            label: "Mốc",
            align: Align::Start,
            render: Callback::from(
                |r: AnalyticsCheckpoint| html! { { format!("{}h", r.checkpoint_hours) } },
            ),
        },
        Column {
            key: "video_id",
            label: "Video ID",
            align: Align::Start,
            render: Callback::from(|r: AnalyticsCheckpoint| html! { { r.video_id } }),
        },
        Column {
            key: "views",
            label: "Views",
            align: Align::Start,
            render: Callback::from(
                |r: AnalyticsCheckpoint| html! { { metric_views_display(&r.metrics) } },
            ),
        },
        Column {
            key: "ctr_pct",
            label: "CTR / AVP",
            align: Align::Start,
            render: Callback::from(
                |r: AnalyticsCheckpoint| html! { { format_checkpoint_ctr_avp(&r.metrics) } },
            ),
        },
        Column {
            key: "health",
            label: "Chẩn đoán",
            align: Align::Start,
            render: Callback::from(|r: AnalyticsCheckpoint| {
                let text = r
                    .diagnosis
                    .recommended_action
                    .as_deref()
                    .or(r.diagnosis.health.as_deref())
                    .unwrap_or("—");
                html! { { text } }
            }),
        },
        Column {
            key: "captured_at",
            label: "Ghi lúc",
            align: Align::Start,
            render: Callback::from(
                |r: AnalyticsCheckpoint| html! { { stamp(Some(r.captured_at.as_str())) } },
            ),
        },
    ]
}

/// Analytics (`/analytics`): live YouTube Watchdog 12h/24h/48h, D-127 Retention loop, Live Benchmarks & Learnings.
#[function_component(AnalyticsView)]
pub fn analytics_view() -> Html {
    let analytics = use_resource::<AnalyticsPayload>(Some("analytics".to_string()), Some(60_000));
    let watchdog_busy = use_state(|| false);
    let bench_busy = use_state(|| false);
    let learning_busy = use_state(|| false);
    let notice = use_state(String::new);
    let action_error = use_state(String::new);

    let ctr_ep_id = use_state(String::new);
    let ctr_hours = use_state(|| "12".to_string());
    let ctr_impressions = use_state(String::new);
    let ctr_pct = use_state(String::new);

    let learning_category = use_state(|| "packaging".to_string());
    let learning_text = use_state(String::new);

    let data = analytics.data.as_ref();
    let published = data
        .and_then(|d| d.published_videos.as_deref())
        .unwrap_or(&[]);
    let checkpoints = data.and_then(|d| d.checkpoints.as_deref()).unwrap_or(&[]);
    let learnings = data.and_then(|d| d.learnings.as_deref()).unwrap_or(&[]);
    let benchmarks = data.and_then(|d| d.benchmarks.as_deref()).unwrap_or(&[]);
    let retention_fb = data
        .and_then(|d| d.retention.as_ref())
        .and_then(|r| r.feedback.as_ref());
    let watchdog = data.and_then(|d| d.watchdog.as_ref());

    let selected_ctr_ep = if !ctr_ep_id.is_empty() {
        (*ctr_ep_id).clone()
    } else {
        published
            .first()
            .map(|v| v.episode_id.clone())
            .unwrap_or_default()
    };

    let run_watchdog = {
        let watchdog_busy = watchdog_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let ctr_impressions = ctr_impressions.clone();
        let ctr_pct = ctr_pct.clone();
        let ctr_hours = ctr_hours.clone();
        let selected_ctr_ep = selected_ctr_ep.clone();
        let refresh = analytics.refresh.clone();
        Callback::from(move |single: bool| {
            watchdog_busy.set(true);
            action_error.set(String::new());
            notice.set(String::new());
            let body = build_watchdog_body(
                single,
                &selected_ctr_ep,
                &ctr_hours,
                &ctr_impressions,
                &ctr_pct,
            );
            let watchdog_busy = watchdog_busy.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let ctr_impressions = ctr_impressions.clone();
            let ctr_pct = ctr_pct.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_json::<_, WatchdogRunResponse>("analytics/watchdog/run", &body).await {
                    Ok(res) => {
                        notice.set(format!(
                            "Watchdog đã quét {} video ({} lỗi) và cập nhật bảng checkpoint + bài học.",
                            res.checked_count, res.error_count
                        ));
                        if single {
                            ctr_impressions.set(String::new());
                            ctr_pct.set(String::new());
                        }
                        refresh.emit(());
                    }
                    Err(msg) => {
                        action_error.set(if msg.is_empty() {
                            "Không chạy được Channel Manager Watchdog".to_string()
                        } else {
                            msg
                        });
                    }
                }
                watchdog_busy.set(false);
            });
        })
    };

    let on_run_full_watchdog = {
        let run_watchdog = run_watchdog.clone();
        Callback::from(move |_: MouseEvent| run_watchdog.emit(false))
    };
    let on_run_ctr_watchdog = {
        let run_watchdog = run_watchdog.clone();
        Callback::from(move |_: MouseEvent| run_watchdog.emit(true))
    };

    let on_refresh_benchmarks = {
        let bench_busy = bench_busy.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = analytics.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            bench_busy.set(true);
            action_error.set(String::new());
            notice.set(String::new());
            let bench_busy = bench_busy.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_empty_json::<BenchmarksRefreshResponse>("analytics/benchmarks/refresh")
                    .await
                {
                    Ok(res) => {
                        notice.set(format!(
                            "Đã cập nhật số liệu thật từ YouTube cho {} kênh đối thủ chuẩn ngách.",
                            res.channels.len()
                        ));
                        refresh.emit(());
                    }
                    Err(msg) => {
                        action_error.set(if msg.is_empty() {
                            "Không quét được số liệu đối thủ".to_string()
                        } else {
                            msg
                        });
                    }
                }
                bench_busy.set(false);
            });
        })
    };

    let on_add_learning = {
        let learning_busy = learning_busy.clone();
        let learning_category = learning_category.clone();
        let learning_text = learning_text.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let refresh = analytics.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            let trimmed = learning_text.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            learning_busy.set(true);
            action_error.set(String::new());
            notice.set(String::new());
            let category = (*learning_category).clone();
            let learning_busy = learning_busy.clone();
            let learning_text = learning_text.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = AddLearningBody {
                    category,
                    lesson: trimmed,
                };
                match post_json::<_, Value>("analytics/learnings", &body).await {
                    Ok(_) => {
                        learning_text.set(String::new());
                        notice.set(
                            "Đã lưu bài học vào bộ nhớ kênh — tập Mode C tiếp theo sẽ tự áp dụng."
                                .to_string(),
                        );
                        refresh.emit(());
                    }
                    Err(msg) => {
                        action_error.set(if msg.is_empty() {
                            "Không lưu được bài học".to_string()
                        } else {
                            msg
                        });
                    }
                }
                learning_busy.set(false);
            });
        })
    };

    let on_ctr_ep_change = {
        let ctr_ep_id = ctr_ep_id.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                ctr_ep_id.set(sel.value());
            }
        })
    };
    let on_ctr_hours_change = {
        let ctr_hours = ctr_hours.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                ctr_hours.set(sel.value());
            }
        })
    };
    let on_impressions_input = {
        let ctr_impressions = ctr_impressions.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                ctr_impressions.set(inp.value());
            }
        })
    };
    let on_ctr_pct_input = {
        let ctr_pct = ctr_pct.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                ctr_pct.set(inp.value());
            }
        })
    };
    let on_learning_cat_change = {
        let learning_category = learning_category.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                learning_category.set(sel.value());
            }
        })
    };
    let on_learning_input = {
        let learning_text = learning_text.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                learning_text.set(inp.value());
            }
        })
    };

    let combined_error = if !analytics.error.is_empty() {
        analytics.error.clone()
    } else {
        (*action_error).clone()
    };

    let yt_configured = data.and_then(|d| d.youtube.configured).unwrap_or(false);
    let watchdog_auto = watchdog.and_then(|w| w.auto_enabled).unwrap_or(false);
    let watchdog_interval = watchdog.and_then(|w| w.interval_minutes).unwrap_or(60);
    let loop_wired = data.and_then(|d| d.strategy_loop_wired).unwrap_or(false);

    html! {
        <>
            <ErrorNote message={combined_error} />
            { if !notice.is_empty() {
                html! {
                    <Panel class_name="block" aria_label="Thông báo">
                        <div class="row wrap" style="gap: 0.5rem; align-items: center;">
                            <StateBadge tone={Tone::Ok}>{ "Đã cập nhật" }</StateBadge>
                            <span>{ (*notice).clone() }</span>
                        </div>
                    </Panel>
                }
            } else {
                html! {}
            }}

            <Panel class_name="block" aria_label="YouTube OAuth & Releases">
                <PanelHead
                    eyebrow="Mr. Kane's Horror Stories"
                    title={html! { format!("Video trên YouTube ({})", published.len()) }}
                    level={2}
                />
                <div class="row wrap" style="gap: 0.65rem; margin-bottom: 0.85rem; justify-content: space-between; align-items: center;">
                    <div class="row wrap" style="gap: 0.55rem; align-items: center;">
                        <StateBadge tone={if yt_configured { Tone::Ok } else { Tone::Warn }}>
                            { if yt_configured { "YouTube OAuth + Analytics: ĐÃ KẾT NỐI" } else { "Chưa cấu hình OAuth" } }
                        </StateBadge>
                        <StateBadge tone={if watchdog_auto { Tone::Ok } else { Tone::Idle }}>
                            { if watchdog_auto {
                                format!("Auto Watchdog: BẬT ({watchdog_interval}p/lần)")
                            } else {
                                "Watchdog: Sẵn sàng quét".to_string()
                            }}
                        </StateBadge>
                        <StateBadge tone={if loop_wired { Tone::Ok } else { Tone::Warn }}>
                            { if loop_wired { "D-127 Loop: Đã nối vào kịch bản Mode C" } else { "D-127 chưa nối" } }
                        </StateBadge>
                        <span class="muted">
                            { format!("{} checkpoint · {} bài học", checkpoints.len(), learnings.len()) }
                            { watchdog
                                .and_then(|w| w.last_scan_at.as_deref())
                                .filter(|s| !s.is_empty())
                                .map(|s| format!(" · Quét gần nhất: {}", stamp(Some(s))))
                                .unwrap_or_default() }
                        </span>
                    </div>
                    <div class="row wrap" style="gap: 0.5rem;">
                        <YouTubeOAuthControl compact={true} on_reauthed={analytics.refresh.clone()} />
                        <button
                            type="button"
                            class="button primary"
                            disabled={*watchdog_busy}
                            onclick={on_run_full_watchdog}
                        >
                            { if *watchdog_busy { "Đang quét YouTube..." } else { "Quét Watchdog 12h/24h/48h ngay" } }
                        </button>
                        <button
                            type="button"
                            class="button"
                            disabled={*bench_busy}
                            onclick={on_refresh_benchmarks}
                        >
                            { if *bench_busy { "Đang quét đối thủ..." } else { "Quét số liệu 4 đối thủ" } }
                        </button>
                    </div>
                </div>

                { if !published.is_empty() {
                    html! {
                        <div style="display: grid; grid-template-columns: repeat(auto-fill, minmax(340px, 1fr)); gap: 1rem;">
                            { for published.iter().map(|v| {
                                let title = v.title.as_deref().unwrap_or(&v.episode_title);
                                html! {
                                    <div
                                        key={v.episode_id.clone()}
                                        style="border: 1px solid var(--line, rgba(255,255,255,0.12)); border-radius: 10px; padding: 0.75rem; display: flex; gap: 0.75rem; align-items: center;"
                                    >
                                        { if let Some(url) = v.thumbnail_url.as_deref().filter(|s| !s.is_empty()) {
                                            html! {
                                                <img
                                                    src={url.to_string()}
                                                    alt={title.to_string()}
                                                    style="width: 136px; aspect-ratio: 16/9; object-fit: cover; border-radius: 6px;"
                                                />
                                            }
                                        } else {
                                            html! {}
                                        }}
                                        <div style="flex: 1; min-width: 0;">
                                            <strong style="display: block; margin-bottom: 0.3rem;">{ title }</strong>
                                            <div class="row wrap" style="gap: 0.45rem;">
                                                <AppLink route={Route::Review} episode={Some(v.episode_id.clone())} class="button">
                                                    { "Hậu kiểm" }
                                                </AppLink>
                                                { if let Some(url) = v.watch_url.as_deref().filter(|s| !s.is_empty()) {
                                                    html! {
                                                        <a class="button primary" href={url.to_string()} target="_blank" rel="noreferrer">
                                                            { "YouTube ↗" }
                                                        </a>
                                                    }
                                                } else {
                                                    html! {}
                                                }}
                                                { if let Some(url) = v.studio_url.as_deref().filter(|s| !s.is_empty()) {
                                                    html! {
                                                        <a class="button" href={url.to_string()} target="_blank" rel="noreferrer">
                                                            { "Studio ↗" }
                                                        </a>
                                                    }
                                                } else {
                                                    html! {}
                                                }}
                                            </div>
                                        </div>
                                    </div>
                                }
                            })}
                        </div>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Chưa có video nào đẩy lên YouTube"
                            reason={Some("Chưa có file youtube_publication.json.".to_string())}
                        />
                    }
                }}
            </Panel>

            <div class="columns-2">
                <Panel class_name="block" aria_label="Checkpoints 12h/24h/48h">
                    <PanelHead
                        eyebrow="Channel Manager Watchdog"
                        title={html! { format!("Mốc 12h / 24h / 48h ({})", checkpoints.len()) }}
                        level={3}
                    />
                    { if !checkpoints.is_empty() {
                        html! {
                            <DataTable<AnalyticsCheckpoint>
                                caption="Checkpoint hậu kiểm"
                                rows={checkpoints.to_vec()}
                                row_key={Callback::from(|row: AnalyticsCheckpoint| row.id)}
                                columns={checkpoint_columns()}
                                empty={html! {
                                    <EmptyState
                                        title="Chưa có checkpoint"
                                        reason={Some("Bấm 'Quét Watchdog 12h/24h/48h ngay' ở trên.".to_string())}
                                    />
                                }}
                            />
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Chưa có bản ghi Watchdog"
                                reason={Some("Bấm 'Quét Watchdog 12h/24h/48h ngay' ở trên để kéo views/retention trực tiếp từ YouTube.".to_string())}
                            />
                        }
                    }}

                    { if !published.is_empty() {
                        html! {
                            <div style="margin-top: 0.85rem; padding-top: 0.75rem; border-top: 1px solid rgba(255,255,255,0.1);">
                                <div class="muted" style="font-size: 0.82rem; margin-bottom: 0.45rem;">
                                    { "Nhập nhanh Impressions / CTR% từ YouTube Studio để Watchdog quyết định có đổi Thumbnail B hay không:" }
                                </div>
                                <div class="row wrap" style="gap: 0.45rem; align-items: center;">
                                    <select
                                        value={selected_ctr_ep.clone()}
                                        onchange={on_ctr_ep_change}
                                        style="max-width: 210px;"
                                    >
                                        { for published.iter().map(|v| {
                                            let label = truncate_chars(v.title.as_deref().unwrap_or(&v.episode_title), 36);
                                            html! {
                                                <option
                                                    key={v.episode_id.clone()}
                                                    value={v.episode_id.clone()}
                                                    selected={v.episode_id == selected_ctr_ep}
                                                >
                                                    { label }
                                                </option>
                                            }
                                        })}
                                    </select>
                                    <select
                                        value={(*ctr_hours).clone()}
                                        onchange={on_ctr_hours_change}
                                        style="width: 74px;"
                                    >
                                        <option value="12" selected={*ctr_hours == "12"}>{ "12h" }</option>
                                        <option value="24" selected={*ctr_hours == "24"}>{ "24h" }</option>
                                        <option value="48" selected={*ctr_hours == "48"}>{ "48h" }</option>
                                    </select>
                                    <input
                                        type="number"
                                        placeholder="Impressions"
                                        value={(*ctr_impressions).clone()}
                                        oninput={on_impressions_input}
                                        style="width: 110px;"
                                    />
                                    <input
                                        type="number"
                                        step="0.1"
                                        placeholder="CTR %"
                                        value={(*ctr_pct).clone()}
                                        oninput={on_ctr_pct_input}
                                        style="width: 86px;"
                                    />
                                    <button
                                        type="button"
                                        class="button"
                                        disabled={*watchdog_busy}
                                        onclick={on_run_ctr_watchdog}
                                    >
                                        { "Chẩn đoán CTR" }
                                    </button>
                                </div>
                            </div>
                        }
                    } else {
                        html! {}
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Retention Feedback">
                    <PanelHead
                        eyebrow="Retention -> Strategy (D-127)"
                        title={html! { "Chỉ thị sửa kịch bản tự động" }}
                        level={3}
                    />
                    <div class="row wrap" style="gap: 0.5rem; margin-bottom: 0.6rem;">
                        <StateBadge tone={Tone::Ok}>{ "Tự bơm vào write_script Mode C" }</StateBadge>
                        { if let Some(hook) = retention_fb.and_then(|fb| fb.hook_30s_retention).filter(|h| h.is_finite()) {
                            html! {
                                <StateBadge tone={if hook >= 0.65 { Tone::Ok } else { Tone::Warn }}>
                                    { format!("Hook 30s: {:.1}%", hook * 100.0) }
                                </StateBadge>
                            }
                        } else {
                            html! {}
                        }}
                    </div>
                    { if let Some(dirs) = retention_fb
                        .and_then(|fb| fb.content_directives.as_deref())
                        .filter(|d| !d.is_empty())
                    {
                        html! {
                            <ul class="decision-list">
                                { for dirs.iter().enumerate().map(|(i, dir)| html! {
                                    <li key={i}>
                                        <div class="row">
                                            <strong>{ &dir.target_role }</strong>
                                            <StateBadge tone={if dir.priority == "high" { Tone::Warn } else { Tone::Ok }}>
                                                { dir.priority.as_str() }
                                            </StateBadge>
                                        </div>
                                        <p>{ &dir.instruction }</p>
                                    </li>
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Đang chờ đường cong Retention đầu tiên"
                                reason={Some(
                                    data.and_then(|d| d.retention.as_ref())
                                        .and_then(|r| r.detail.clone())
                                        .unwrap_or_else(|| "Khi YouTube Analytics trả audienceWatchRatio (sau ~24h Public), các chỉ thị sửa kịch bản sẽ tự lưu ở đây và bơm vào tập tiếp theo.".to_string())
                                )}
                            />
                        }
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Đối thủ benchmark">
                    <PanelHead
                        eyebrow="Benchmark Channels"
                        title={html! { format!("Đối thủ chuẩn ngách ({})", benchmarks.len()) }}
                        level={3}
                    />
                    { if let Some(ts) = data.and_then(|d| d.benchmarks_generated_at.as_deref()).filter(|s| !s.is_empty()) {
                        html! {
                            <div class="muted" style="font-size: 0.8rem; margin-bottom: 0.55rem;">
                                { format!("Cập nhật YouTube thật lúc: {}", stamp(Some(ts))) }
                            </div>
                        }
                    } else {
                        html! {}
                    }}
                    <ul class="queue-list">
                        { for benchmarks.iter().map(|b| {
                            let channel_url = b
                                .channel_url
                                .clone()
                                .unwrap_or_else(|| format!("https://www.youtube.com/{}", b.handle));
                            let heading = match b.title.as_deref() {
                                Some(t) if !t.is_empty() && t != b.handle => format!("{t} ({})", b.handle),
                                _ => b.handle.clone(),
                            };
                            html! {
                                <li key={b.handle.clone()} style="flex-direction: column; align-items: stretch; gap: 0.35rem;">
                                    <div class="row wrap" style="justify-content: space-between; gap: 0.4rem;">
                                        <div>
                                            <a href={channel_url} target="_blank" rel="noreferrer">
                                                <strong>{ format!("{heading} ↗") }</strong>
                                            </a>
                                            <div class="muted" style="font-size: 0.82rem;">{ &b.focus }</div>
                                        </div>
                                        { if b.subscribers.unwrap_or(0) > 0 {
                                            html! {
                                                <div class="row wrap" style="gap: 0.35rem;">
                                                    <StateBadge tone={Tone::Ok}>
                                                        { format!("{} subs", format_compact_number(b.subscribers)) }
                                                    </StateBadge>
                                                    <StateBadge tone={Tone::Idle}>
                                                        { format!("{} views", format_compact_number(b.total_views)) }
                                                    </StateBadge>
                                                </div>
                                            }
                                        } else {
                                            html! {}
                                        }}
                                    </div>
                                    { if let Some(top) = b.top_videos.as_deref().filter(|v| !v.is_empty()) {
                                        html! {
                                            <div style="display: grid; gap: 0.25rem; padding-left: 0.5rem; border-left: 2px solid rgba(255,255,255,0.12);">
                                                { for top.iter().take(2).map(|tv| {
                                                    let watch = tv
                                                        .watch_url
                                                        .clone()
                                                        .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={}", tv.video_id));
                                                    html! {
                                                        <div key={tv.video_id.clone()} class="row wrap" style="justify-content: space-between; font-size: 0.82rem; gap: 0.4rem;">
                                                            <a href={watch} target="_blank" rel="noreferrer">
                                                                { &tv.title }
                                                            </a>
                                                            <span class="muted">
                                                                { format!("{} views", format_compact_number(Some(tv.views))) }
                                                            </span>
                                                        </div>
                                                    }
                                                })}
                                            </div>
                                        }
                                    } else {
                                        html! {}
                                    }}
                                </li>
                            }
                        })}
                    </ul>
                </Panel>

                <Panel class_name="block" aria_label="Bài học kênh">
                    <PanelHead
                        eyebrow="Channel Learnings"
                        title={html! { format!("Bộ nhớ bài học ({})", learnings.len()) }}
                        level={3}
                    />
                    <div class="row wrap" style="gap: 0.45rem; margin-bottom: 0.75rem;">
                        <select
                            value={(*learning_category).clone()}
                            onchange={on_learning_cat_change}
                            style="width: 120px;"
                        >
                            <option value="packaging" selected={*learning_category == "packaging"}>{ "packaging" }</option>
                            <option value="hook" selected={*learning_category == "hook"}>{ "hook" }</option>
                            <option value="pacing" selected={*learning_category == "pacing"}>{ "pacing" }</option>
                            <option value="thumbnail" selected={*learning_category == "thumbnail"}>{ "thumbnail" }</option>
                            <option value="seo" selected={*learning_category == "seo"}>{ "seo" }</option>
                        </select>
                        <input
                            type="text"
                            placeholder="Thêm bài học cho tập tiếp theo (tự tiêm vào prompt Mode C)..."
                            value={(*learning_text).clone()}
                            oninput={on_learning_input}
                            style="flex: 1 1 200px;"
                        />
                        <button
                            type="button"
                            class="button"
                            disabled={*learning_busy || learning_text.trim().is_empty()}
                            onclick={on_add_learning}
                        >
                            { if *learning_busy { "Đang lưu..." } else { "Lưu bài học" } }
                        </button>
                    </div>
                    { if !learnings.is_empty() {
                        html! {
                            <ul class="queue-list">
                                { for learnings.iter().map(|l| html! {
                                    <li key={l.id.clone()} style="flex-direction: column; align-items: flex-start; gap: 0.2rem;">
                                        <div class="row" style="gap: 0.45rem;">
                                            <StateBadge tone={Tone::Idle}>{ l.category.as_str() }</StateBadge>
                                            <span class="muted" style="font-size: 0.8rem;">
                                                { stamp(Some(l.created_at.as_str())) }
                                            </span>
                                        </div>
                                        <span>{ &l.lesson }</span>
                                    </li>
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Bộ nhớ đang sẵn sàng"
                                reason={Some("Chạy Watchdog hoặc thêm bài học trực tiếp ở trên — mọi bài học sẽ tự được tiêm vào prompt kịch bản tập sau.".to_string())}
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
    fn formats_views_and_ctr_avp_safely() {
        let mut metrics = HashMap::new();
        assert_eq!(metric_views_display(&metrics), "—");
        assert_eq!(format_checkpoint_ctr_avp(&metrics), "— / —");

        metrics.insert("views".to_string(), json!(1520));
        metrics.insert("ctr_pct".to_string(), json!(6.4));
        metrics.insert("avg_view_pct".to_string(), json!(47.26));
        assert_eq!(metric_views_display(&metrics), "1520");
        assert_eq!(format_checkpoint_ctr_avp(&metrics), "6.4% / 47.3%");
    }

    #[test]
    fn builds_watchdog_request_payload() {
        assert_eq!(
            build_watchdog_body(false, "ep1", "24", "100", "5.5"),
            json!({"include_scheduled": true})
        );
        assert_eq!(
            build_watchdog_body(true, "ep1", "24", "1200", "4.8"),
            json!({"episode_id": "ep1", "checkpoint_hours": 24, "impressions": 1200, "ctr_pct": 4.8})
        );
        assert_eq!(
            build_watchdog_body(true, "ep1", "48", "", "bad"),
            json!({"episode_id": "ep1", "checkpoint_hours": 48})
        );
    }

    #[test]
    fn truncates_unicode_safely() {
        assert_eq!(truncate_chars("Căn hầm cũ bên kia sông", 7), "Căn hầm");
    }
}
