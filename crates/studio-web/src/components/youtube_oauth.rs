use std::cell::Cell;
use std::rc::Rc;

use gloo_timers::callback::Interval;
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;

use crate::api::{post_empty_json, request_json};
use crate::components::ui::data_table::{KeyValue, KvItem};
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::StateBadge;
use crate::format::{stamp, Tone};
use crate::types::YouTubeOAuthStatus;

#[derive(Properties, PartialEq)]
pub struct YouTubeOAuthProps {
    #[prop_or(false)]
    pub compact: bool,
    #[prop_or_default]
    pub on_reauthed: Callback<()>,
}

fn status_badge_view(status: Option<&YouTubeOAuthStatus>, busy_start: bool) -> (Tone, String) {
    if busy_start {
        return (Tone::Warn, "Đang mở xác thực Google...".to_string());
    }
    let Some(s) = status else {
        return (Tone::Idle, "Đang tải trạng thái OAuth".to_string());
    };
    if s.session_status == "pending" {
        return (Tone::Warn, "Đang chờ bạn cấp quyền trên trình duyệt...".to_string());
    }
    if !s.has_client_id || !s.has_client_secret {
        return (Tone::Warn, "Thiếu CLIENT_ID / CLIENT_SECRET trong .env".to_string());
    }
    if !s.has_refresh_token {
        return (Tone::Warn, "Chưa có Refresh Token".to_string());
    }
    match s.token_valid {
        Some(true) => {
            let label = match s.channel_title.as_deref().filter(|t| !t.is_empty()) {
                Some(title) => format!("Hợp lệ · {title}"),
                None => "Token YouTube hợp lệ".to_string(),
            };
            (Tone::Ok, label)
        }
        Some(false) => (Tone::Warn, "Token hết hạn (invalid_grant)".to_string()),
        None => (Tone::Idle, "Đã cấu hình · Chưa kiểm tra".to_string()),
    }
}

