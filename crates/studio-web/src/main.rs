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
use routes::Route;
use views::channel::ChannelView;
use views::episode_detail::EpisodeDetailView;
use views::episodes::EpisodesView;
use views::overview::OverviewView;
use views::schedule_noir::ScheduleNoirView;
use views::settings_noir::SettingsNoirView;

fn switch(route: Route) -> Html {
    match route {
        Route::Overview => html! { <OverviewView /> },
        Route::Episodes => html! { <EpisodesView /> },
        Route::EpisodeDetail { id } => html! { <EpisodeDetailView id={id} /> },
        Route::Schedule => html! { <ScheduleNoirView /> },
        Route::Channel => html! { <ChannelView /> },
        Route::Settings => html! { <SettingsNoirView /> },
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
