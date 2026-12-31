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
    // FIX-25: URL cũ → chuyển hướng (không nằm trong NAV_ROUTES).
    #[at("/bible")]
    LegacyBible,
    #[at("/library")]
    LegacyLibrary,
    #[at("/analytics")]
    LegacyAnalytics,
    #[at("/review")]
    LegacyReview,
    #[at("/studio")]
    LegacyStudio,
    #[at("/monitor")]
    LegacyMonitor,
    #[at("/mode-a")]
    LegacyModeA,
    #[not_found]
    #[at("/404")]
    NotFound,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Redirect {
    pub route: Route,
    pub query: Vec<(&'static str, &'static str)>,
}

/// FIX-25: URL cũ → đích noir. `None` với route chuẩn và NotFound.
pub fn redirect_for(route: &Route) -> Option<Redirect> {
    let (route, query): (Route, &[(&'static str, &'static str)]) = match route {
        Route::LegacyBible => (Route::Channel, &[("tab", "bible")]),
        Route::LegacyLibrary => (Route::Channel, &[("tab", "library")]),
        Route::LegacyAnalytics => (Route::Channel, &[("tab", "analytics")]),
        Route::LegacyReview => (Route::Episodes, &[]),
        Route::LegacyStudio | Route::LegacyMonitor => (Route::Settings, &[("tab", "nangcao")]),
        Route::LegacyModeA => (Route::Episodes, &[("taomoi", "1")]),
        _ => return None,
    };
    Some(Redirect { route, query: query.to_vec() })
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

    #[test]
    fn legacy_routes_redirect_into_noir_screens() {
        let r = redirect_for(&Route::LegacyBible).unwrap();
        assert_eq!((r.route, r.query), (Route::Channel, vec![("tab", "bible")]));
        let r = redirect_for(&Route::LegacyLibrary).unwrap();
        assert_eq!((r.route, r.query), (Route::Channel, vec![("tab", "library")]));
        let r = redirect_for(&Route::LegacyAnalytics).unwrap();
        assert_eq!((r.route, r.query), (Route::Channel, vec![("tab", "analytics")]));
        let r = redirect_for(&Route::LegacyReview).unwrap();
        assert_eq!((r.route, r.query.is_empty()), (Route::Episodes, true));
        let r = redirect_for(&Route::LegacyStudio).unwrap();
        assert_eq!((r.route, r.query), (Route::Settings, vec![("tab", "nangcao")]));
        let r = redirect_for(&Route::LegacyMonitor).unwrap();
        assert_eq!((r.route, r.query), (Route::Settings, vec![("tab", "nangcao")]));
        let r = redirect_for(&Route::LegacyModeA).unwrap();
        assert_eq!((r.route, r.query), (Route::Episodes, vec![("taomoi", "1")]));
    }

    #[test]
    fn canonical_routes_do_not_redirect() {
        for r in [
            Route::Overview,
            Route::Episodes,
            Route::EpisodeDetail { id: "x".into() },
            Route::Schedule,
            Route::Channel,
            Route::Settings,
            Route::NotFound,
        ] {
            assert_eq!(redirect_for(&r), None, "{r:?}");
        }
    }
}
