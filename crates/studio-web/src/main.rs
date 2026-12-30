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
use components::ui::panel::Panel;
use components::ui::state::EmptyState;
use routes::Route;
use views::analytics::AnalyticsView;
use views::bible::BibleView;
use views::control::ControlView;
use views::library::LibraryView;
use views::monitor::MonitorView;
use views::mode_a::ModeAView;
use views::review::ReviewView;
use views::schedule::ScheduleView;
use views::settings::SettingsView;
use views::studio::StudioView;

fn switch(route: Route) -> Html {
    match route {
        Route::Control => html! { <ControlView /> },
        Route::Studio => html! { <StudioView /> },
        Route::ModeA => html! { <ModeAView /> },
        Route::Monitor => html! { <MonitorView /> },
        Route::Review => html! { <ReviewView /> },
        Route::Bible => html! { <BibleView /> },
        Route::Library => html! { <LibraryView /> },
        Route::Schedule => html! { <ScheduleView /> },
        Route::Analytics => html! { <AnalyticsView /> },
        Route::Settings => html! { <SettingsView /> },
        Route::NotFound => html! {
            <Panel class_name="block" aria_label="Không tìm thấy trang">
                <EmptyState
                    title="Không tìm thấy màn hình"
                    reason={Some("Đường dẫn này không tồn tại trong Nightmare Studio.".to_string())}
                />
            </Panel>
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