/// Reusable 1-click YouTube OAuth2 Re-Auth & live token verification control.
///
/// Full mode (`compact = false`) renders a dedicated card for `/settings`.
/// Compact mode (`compact = true`) renders a toolbar button for `/schedule`, `/review`, `/analytics`.
#[function_component(YouTubeOAuthControl)]
pub fn youtube_oauth_control(props: &YouTubeOAuthProps) -> Html {
    let status = use_state(|| None::<YouTubeOAuthStatus>);
    let busy_start = use_state(|| false);
    let busy_verify = use_state(|| false);
    let notice = use_state(String::new);
    let action_error = use_state(String::new);

    let poll_handle = use_mut_ref(|| None::<Interval>);
    let alive = use_mut_ref(|| Rc::new(Cell::new(true)));

    let stop_polling = {
        let poll_handle = poll_handle.clone();
        Rc::new(move || {
            let _ = poll_handle.borrow_mut().take();
        })
    };

    let start_polling = {
        let status = status.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let poll_handle = poll_handle.clone();
        let alive = alive.clone();
        let on_reauthed = props.on_reauthed.clone();
        Rc::new(move || {
            let _ = poll_handle.borrow_mut().take();
            let poll_slot = poll_handle.clone();
            let alive_ref = alive.borrow().clone();
            let status = status.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let on_reauthed = on_reauthed.clone();
            let interval = Interval::new(2_000, move || {
                if !alive_ref.get() {
                    return;
                }
                let alive_inner = alive_ref.clone();
                let status = status.clone();
                let notice = notice.clone();
                let action_error = action_error.clone();
                let poll_slot = poll_slot.clone();
                let on_reauthed = on_reauthed.clone();
                spawn_local(async move {
                    if !alive_inner.get() {
                        return;
                    }
                    if let Ok(next) = request_json::<YouTubeOAuthStatus>("youtube/oauth/status").await
                    {
                        let state = next.session_status.clone();
                        let err = next.error.clone();
                        let ch_label = next
                            .channel_title
                            .clone()
                            .filter(|t| !t.is_empty())
                            .or_else(|| next.channel_id.clone())
                            .unwrap_or_else(|| "YouTube".to_string());
                        status.set(Some(next));
                        if state == "completed" {
                            let _ = poll_slot.borrow_mut().take();
                            action_error.set(String::new());
                            notice.set(format!(
                                "Đã kết nối lại YouTube ({ch_label}) và lưu token mới vào .env."
                            ));
                            on_reauthed.emit(());
                        } else if state == "error" {
                            let _ = poll_slot.borrow_mut().take();
                            notice.set(String::new());
                            action_error.set(if err.is_empty() {
                                "Xác thực YouTube OAuth thất bại.".to_string()
                            } else {
                                err
                            });
                        }
                    }
                });
            });
            *poll_handle.borrow_mut() = Some(interval);
        })
    };

    // Initial load (and automatic live verify on full `/settings` panel if token exists).
    {
        let compact = props.compact;
        let status = status.clone();
        let busy_verify = busy_verify.clone();
        let alive = alive.clone();
        let poll_handle = poll_handle.clone();
        let start_polling = start_polling.clone();
        use_effect_with(compact, move |is_compact| {
            let guard = Rc::new(Cell::new(true));
            *alive.borrow_mut() = guard.clone();
            let auto_verify = !*is_compact;
            let status = status.clone();
            let busy_verify = busy_verify.clone();
            let start_polling = start_polling.clone();
            spawn_local(async move {
                if let Ok(initial) =
                    request_json::<YouTubeOAuthStatus>("youtube/oauth/status").await
                {
                    if !guard.get() {
                        return;
                    }
                    let should_poll = initial.session_status == "pending";
                    let should_verify =
                        auto_verify && initial.has_refresh_token && initial.token_valid.is_none() && !should_poll;
                    status.set(Some(initial));
                    if should_poll {
                        start_polling();
                    } else if should_verify {
                        busy_verify.set(true);
                        if let Ok(verified) =
                            post_empty_json::<YouTubeOAuthStatus>("youtube/oauth/verify").await
                        {
                            if guard.get() {
                                status.set(Some(verified));
                            }
                        }
                        if guard.get() {
                            busy_verify.set(false);
                        }
                    }
                }
            });
            let alive_cleanup = alive.clone();
            let poll_cleanup = poll_handle.clone();
            move || {
                alive_cleanup.borrow().set(false);
                let _ = poll_cleanup.borrow_mut().take();
            }
        });
    }

    let on_start = {
        let busy_start = busy_start.clone();
        let status = status.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let start_polling = start_polling.clone();
        let stop_polling = stop_polling.clone();
        let alive = alive.clone();
        Callback::from(move |_: MouseEvent| {
            busy_start.set(true);
            notice.set(String::new());
            action_error.set(String::new());
            stop_polling();
            let busy_start = busy_start.clone();
            let status = status.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let start_polling = start_polling.clone();
            let alive_ref = alive.borrow().clone();
            spawn_local(async move {
                match post_empty_json::<YouTubeOAuthStatus>("youtube/oauth/start").await {
                    Ok(started) => {
                        if !alive_ref.get() {
                            return;
                        }
                        let url_opt = started.auth_url.clone().filter(|u| !u.is_empty());
                        status.set(Some(started));
                        if let Some(url) = url_opt {
                            if let Some(window) = web_sys::window() {
                                let _ = window.open_with_url_and_target(&url, "_blank");
                            }
                            notice.set(
                                "Đã mở trang cấp quyền Google. Nếu trình duyệt chặn popup, bấm link bên dưới."
                                    .to_string(),
                            );
                            start_polling();
                        }
                    }
                    Err(msg) => {
                        if alive_ref.get() {
                            action_error.set(if msg.is_empty() {
                                "Không khởi tạo được phiên Re-auth YouTube OAuth.".to_string()
                            } else {
                                msg
                            });
                        }
                    }
                }
                if alive_ref.get() {
                    busy_start.set(false);
                }
            });
        })
    };

    let on_verify = {
        let busy_verify = busy_verify.clone();
        let status = status.clone();
        let notice = notice.clone();
        let action_error = action_error.clone();
        let alive = alive.clone();
        Callback::from(move |_: MouseEvent| {
            busy_verify.set(true);
            notice.set(String::new());
            action_error.set(String::new());
            let busy_verify = busy_verify.clone();
            let status = status.clone();
            let notice = notice.clone();
            let action_error = action_error.clone();
            let alive_ref = alive.borrow().clone();
            spawn_local(async move {
                match post_empty_json::<YouTubeOAuthStatus>("youtube/oauth/verify").await {
                    Ok(res) => {
                        if !alive_ref.get() {
                            return;
                        }
                        if res.token_valid == Some(true) {
                            let label = res
                                .channel_title
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("YouTube");
                            notice.set(format!("Token hợp lệ — đang kết nối kênh {label}."));
                        } else if !res.error.is_empty() {
                            action_error.set(res.error.clone());
                        }
                        status.set(Some(res));
                    }
                    Err(msg) => {
                        if alive_ref.get() {
                            action_error.set(if msg.is_empty() {
                                "Không kiểm tra được token YouTube.".to_string()
                            } else {
                                msg
                            });
                        }
                    }
                }
                if alive_ref.get() {
                    busy_verify.set(false);
                }
            });
        })
    };

    let current = status.as_ref();
    let is_pending = current.is_some_and(|s| s.session_status == "pending");
    let pending_url = current
        .filter(|s| s.session_status == "pending")
        .and_then(|s| s.auth_url.clone())
        .filter(|u| !u.is_empty());
    let (badge_tone, badge_text) = status_badge_view(current, *busy_start);
    let shown_error = if !action_error.is_empty() {
        (*action_error).clone()
    } else if let Some(s) = current.filter(|s| !s.error.is_empty()) {
        s.error.clone()
    } else {
        String::new()
    };

    if props.compact {
        return html! {
            <div class="row wrap" style="gap: 0.45rem; align-items: center;">
                <button
                    type="button"
                    class="button"
                    disabled={*busy_start || is_pending}
                    onclick={on_start}
                    title="Mở Google OAuth2 để cấp lại NIGHTMARE_YOUTUBE_REFRESH_TOKEN và tự lưu vào .env"
                >
                    { if *busy_start || is_pending {
                        "Đang chờ OAuth..."
                    } else {
                        "Re-auth YouTube"
                    }}
                </button>
                { if let Some(url) = pending_url {
                    html! {
                        <a class="button primary" href={url} target="_blank" rel="noreferrer">
                            { "Mở Google OAuth ↗" }
                        </a>
                    }
                } else {
                    html! {}
                }}
                { if !notice.is_empty() {
                    html! { <StateBadge tone={Tone::Ok}>{ (*notice).clone() }</StateBadge> }
                } else if !action_error.is_empty() {
                    html! { <StateBadge tone={Tone::Warn}>{ (*action_error).clone() }</StateBadge> }
                } else {
                    html! {}
                }}
            </div>
        };
    }

    let redirect_uri = current
        .map(|s| s.redirect_uri.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("http://localhost:8080/");
    let channel_id_label = current
        .and_then(|s| s.channel_id.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or("—");
    let channel_title_label = current
        .and_then(|s| s.channel_title.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or("—");

    html! {
        <Panel class_name="block" aria_label="Kết nối YouTube OAuth2">
            <PanelHead
                eyebrow="YouTube Data API v3 · Analytics"
                title={html! { "Kết nối YouTube OAuth2" }}
                level={3}
            />
            <div class="row wrap" style="justify-content: space-between; gap: 0.75rem; align-items: center; margin-bottom: 0.75rem;">
                <div class="row wrap" style="gap: 0.5rem; align-items: center;">
                    <StateBadge tone={badge_tone}>{ badge_text }</StateBadge>
                    { if let Some(ts) = current
                        .and_then(|s| s.last_verified_at.as_deref())
                        .filter(|s| !s.is_empty())
                    {
                        html! {
                            <span class="muted" style="font-size: 12px;">
                                { format!("Kiểm tra lúc: {}", stamp(Some(ts))) }
                            </span>
                        }
                    } else {
                        html! {}
                    }}
                </div>
                <div class="row wrap" style="gap: 0.5rem;">
                    <button
                        type="button"
                        class="button"
                        disabled={*busy_verify || *busy_start}
                        onclick={on_verify}
                    >
                        { if *busy_verify { "Đang kiểm tra..." } else { "Kiểm tra Token" } }
                    </button>
                    <button
                        type="button"
                        class="button primary"
                        disabled={*busy_start || is_pending}
                        onclick={on_start}
                    >
                        { if *busy_start {
                            "Đang khởi tạo..."
                        } else if is_pending {
                            "Đang chờ xác thực..."
                        } else {
                            "Re-auth YouTube OAuth"
                        }}
                    </button>
                </div>
            </div>

            { if let Some(url) = pending_url {
                html! {
                    <div class="row wrap" style="gap: 0.5rem; align-items: center; margin-bottom: 0.75rem;">
                        <a class="button primary" href={url} target="_blank" rel="noreferrer">
                            { "Mở trang đăng nhập Google ↗" }
                        </a>
                        <span class="muted" style="font-size: 12px;">
                            { "Phiên tự hết hạn sau 5 phút. Sau khi bấm Allow, token mới tự lưu vào .env." }
                        </span>
                    </div>
                }
            } else {
                html! {}
            }}

            { if !notice.is_empty() {
                html! { <p class="notice" style="margin: 0 0 0.75rem;">{ (*notice).clone() }</p> }
            } else {
                html! {}
            }}
            { if !shown_error.is_empty() {
                html! {
                    <p style="margin: 0 0 0.75rem; color: #f87171; font-size: 13px;">
                        { shown_error }
                    </p>
                }
            } else {
                html! {}
            }}

            <KeyValue
                items={vec![
                    KvItem {
                        label: "Kênh YouTube".to_string(),
                        value: html! { <strong>{ channel_title_label }</strong> },
                    },
                    KvItem {
                        label: "Channel ID".to_string(),
                        value: html! { <code>{ channel_id_label }</code> },
                    },
                    KvItem {
                        label: "Callback URI".to_string(),
                        value: html! { <code>{ redirect_uri }</code> },
                    },
                    KvItem {
                        label: "Thông tin trong .env".to_string(),
                        value: html! {
                            <span>
                                { format!(
                                    "CLIENT_ID={} · CLIENT_SECRET={} · REFRESH_TOKEN={}",
                                    if current.is_some_and(|s| s.has_client_id) { "✓" } else { "✗" },
                                    if current.is_some_and(|s| s.has_client_secret) { "✓" } else { "✗" },
                                    if current.is_some_and(|s| s.has_refresh_token) { "✓" } else { "✗" },
                                ) }
                            </span>
                        },
                    },
                ]}
            />
        </Panel>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_oauth_status_to_expected_badge_tone() {
        let missing = YouTubeOAuthStatus {
            has_client_id: false,
            has_client_secret: true,
            ..Default::default()
        };
        assert_eq!(status_badge_view(Some(&missing), false).0, Tone::Warn);

        let expired = YouTubeOAuthStatus {
            has_client_id: true,
            has_client_secret: true,
            has_refresh_token: true,
            token_valid: Some(false),
            ..Default::default()
        };
        let (tone, label) = status_badge_view(Some(&expired), false);
        assert_eq!(tone, Tone::Warn);
        assert!(label.contains("invalid_grant"));

        let valid = YouTubeOAuthStatus {
            has_client_id: true,
            has_client_secret: true,
            has_refresh_token: true,
            token_valid: Some(true),
            channel_title: Some("Mr. Kane's Horror Stories".to_string()),
            ..Default::default()
        };
        let (tone_ok, label_ok) = status_badge_view(Some(&valid), false);
        assert_eq!(tone_ok, Tone::Ok);
        assert!(label_ok.contains("Mr. Kane's Horror Stories"));
    }
}
