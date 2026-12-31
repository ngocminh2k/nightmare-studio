use std::cell::Cell;
use std::rc::Rc;

use gloo_net::http::{Request, Response};
use gloo_timers::callback::Interval;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use wasm_bindgen_futures::spawn_local;
use web_sys::{RequestCache, UrlSearchParams};
use yew::prelude::*;
use yew_router::hooks::use_location;

/// Same-origin proxy path to the FastAPI / Axum service.
pub fn api_path(path: &str) -> String {
    let trimmed = path.trim_start_matches('/');
    format!("/api/{trimmed}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub message: String,
    pub status: u16,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

async fn read_error(response: &Response) -> String {
    let status = response.status();
    if let Ok(body) = response.json::<Value>().await {
        for key in ["detail", "message", "error"] {
            if let Some(detail) = body.get(key) {
                if let Some(s) = detail.as_str() {
                    if !s.trim().is_empty() {
                        return s.to_string();
                    }
                }
                if detail.is_array() {
                    if let Ok(serialized) = serde_json::to_string(detail) {
                        return serialized;
                    }
                }
            }
        }
    }
    format!("Yêu cầu thất bại (HTTP {status})")
}

pub(crate) async fn parse_response<T: DeserializeOwned>(response: Response) -> Result<T, String> {
    if !response.ok() {
        return Err(read_error(&response).await);
    }
    response
        .json::<T>()
        .await
        .map_err(|err| format!("Không đọc được dữ liệu JSON: {err}"))
}

pub async fn request_json<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let response = Request::get(&api_path(path))
        .header("content-type", "application/json")
        .cache(RequestCache::NoStore)
        .send()
        .await
        .map_err(|err| format!("Không gọi được API: {err}"))?;
    parse_response(response).await
}

pub async fn post_empty_json<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let response = Request::post(&api_path(path))
        .header("content-type", "application/json")
        .cache(RequestCache::NoStore)
        .send()
        .await
        .map_err(|err| format!("Không gọi được API: {err}"))?;
    parse_response(response).await
}

/// POST multipart `FormData`. Never sets Content-Type — the browser adds the boundary.
pub async fn post_form<T: DeserializeOwned>(
    path: &str,
    form: web_sys::FormData,
) -> Result<T, String> {
    let response = Request::post(&api_path(path))
        .cache(RequestCache::NoStore)
        .body(form)
        .map_err(|err| format!("Không tạo được yêu cầu HTTP: {err}"))?
        .send()
        .await
        .map_err(|err| format!("Không gọi được API: {err}"))?;
    parse_response(response).await
}

pub async fn post_json<B: Serialize, T: DeserializeOwned>(
    path: &str,
    body: &B,
) -> Result<T, String> {
    let payload =
        serde_json::to_string(body).map_err(|err| format!("Không mã hoá được payload: {err}"))?;
    let response = Request::post(&api_path(path))
        .header("content-type", "application/json")
        .cache(RequestCache::NoStore)
        .body(payload)
        .map_err(|err| format!("Không tạo được yêu cầu HTTP: {err}"))?
        .send()
        .await
        .map_err(|err| format!("Không gọi được API: {err}"))?;
    parse_response(response).await
}

pub async fn put_json<B: Serialize, T: DeserializeOwned>(
    path: &str,
    body: &B,
) -> Result<T, String> {
    let payload =
        serde_json::to_string(body).map_err(|err| format!("Không mã hoá được payload: {err}"))?;
    let response = Request::put(&api_path(path))
        .header("content-type", "application/json")
        .cache(RequestCache::NoStore)
        .body(payload)
        .map_err(|err| format!("Không tạo được yêu cầu HTTP: {err}"))?
        .send()
        .await
        .map_err(|err| format!("Không gọi được API: {err}"))?;
    parse_response(response).await
}

pub async fn patch_json<B: Serialize, T: DeserializeOwned>(
    path: &str,
    body: &B,
) -> Result<T, String> {
    let payload =
        serde_json::to_string(body).map_err(|err| format!("Không mã hoá được payload: {err}"))?;
    let response = Request::patch(&api_path(path))
        .header("content-type", "application/json")
        .cache(RequestCache::NoStore)
        .body(payload)
        .map_err(|err| format!("Không tạo được yêu cầu HTTP: {err}"))?
        .send()
        .await
        .map_err(|err| format!("Không gọi được API: {err}"))?;
    parse_response(response).await
}

pub async fn delete_json<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let response = Request::delete(&api_path(path))
        .header("content-type", "application/json")
        .cache(RequestCache::NoStore)
        .send()
        .await
        .map_err(|err| format!("Không gọi được API: {err}"))?;
    parse_response(response).await
}

