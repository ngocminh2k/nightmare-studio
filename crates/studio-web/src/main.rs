#![recursion_limit = "512"]

pub mod acp;
pub mod api;
pub mod components;
pub mod format;
pub mod llm_trace;
pub mod mode_a;
pub mod mode_c;
pub mod routes;
pub mod sse;
pub mod types;
pub mod views;

use yew::prelude::*;
use yew_router::prelude::*;

use components::app_shell::AppShell;
use components::ui::noir::LoadingNote;
use routes::Route;
use views::analytics::AnalyticsView;
use views::bible::BibleView;
use views::channel::ChannelView;
use views::episode_detail::EpisodeDetailView;
use views::episodes::EpisodesView;
use views::library::LibraryView;
use views::overview::OverviewView;
use views::mode_a::ModeAView;
use views::monitor::MonitorView;
use views::review::ReviewView;
use views::schedule_noir::ScheduleNoirView;
use views::settings_noir::SettingsNoirView;
use views::studio::StudioView;

#[derive(Properties, PartialEq)]
struct RedirectProps {
    to: Route,
    #[prop_or_default]
    tab: Option<String>,
}

/// Client-side replace for legacy URLs (`/bible` → `/channel?tab=bible`). Renders once, never loops
/// because the destination is not itself a redirect.
#[function_component(Redirect)]
fn redirect(props: &RedirectProps) -> Html {
    let navigator = use_navigator();
    let to = props.to.clone();
    let tab = props.tab.clone();
    use_effect_with((to, tab), move |(to, tab)| {
        if let Some(nav) = navigator {
            match tab {
                Some(t) => {
                    let _ = nav.replace_with_query(to, &[("tab", t.as_str())]);
                }
                None => nav.replace(to),
            }
        }
        || ()
    });
    html! { <LoadingNote /> }
}

fn switch(route: Route) -> Html {
    if let Some((to, tab)) = routes::redirect_for(&route) {
        return html! { <Redirect to={to} tab={tab.map(str::to_string)} /> };
    }
    match route {
        Route::Overview => html! { <OverviewView /> },
        Route::Episodes => html! { <EpisodesView /> },
        Route::EpisodeDetail { id } => html! { <EpisodeDetailView id={id} /> },
        Route::Schedule => html! { <ScheduleNoirView /> },
        Route::Channel => html! { <ChannelView /> },
        Route::Settings => html! { <SettingsNoirView /> },
        Route::Studio => html! { <StudioView /> },
        Route::ModeA => html! { <ModeAView /> },
        Route::Monitor => html! { <MonitorView /> },
        Route::Review => html! { <ReviewView /> },
        Route::Bible => html! { <BibleView /> },
        Route::Library => html! { <LibraryView /> },
        Route::Analytics => html! { <AnalyticsView /> },
        Route::NotFound => html! {
            <div class="ns-card ns-card-pad ns-empty">
                <strong>{ "Không tìm thấy màn hình" }</strong>
                <p>{ "Đường dẫn này không tồn tại trong Nightmare Studio." }</p>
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
