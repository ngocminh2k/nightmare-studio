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
use components::ui::noir::{EmptyNote, PageHead};
use routes::Route;
use views::analytics::AnalyticsView;
use views::bible::BibleView;
use views::library::LibraryView;
use views::overview::OverviewView;
use views::mode_a::ModeAView;
use views::monitor::MonitorView;
use views::review::ReviewView;
use views::schedule::ScheduleView;
use views::settings::SettingsView;
use views::studio::StudioView;

fn switch(route: Route) -> Html {
    match route {
        Route::Overview => html! { <OverviewView /> },
        Route::Episodes => html! {
            <>
                <PageHead title="Tập" sub={Some(AttrValue::from("Danh sách tập"))} />
                <EmptyNote title="Danh sách tập sẽ có ở bước tiếp theo" />
            </>
        },
        Route::EpisodeDetail { id } => html! {
            <>
                <PageHead title="Tập" sub={Some(AttrValue::from(format!("Mã tập: {id}")))} />
                <EmptyNote title={AttrValue::from(format!("Chi tiết tập {id} sẽ có ở bước tiếp theo"))} />
            </>
        },
        Route::Schedule => html! { <ScheduleView /> },
        Route::Channel => html! {
            <>
                <PageHead title="Kênh" sub={Some(AttrValue::from("Bible · thư viện · phân tích"))} />
                <EmptyNote title="Kênh sẽ có ở bước tiếp theo" />
            </>
        },
        Route::Settings => html! { <SettingsView /> },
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
