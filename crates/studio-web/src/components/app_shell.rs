use gloo_events::{EventListener, EventListenerOptions};
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlInputElement, KeyboardEvent, MouseEvent};
use yew::prelude::*;
use yew_router::prelude::*;

use crate::api::use_resource;
use crate::components::ui::noir::status_label;
use crate::routes::{Route, NAV_ROUTES};
use crate::types::{ControlPayload, EpisodeBrief, Providers};

const PALETTE_EPISODE_LIMIT: usize = 6;

#[derive(Clone, PartialEq, Debug)]
pub(crate) struct PaletteItem {
    pub label: String,
    pub hint: String,
    pub route: Route,
}

/// Static screen list (NAV_ROUTES) followed by the most recent episodes (capped).
pub(crate) fn palette_items(episodes: &[EpisodeBrief]) -> Vec<PaletteItem> {
    let mut items: Vec<PaletteItem> = NAV_ROUTES
        .iter()
        .map(|m| PaletteItem {
            label: m.label.to_string(),
            hint: m.hint.to_string(),
            route: m.route.clone(),
        })
        .collect();
    for ep in episodes.iter().take(PALETTE_EPISODE_LIMIT) {
        let short: String = ep.id.chars().take(8).collect();
        items.push(PaletteItem {
            label: ep.title.clone(),
            hint: format!("{} · {}", short, status_label(&ep.status)),
            route: Route::EpisodeDetail { id: ep.id.clone() },
        });
    }
    items
}

/// Case-insensitive substring match over label + hint; empty query keeps everything.
pub(crate) fn filter_palette(query: &str, items: &[PaletteItem]) -> Vec<PaletteItem> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return items.to_vec();
    }
    items
        .iter()
        .filter(|it| {
            it.label.to_lowercase().contains(&q) || it.hint.to_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

fn palette_typing_target() -> bool {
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

#[derive(Properties, PartialEq)]
struct PaletteOverlayProps {
    open: bool,
    on_close: Callback<()>,
}

#[function_component(PaletteOverlay)]
fn palette_overlay(props: &PaletteOverlayProps) -> Html {
    let query = use_state(String::new);
    let input_ref = use_node_ref();
    let navigator = use_navigator();
    let control = use_resource::<ControlPayload>(
        props.open.then(|| "control".to_string()),
        None,
    );

    {
        let query = query.clone();
        let input_ref = input_ref.clone();
        use_effect_with(props.open, move |open| {
            if *open {
                query.set(String::new());
                if let Some(input) = input_ref.cast::<HtmlInputElement>() {
                    let _ = input.focus();
                }
            }
            || ()
        });
    }

    if !props.open {
        return html! {};
    }

    let episodes: Vec<EpisodeBrief> = control
        .data
        .as_ref()
        .map(|c| c.episodes.clone())
        .unwrap_or_default();
    let all = palette_items(&episodes);
    let matches = filter_palette(&query, &all);

    let oninput = {
        let query = query.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
                query.set(input.value());
            }
        })
    };
    let first = matches.first().cloned();
    let onkeydown = {
        let on_close = props.on_close.clone();
        let navigator = navigator.clone();
        Callback::from(move |e: KeyboardEvent| {
            if e.key() == "Escape" {
                e.prevent_default();
                on_close.emit(());
            } else if e.key() == "Enter" {
                e.prevent_default();
                if let Some(item) = &first {
                    if let Some(nav) = &navigator {
                        nav.push(&item.route);
                    }
                    on_close.emit(());
                }
            }
        })
    };
    let backdrop_click = {
        let on_close = props.on_close.clone();
        Callback::from(move |_: MouseEvent| on_close.emit(()))
    };

    html! {
        <div class="ns-palette-backdrop" onclick={backdrop_click}>
            <div
                class="ns-palette"
                role="dialog"
                aria-modal="true"
                aria-label="Chuyển nhanh"
                onclick={Callback::from(|e: MouseEvent| e.stop_propagation())}
            >
                <input
                    ref={input_ref}
                    class="ns-palette-input"
                    type="text"
                    placeholder="Chuyển tới màn hình hoặc tập…"
                    aria-label="Tìm màn hình hoặc tập"
                    value={(*query).clone()}
                    oninput={oninput}
                    onkeydown={onkeydown}
                />
                <ul class="ns-palette-list" role="listbox" aria-label="Kết quả">
                    { for matches.iter().map(|item| {
                        let nav = navigator.clone();
                        let on_close = props.on_close.clone();
                        let route = item.route.clone();
                        let click = Callback::from(move |_: MouseEvent| {
                            if let Some(nav) = &nav {
                                nav.push(&route);
                            }
                            on_close.emit(());
                        });
                        html! {
                            <li key={format!("{:?}", item.route)} role="option">
                                <button type="button" class="ns-palette-item" onclick={click}>
                                    <span>{ &item.label }</span>
                                    <small>{ &item.hint }</small>
                                </button>
                            </li>
                        }
                    })}
                    { if matches.is_empty() {
                        html! { <li class="ns-palette-empty" role="option" aria-disabled="true">{ "Không có kết quả" }</li> }
                    } else {
                        html! {}
                    }}
                </ul>
                <p class="ns-palette-foot">{ "Enter mở · Esc đóng" }</p>
            </div>
        </div>
    }
}

