use yew_router::prelude::*;

#[derive(Clone, Routable, PartialEq, Eq, Debug)]
pub enum Route {
    #[at("/")]
    Overview,
    #[at("/episodes")]
    Episodes,
    #[at("/episodes/:id")]
    EpisodeDetail { id: String },
    #[at("/schedule")]
    Schedule,
    #[at("/channel")]
    Channel,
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
        route: Route::Overview,
        path: "/",
        label: "Tổng quan",
        hint: "Đang sản xuất · việc cần bạn · nhịp hôm nay",
    },
    RouteMeta {
        route: Route::Episodes,
        path: "/episodes",
        label: "Tập",
        hint: "Danh sách tập · tiến trình · duyệt",
    },
    RouteMeta {
        route: Route::Schedule,
        path: "/schedule",
        label: "Lịch",
        hint: "Mode A/B/C · nhịp đăng YouTube",
    },
    RouteMeta {
        route: Route::Channel,
        path: "/channel",
        label: "Kênh",
        hint: "Bible · thư viện · phân tích",
    },
    RouteMeta {
        route: Route::Settings,
        path: "/settings",
        label: "Cài đặt",
        hint: "Nhà cung cấp · kết nối · an toàn",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_routes_are_the_five_noir_screens() {
        let paths: Vec<&str> = NAV_ROUTES.iter().map(|m| m.path).collect();
        assert_eq!(paths, ["/", "/episodes", "/schedule", "/channel", "/settings"]);
    }
}