#[derive(Clone, PartialEq)]
pub struct Resource<T: Clone + PartialEq + 'static> {
    pub data: Option<T>,
    pub error: String,
    pub loading: bool,
    pub loaded_at: String,
    pub refresh: Callback<()>,
}

fn now_iso() -> String {
    js_sys::Date::new_0()
        .to_iso_string()
        .as_string()
        .unwrap_or_default()
}

/// Shared fetch-and-poll hook mirroring `web/src/lib/api.ts`'s `useResource`.
#[hook]
pub fn use_resource<T>(path: Option<String>, poll_ms: Option<u32>) -> Resource<T>
where
    T: DeserializeOwned + Clone + PartialEq + 'static,
{
    let data = use_state(|| None::<T>);
    let error = use_state(String::new);
    let loading = use_state(|| path.is_some());
    let loaded_at = use_state(String::new);

    let active_path = use_mut_ref(|| path.clone());
    let generation = use_mut_ref(|| Rc::new(Cell::new(0u64)));
    let alive = use_mut_ref(|| Rc::new(Cell::new(true)));

    let run_fetch = {
        let data = data.clone();
        let error = error.clone();
        let loading = loading.clone();
        let loaded_at = loaded_at.clone();
        let active_path = active_path.clone();
        let generation = generation.clone();
        let alive = alive.clone();
        Rc::new(move || {
            let target = active_path.borrow().clone();
            let Some(url_path) = target else {
                loading.set(false);
                return;
            };
            let current_gen = generation.borrow().get();
            let alive_flag = alive.borrow().clone();
            let gen_flag = generation.borrow().clone();
            let active_path_inner = active_path.clone();
            let data = data.clone();
            let error = error.clone();
            let loading = loading.clone();
            let loaded_at = loaded_at.clone();
            spawn_local(async move {
                let result = request_json::<T>(&url_path).await;
                if !alive_flag.get()
                    || gen_flag.get() != current_gen
                    || active_path_inner.borrow().as_deref() != Some(url_path.as_str())
                {
                    return;
                }
                match result {
                    Ok(value) => {
                        data.set(Some(value));
                        error.set(String::new());
                        loaded_at.set(now_iso());
                    }
                    Err(msg) => {
                        error.set(msg);
                    }
                }
                loading.set(false);
            });
        })
    };

    let refresh = {
        let run_fetch = run_fetch.clone();
        Callback::from(move |()| run_fetch())
    };

    {
        let data = data.clone();
        let error = error.clone();
        let loading = loading.clone();
        let active_path = active_path.clone();
        let generation = generation.clone();
        let alive = alive.clone();
        let run_fetch = run_fetch.clone();
        use_effect_with((path, poll_ms), move |(next_path, next_poll)| {
            let new_alive = Rc::new(Cell::new(true));
            *alive.borrow_mut() = new_alive.clone();
            let next_gen = generation.borrow().get().wrapping_add(1);
            generation.borrow().set(next_gen);
            *active_path.borrow_mut() = next_path.clone();

            data.set(None);
            error.set(String::new());
            loading.set(next_path.is_some());

            if next_path.is_some() {
                run_fetch();
            }

            let interval: Option<Interval> = match (next_path.is_some(), *next_poll) {
                (true, Some(ms)) if ms > 0 => {
                    let cb = run_fetch.clone();
                    Some(Interval::new(ms, move || cb()))
                }
                _ => None,
            };

            let cleanup_alive = new_alive;
            move || {
                cleanup_alive.set(false);
                drop(interval);
            }
        });
    }

    Resource {
        data: (*data).clone(),
        error: (*error).clone(),
        loading: *loading,
        loaded_at: (*loaded_at).clone(),
        refresh,
    }
}

fn read_query_param(name: &str) -> String {
    let Some(window) = web_sys::window() else {
        return String::new();
    };
    let Ok(search) = window.location().search() else {
        return String::new();
    };
    let Ok(params) = UrlSearchParams::new_with_str(&search) else {
        return String::new();
    };
    params.get(name).unwrap_or_default()
}

/// Reads a query parameter reactively from the router location (falling back to `window.location.search`).
#[hook]
pub fn use_query_param(name: &str) -> String {
    let location = use_location();
    let search = location
        .map(|loc| loc.query_str().to_string())
        .unwrap_or_default();
    if !search.is_empty() {
        if let Ok(params) = UrlSearchParams::new_with_str(&search) {
            return params.get(name).unwrap_or_default();
        }
    }
    read_query_param(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_api_path() {
        assert_eq!(api_path("control"), "/api/control");
        assert_eq!(api_path("/providers"), "/api/providers");
        assert_eq!(api_path("///episodes/mode-c"), "/api/episodes/mode-c");
        assert_eq!(api_path(""), "/api/");
    }
}
