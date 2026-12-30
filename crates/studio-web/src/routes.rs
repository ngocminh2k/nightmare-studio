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
    // legacy routes: `/review`, `/bible`, `/library`, `/analytics` redirect into the noir IA;
    // `/studio`, `/mode-a`, `/monitor` stay mounted for full legacy capability.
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
    #[at("/analytics")]
    Analytics,
    #[not_found]
    #[at("/404")]
    NotFound,
}

/// Legacy URL → new noir location: `(destination, ?tab= query)`. `None` for canonical routes
/// and for `/studio`, `/mode-a`, `/monitor` which remain legacy screens.
pub fn redirect_for(route: &Route) -> Option<(Route, Option<&'static str>)> {
    match route {
        Route::Review => Some((Route::Episodes, None)),
        Route::Bible => Some((Route::Channel, Some("bible"))),
        Route::Library => Some((Route::Channel, Some("library"))),
        Route::Analytics => Some((Route::Channel, Some("analytics"))),
        _ => None,
    }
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
        hint: "Provider · kết nối · an toàn",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_routes_redirect_into_noir_screens() {
        assert_eq!(redirect_for(&Route::Review), Some((Route::Episodes, None)));
        assert_eq!(redirect_for(&Route::Bible), Some((Route::Channel, Some("bible"))));
        assert_eq!(redirect_for(&Route::Library), Some((Route::Channel, Some("library"))));
        assert_eq!(redirect_for(&Route::Analytics), Some((Route::Channel, Some("analytics"))));
    }

    #[test]
    fn canonical_and_kept_legacy_routes_do_not_redirect() {
        for r in [
            Route::Overview,
            Route::Episodes,
            Route::EpisodeDetail { id: "x".into() },
            Route::Schedule,
            Route::Channel,
            Route::Settings,
            Route::Studio,
            Route::ModeA,
            Route::Monitor,
            Route::NotFound,
        ] {
            assert_eq!(redirect_for(&r), None, "{r:?}");
        }
    }

    #[test]
    fn nav_routes_are_the_five_noir_screens() {
        let paths: Vec<&str> = NAV_ROUTES.iter().map(|m| m.path).collect();
        assert_eq!(paths, ["/", "/episodes", "/schedule", "/channel", "/settings"]);
    }
}
