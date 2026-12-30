use gloo_events::EventListener;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, KeyboardEvent, MouseEvent};
use yew::prelude::*;
use yew_router::prelude::*;

use crate::api::use_resource;
use crate::components::ui::state::StateBadge;
use crate::format::Tone;
use crate::routes::{Route, NAV_ROUTES};
use crate::types::Providers;

#[derive(Properties, PartialEq)]
pub struct AppShellProps {
    #[prop_or_default]
    pub children: Children,
}

#[function_component(AppShell)]
pub fn app_shell(props: &AppShellProps) -> Html {
    let current_route = use_route::<Route>().unwrap_or(Route::Control);
    let navigator = use_navigator();
    let providers = use_resource::<Providers>(Some("providers".to_string()), Some(30_000));

    {
        let navigator = navigator.clone();
        use_effect_with(navigator.clone(), move |nav| {
            let nav = nav.clone();
            let listener = web_sys::window()
                .and_then(|win| win.document())
                .map(|document| {
                    EventListener::new(&document, "keydown", move |event| {
                        let Ok(kb) = event.clone().dyn_into::<KeyboardEvent>() else {
                            return;
                        };
                        if kb.meta_key() || kb.ctrl_key() || kb.alt_key() {
                            return;
                        }
                        if let Some(target) = kb.target() {
                            if let Ok(el) = target.dyn_into::<HtmlElement>() {
                                let tag = el.tag_name();
                                if matches!(tag.as_str(), "INPUT" | "TEXTAREA" | "SELECT") {
                                    return;
                                }
                            }
                        }
                        if kb.key() == "m" {
                            if let Some(nav) = &nav {
                                nav.push(&Route::Monitor);
                            }
                        }
                    })
                });
            move || drop(listener)
        });
    }

    let media_mode = providers
        .data
        .as_ref()
        .and_then(|p| p.get("media"))
        .and_then(|m| m.mode.as_deref())
        .unwrap_or("chưa rõ");
    let llm_mode = providers
        .data
        .as_ref()
        .and_then(|p| p.get("llm"))
        .and_then(|m| m.mode.as_deref())
        .unwrap_or("chưa rõ");
    let api_online = providers.error.is_empty() && providers.data.is_some();

    html! {
        <div class="app-shell">
            <a class="skip" href="#main">
                { "Tới nội dung chính" }
            </a>
            <header class="app-header">
                <div class="brand">
                    <p class="eyebrow">{ "Nightmare Studio" }</p>
                    <h1>{ "Agent dựng tập, người xem lại." }</h1>
                </div>
                <div class="header-status">
                    <StateBadge tone={if api_online { Tone::Ok } else { Tone::Bad }}>
                        { if api_online {
                            "API studio hoạt động"
                        } else {
                            "API studio không phản hồi"
                        }}
                    </StateBadge>
                    <span class="header-meta">
                        { format!("Media: {media_mode} · LLM: {llm_mode}") }
                    </span>
                </div>
            </header>
            <nav class="route-nav" aria-label="Các màn hình">
                { for NAV_ROUTES.iter().map(|meta| {
                    let active = current_route == meta.route;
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
                            aria-current={active.then_some("page")}
                            title={meta.hint}
                            onclick={onclick}
                        >
                            { meta.label }
                        </a>
                    }
                })}
            </nav>
            <main id="main">{ for props.children.iter() }</main>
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