#[derive(Properties, PartialEq)]
pub struct AppShellProps {
    #[prop_or_default]
    pub children: Children,
}

fn active_nav(route: &Route) -> Option<Route> {
    match route {
        Route::Overview => Some(Route::Overview),
        Route::Episodes | Route::EpisodeDetail { .. } => Some(Route::Episodes),
        Route::Schedule => Some(Route::Schedule),
        Route::Channel => Some(Route::Channel),
        Route::Settings => Some(Route::Settings),
        Route::LegacyBible
        | Route::LegacyLibrary
        | Route::LegacyAnalytics
        | Route::LegacyReview
        | Route::LegacyStudio
        | Route::LegacyMonitor
        | Route::LegacyModeA
        | Route::NotFound => None,
    }
}

#[function_component(AppShell)]
pub fn app_shell(props: &AppShellProps) -> Html {
    let current_route = use_route::<Route>().unwrap_or(Route::Overview);
    let active = active_nav(&current_route);
    let navigator = use_navigator();
    let providers = use_resource::<Providers>(Some("providers".to_string()), Some(30_000));
    let api_online = providers.data.is_some() && providers.error.is_empty();
    let palette_open = use_state(|| false);

    {
        let palette_open = palette_open.clone();
        use_effect_with(*palette_open, move |is_open| {
            let is_open = *is_open;
            let Some(window) = web_sys::window() else {
                return Box::new(|| ()) as Box<dyn FnOnce()>;
            };
            // Non-passive so Ctrl+K can preventDefault (browser search bar).
            let listener = EventListener::new_with_options(
                &window,
                "keydown",
                EventListenerOptions::enable_prevent_default(),
                move |e| {
                let Some(e) = e.dyn_ref::<KeyboardEvent>() else {
                    return;
                };
                if (e.ctrl_key() || e.meta_key()) && e.key().eq_ignore_ascii_case("k") {
                    if palette_typing_target() {
                        return;
                    }
                    e.prevent_default();
                    palette_open.set(true);
                } else if e.key() == "Escape" && is_open {
                    palette_open.set(false);
                }
            },
            );
            Box::new(move || drop(listener)) as Box<dyn FnOnce()>
        });
    }
    let open_palette = {
        let palette_open = palette_open.clone();
        Callback::from(move |_: MouseEvent| palette_open.set(true))
    };
    let close_palette = {
        let palette_open = palette_open.clone();
        Callback::from(move |()| palette_open.set(false))
    };

    html! {
        <div class="ns-app">
            <a class="ns-skip" href="#main">
                { "Tới nội dung chính" }
            </a>
            <header class="ns-topbar">
                <div class="ns-brand">
                    // Solid amber: Yew lowercases `linearGradient` in markup, so a gradient ref would not resolve.
                    <svg viewBox="0 0 64 64" width="30" height="30" aria-hidden="true">
                        <rect width="64" height="64" rx="15" fill="#141018" stroke="rgba(242,233,220,.16)" />
                        <path d="M9 32 Q32 9 55 32 Q32 55 9 32Z" fill="#F3A85C" />
                        <ellipse cx="32" cy="32" rx="6.5" ry="15" fill="#0B0A0D" />
                        <circle cx="34.6" cy="25.5" r="2" fill="#FFE7CC" opacity=".85" />
                    </svg>
                    <span class="ns-brand-name">
                        { "Nightmare Studio" }
                        <i>{ "Phòng điều khiển" }</i>
                    </span>
                </div>
                <nav class="ns-nav" aria-label="Điều hướng chính">
                    { for NAV_ROUTES.iter().map(|meta| {
                        let is_active = active.as_ref() == Some(&meta.route);
                        let target_route = meta.route.clone();
                        let nav = navigator.clone();
                        let onclick = Callback::from(move |e: MouseEvent| {
                            if e.button() != 0 || e.meta_key() || e.ctrl_key() || e.shift_key() || e.alt_key() {
                                return;
                            }
                            if let Some(nav) = &nav {
                                e.prevent_default();
                                nav.push(&target_route);
                            }
                        });
                        html! {
                            <a
                                key={meta.path}
                                href={meta.path}
                                class={classes!(is_active.then_some("ns-on"))}
                                aria-current={is_active.then_some("page")}
                                title={meta.hint}
                                onclick={onclick}
                            >
                                { meta.label }
                            </a>
                        }
                    })}
                </nav>
                <button
                    type="button"
                    class="ns-key"
                    aria-label="Mở bảng chuyển nhanh"
                    title="Chuyển nhanh (Ctrl+K)"
                    onclick={open_palette}
                >
                    { "Ctrl K" }
                </button>
                <div class={classes!("ns-online", (!api_online).then_some("ns-bad"))}>
                    <span class="ns-dot" aria-hidden="true"></span>
                    { if api_online { "Hệ thống ổn" } else { "Mất kết nối API" } }
                </div>
            </header>
            <main id="main" class="ns-main">{ for props.children.iter() }</main>
            <PaletteOverlay open={*palette_open} on_close={close_palette} />
        </div>
    }
}

