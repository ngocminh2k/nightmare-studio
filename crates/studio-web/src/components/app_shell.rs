use web_sys::MouseEvent;
use yew::prelude::*;
use yew_router::prelude::*;

use crate::api::use_resource;
use crate::routes::{Route, NAV_ROUTES};
use crate::types::Providers;

#[derive(Properties, PartialEq)]
pub struct AppShellProps {
    #[prop_or_default]
    pub children: Children,
}

fn active_nav(route: &Route) -> Option<Route> {
    match route {
        Route::Overview => Some(Route::Overview),
        Route::Episodes | Route::EpisodeDetail { .. } | Route::ModeA | Route::Monitor | Route::Review => {
            Some(Route::Episodes)
        }
        Route::Schedule => Some(Route::Schedule),
        Route::Channel | Route::Bible | Route::Library | Route::Analytics => Some(Route::Channel),
        Route::Settings | Route::Studio => Some(Route::Settings),
        Route::NotFound => None,
    }
}

#[function_component(AppShell)]
pub fn app_shell(props: &AppShellProps) -> Html {
    let current_route = use_route::<Route>().unwrap_or(Route::Overview);
    let active = active_nav(&current_route);
    let navigator = use_navigator();
    let providers = use_resource::<Providers>(Some("providers".to_string()), Some(30_000));
    let api_online = providers.data.is_some() && providers.error.is_empty();

    html! {
        <div class="ns-app">
            <a class="ns-skip" href="#main">
                { "Tới nội dung chính" }
            </a>
            <header class="ns-topbar">
                <div class="ns-brand">
                    <svg viewBox="0 0 64 64" width="30" height="30" aria-hidden="true">
                        <defs>
                            <linearGradient id="eyeFill" x1="0" y1="0" x2="0" y2="1">
                                <stop offset="0" stop-color="#FFD08A" />
                                <stop offset="1" stop-color="#E07A2E" />
                            </linearGradient>
                        </defs>
                        <rect width="64" height="64" rx="15" fill="#141018" stroke="rgba(242,233,220,.16)" />
                        <path d="M9 32 Q32 9 55 32 Q32 55 9 32Z" fill="url(#eyeFill)" />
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
                <div class={classes!("ns-online", (!api_online).then_some("ns-bad"))}>
                    <span class="ns-dot" aria-hidden="true"></span>
                    { if api_online { "Hệ thống ổn" } else { "Mất kết nối API" } }
                </div>
            </header>
            <main id="main" class="ns-main">{ for props.children.iter() }</main>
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
