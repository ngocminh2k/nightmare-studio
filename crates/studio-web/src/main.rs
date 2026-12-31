#![recursion_limit = "512"]

pub mod acp;
pub mod api;
pub mod components;
pub mod format;
pub mod mode_a;
pub mod routes;
pub mod types;
pub mod views;

use yew::prelude::*;
use yew_router::prelude::*;

use components::app_shell::{AppLink, AppShell};
use components::ui::noir::LoadingNote;
use routes::{Redirect as RedirectPlan, Route};
use views::channel::ChannelView;
use views::episode_detail::EpisodeDetailView;
use views::episodes::EpisodesView;
use views::overview::OverviewView;
use views::schedule_noir::ScheduleNoirView;
use views::settings_noir::SettingsNoirView;

#[derive(Properties, PartialEq)]
struct RedirectProps {
    plan: RedirectPlan,
}

/// FIX-25: thay URL cũ bằng đích noir (`replace_with_query`), không để lại lịch sử.
#[function_component(Redirect)]
fn redirect(props: &RedirectProps) -> Html {
    let navigator = use_navigator();
    let plan = props.plan.clone();
    use_effect_with(plan, move |plan| {
        if let Some(nav) = navigator {
            if plan.query.is_empty() {
                nav.replace(&plan.route);
            } else {
                let _ = nav.replace_with_query(&plan.route, &plan.query);
            }
        }
        || ()
    });
    html! { <LoadingNote /> }
}

fn switch(route: Route) -> Html {
    if let Some(plan) = routes::redirect_for(&route) {
        return html! { <Redirect plan={plan} /> };
    }
    match route {
        Route::Overview => html! { <OverviewView /> },
        Route::Episodes => html! { <EpisodesView /> },
        Route::EpisodeDetail { id } => html! { <EpisodeDetailView id={id} /> },
        Route::Schedule => html! { <ScheduleNoirView /> },
        Route::Channel => html! { <ChannelView /> },
        Route::Settings => html! { <SettingsNoirView /> },
        Route::LegacyBible
        | Route::LegacyLibrary
        | Route::LegacyAnalytics
        | Route::LegacyReview
        | Route::LegacyStudio
        | Route::LegacyMonitor
        | Route::LegacyModeA => html! { <LoadingNote /> },
        Route::NotFound => html! {
            <div class="ns-card ns-card-pad ns-empty">
                <strong>{ "Không tìm thấy màn hình" }</strong>
                <p>{ "Đường dẫn này không tồn tại trong Nightmare Studio." }</p>
                <AppLink route={Route::Overview} class={AttrValue::from("ns-btn ns-primary")}>
                    { "Về Tổng quan" }
                </AppLink>
            </div>
        },
    }
}

#[function_component(App)]
fn app() -> Html {
    html! {
        <BrowserRouter>
            <AppShell>
                <Switch<Route> render={switch} />
            </AppShell>
        </BrowserRouter>
    }
}

fn main() {
    yew::Renderer::<App>::new().render();
}