#[derive(Properties, PartialEq)]
pub struct AppLinkProps {
    pub route: Route,
    #[prop_or_default]
    pub episode: Option<String>,
    #[prop_or_default]
    pub class: Option<AttrValue>,
    #[prop_or_default]
    pub style: Option<AttrValue>,
    #[prop_or_default]
    pub children: Children,
}

#[function_component(AppLink)]
pub fn app_link(props: &AppLinkProps) -> Html {
    let navigator = use_navigator();
    let base_path = props.route.to_path();
    let href = match props.episode.as_deref().filter(|s| !s.is_empty()) {
        Some(ep) => {
            let encoded = js_sys::encode_uri_component(ep)
                .as_string()
                .unwrap_or_else(|| ep.to_string());
            format!("{base_path}?episode={encoded}")
        }
        None => base_path,
    };

    let target_route = props.route.clone();
    let episode = props.episode.clone();
    let onclick = Callback::from(move |e: MouseEvent| {
        if e.button() != 0 || e.meta_key() || e.ctrl_key() || e.shift_key() || e.alt_key() {
            return;
        }
        if let Some(nav) = &navigator {
            e.prevent_default();
            if let Some(ep) = episode.as_deref().filter(|s| !s.is_empty()) {
                let query = [("episode", ep)];
                let _ = nav.push_with_query(&target_route, &query);
            } else {
                nav.push(&target_route);
            }
        }
    });

    html! {
        <a href={href} class={props.class.clone()} style={props.style.clone()} onclick={onclick}>
            { for props.children.iter() }
        </a>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str, title: &str, status: &str) -> EpisodeBrief {
        EpisodeBrief {
            id: id.to_string(),
            title: title.to_string(),
            status: status.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn palette_lists_screens_then_recent_episodes_capped() {
        let eps: Vec<EpisodeBrief> = (0..9)
            .map(|i| ep(&format!("episode-{i}-long-id"), &format!("Truyện {i}"), "audio_ready"))
            .collect();
        let items = palette_items(&eps);
        assert_eq!(items.len(), NAV_ROUTES.len() + PALETTE_EPISODE_LIMIT);
        assert_eq!(items[0].label, "Tổng quan");
        assert_eq!(items[0].route, Route::Overview);
        let first_ep = &items[NAV_ROUTES.len()];
        assert_eq!(first_ep.label, "Truyện 0");
        assert_eq!(first_ep.route, Route::EpisodeDetail { id: "episode-0-long-id".into() });
        assert!(first_ep.hint.contains("Audio xong"));
        assert!(!first_ep.hint.contains("audio_ready"));
    }

    #[test]
    fn palette_filter_matches_screen_episode_and_is_case_insensitive() {
        let eps = vec![ep("abc12345", "The Cellar Door", "published"), ep("def67890", "Ngọn hải đăng", "failed")];
        let items = palette_items(&eps);
        assert_eq!(filter_palette("", &items).len(), items.len());
        assert_eq!(filter_palette("  ", &items).len(), items.len());
        let cellar = filter_palette("cellar", &items);
        assert_eq!(cellar.len(), 1);
        assert_eq!(cellar[0].label, "The Cellar Door");
        assert!(cellar[0].hint.contains("Đã đăng"));
        assert_eq!(filter_palette("LỊCH", &items)[0].route, Route::Schedule);
        assert_eq!(filter_palette("đèn", &items), vec![]);
        assert_eq!(filter_palette("hải đăng", &items)[0].label, "Ngọn hải đăng");
        assert!(filter_palette("khong-co-gi", &items).is_empty());
        assert_eq!(filter_palette("chờ bạn duyệt", &items), vec![]);
    }

    #[test]
    fn palette_without_episodes_still_lists_all_screens() {
        let items = palette_items(&[]);
        assert_eq!(items.len(), NAV_ROUTES.len());
        assert!(items.iter().all(|i| matches!(i.route, Route::Overview | Route::Episodes | Route::Schedule | Route::Channel | Route::Settings)));
        assert_eq!(filter_palette("cài", &items)[0].route, Route::Settings);
    }

    #[test]
    fn palette_episode_hint_is_vietnamese_for_unknown_status() {
        let items = palette_items(&[ep("abcdefgh1234", "Truyện lạ", "mystery_state")]);
        let ep_item = items.last().expect("episode item");
        assert!(ep_item.hint.contains("Chưa rõ"));
        assert!(!ep_item.hint.contains("mystery_state"));
        assert!(ep_item.hint.contains("abcdefgh"));
    }
}
