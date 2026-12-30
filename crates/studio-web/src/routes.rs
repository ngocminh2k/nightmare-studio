use yew_router::prelude::*;

#[derive(Clone, Routable, PartialEq, Eq, Debug)]
pub enum Route {
    #[at("/")]
    Control,
    #[at("/studio")]
    Studio,
    #[at("/mode-a")]
    ModeA,
    #[at("/monitor")]
    Monitor,
    #[at("/review")]
    Review,
    #[at("/bible")]
    Bible,
    #[at("/library")]
    Library,
    #[at("/schedule")]
    Schedule,
    #[at("/analytics")]
    Analytics,
    #[at("/settings")]
    Settings,
    #[not_found]
    #[at("/404")]
    NotFound,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RouteMeta {
    pub route: Route,
    pub path: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
}

pub const NAV_ROUTES: &[RouteMeta] = &[
    RouteMeta {
        route: Route::Control,
        path: "/",
        label: "Control",
        hint: "Tạo tập mới · tổng quan · lịch theo Mode",
    },
    RouteMeta {
        route: Route::Studio,
        path: "/studio",
        label: "Agent Runtime",
        hint: "Mode B · Orchestrator ACP",
    },
    RouteMeta {
        route: Route::ModeA,
        path: "/mode-a",
        label: "Mode A",
        hint: "Tạo tập · prompt · reference · hỗ trợ upload",
    },
    RouteMeta {
        route: Route::Monitor,
        path: "/monitor",
        label: "Monitor",
        hint: "Tiến trình realtime",
    },
    RouteMeta {
        route: Route::Review,
        path: "/review",
        label: "Review",
        hint: "Hậu kiểm + góp ý",
    },
    RouteMeta {
        route: Route::Bible,
        path: "/bible",
        label: "Bible",
        hint: "Lore · nhân vật · art direction",
    },
    RouteMeta {
        route: Route::Library,
        path: "/library",
        label: "Library",
        hint: "Thư viện asset dùng chung",
    },
    RouteMeta {
        route: Route::Schedule,
        path: "/schedule",
        label: "Schedule",
        hint: "Tự động sản xuất theo Mode · lịch đăng",
    },
    RouteMeta {
        route: Route::Analytics,
        path: "/analytics",
        label: "Analytics",
        hint: "Metrics · đối thủ · quyết định",
    },
    RouteMeta {
        route: Route::Settings,
        path: "/settings",
        label: "Settings",
        hint: "Provider · lịch sản xuất Mode · ngân sách",
    },
];
