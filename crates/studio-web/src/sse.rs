use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use serde::Deserialize;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Event, EventSource, MessageEvent};
use yew::prelude::*;

use crate::api::api_path;
use crate::types::{Job, JobEvent};

pub const DEFAULT_MAX_LOGS: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamStatus {
    Connecting,
    Open,
    Closed,
    Unsupported,
}

#[derive(Clone, PartialEq)]
pub struct EventStream {
    pub status: StreamStatus,
    pub jobs: Vec<Job>,
    pub logs: Vec<JobEvent>,
    pub frames: u64,
    pub error: String,
    pub clear_logs: Callback<()>,
}

#[derive(Deserialize)]
struct HelloPayload {
    poll_seconds: Option<f64>,
}

#[derive(Deserialize)]
struct JobsFramePayload {
    jobs: Option<Vec<Job>>,
}

fn event_source_supported() -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    js_sys::Reflect::get(&window, &JsValue::from_str("EventSource"))
        .map(|val| !val.is_undefined() && !val.is_null())
        .unwrap_or(false)
}

/// Subscribes to `GET /api/events` (SSE over `job_events` + `jobs`), deduplicating by `seq`
/// and capping stored logs at `DEFAULT_MAX_LOGS` (300).
#[hook]
pub fn use_event_stream(episode_id: Option<String>) -> EventStream {
    use_event_stream_with_limit(episode_id, DEFAULT_MAX_LOGS)
}

#[hook]
pub fn use_event_stream_with_limit(episode_id: Option<String>, max_logs: usize) -> EventStream {
    let status = use_state(|| {
        if event_source_supported() {
            StreamStatus::Connecting
        } else {
            StreamStatus::Unsupported
        }
    });
    let jobs = use_state(Vec::<Job>::new);
    let logs = use_state(Vec::<JobEvent>::new);
    let frames = use_state(|| 0u64);
    let error = use_state(String::new);
    let seen = use_mut_ref(HashSet::<i64>::new);
    let log_buf = use_mut_ref(Vec::<JobEvent>::new);
    let frame_count = use_mut_ref(|| 0u64);

    let clear_logs = {
        let logs = logs.clone();
        let log_buf = log_buf.clone();
        Callback::from(move |()| {
            log_buf.borrow_mut().clear();
            logs.set(Vec::new());
        })
    };

    {
        let status = status.clone();
        let jobs = jobs.clone();
        let logs = logs.clone();
        let frames = frames.clone();
        let error = error.clone();
        let seen = seen.clone();
        let log_buf = log_buf.clone();
        let frame_count = frame_count.clone();
        use_effect_with((episode_id, max_logs), move |(ep_id, limit)| {
            let max_entries = (*limit).max(1);
            let active = Rc::new(Cell::new(true));
            let cleanup: Box<dyn FnOnce()> = if !event_source_supported() {
                status.set(StreamStatus::Unsupported);
                Box::new(|| {})
            } else {
                seen.borrow_mut().clear();
                log_buf.borrow_mut().clear();
                logs.set(Vec::new());
                status.set(StreamStatus::Connecting);
                error.set(String::new());

                let query = match ep_id.as_deref().filter(|s| !s.is_empty()) {
                    Some(id) => {
                        let encoded = js_sys::encode_uri_component(id)
                            .as_string()
                            .unwrap_or_else(|| id.to_string());
                        format!("events?episode_id={encoded}")
                    }
                    None => "events".to_string(),
                };
                let url = api_path(&query);
                match EventSource::new(&url) {
                    Ok(source) => {
                        let bump_frame = {
                            let frames = frames.clone();
                            let frame_count = frame_count.clone();
                            Rc::new(move || {
                                let next = {
                                    let mut guard = frame_count.borrow_mut();
                                    *guard = guard.saturating_add(1);
                                    *guard
                                };
                                frames.set(next);
                            })
                        };

                        let on_hello = {
                            let active = active.clone();
                            let status = status.clone();
                            let error = error.clone();
                            let bump = bump_frame.clone();
                            Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
                                if !active.get() {
                                    return;
                                }
                                status.set(StreamStatus::Open);
                                error.set(String::new());
                                bump();
                                let raw = event.data().as_string().unwrap_or_default();
                                match serde_json::from_str::<HelloPayload>(&raw) {
                                    Ok(payload) => {
                                        if payload.poll_seconds.unwrap_or(0.0) <= 0.0 {
                                            error.set(
                                                "Luồng sự kiện trả về dữ liệu không đúng dạng."
                                                    .to_string(),
                                            );
                                        }
                                    }
                                    Err(_) => {
                                        error.set(
                                            "Không đọc được khung hello từ /api/events."
                                                .to_string(),
                                        );
                                    }
                                }
                            })
                        };

                        let on_jobs = {
                            let active = active.clone();
                            let jobs = jobs.clone();
                            let error = error.clone();
                            let bump = bump_frame.clone();
                            Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
                                if !active.get() {
                                    return;
                                }
                                bump();
                                let raw = event.data().as_string().unwrap_or_default();
                                match serde_json::from_str::<JobsFramePayload>(&raw) {
                                    Ok(payload) => jobs.set(payload.jobs.unwrap_or_default()),
                                    Err(_) => {
                                        error.set(
                                            "Không đọc được khung jobs từ /api/events.".to_string(),
                                        );
                                    }
                                }
                            })
                        };

                        let on_log = {
                            let active = active.clone();
                            let logs = logs.clone();
                            let error = error.clone();
                            let seen = seen.clone();
                            let log_buf = log_buf.clone();
                            let bump = bump_frame.clone();
                            Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
                                if !active.get() {
                                    return;
                                }
                                bump();
                                let raw = event.data().as_string().unwrap_or_default();
                                match serde_json::from_str::<JobEvent>(&raw) {
                                    Ok(entry) => {
                                        if let Some(seq) = entry.seq {
                                            let mut seen_set = seen.borrow_mut();
                                            if seen_set.contains(&seq) {
                                                return;
                                            }
                                            seen_set.insert(seq);
                                        }
                                        let snapshot = {
                                            let mut buf = log_buf.borrow_mut();
                                            buf.push(entry);
                                            if buf.len() > max_entries {
                                                let excess = buf.len() - max_entries;
                                                buf.drain(0..excess);
                                            }
                                            buf.clone()
                                        };
                                        logs.set(snapshot);
                                    }
                                    Err(_) => {
                                        error.set(
                                            "Không đọc được một dòng log từ /api/events."
                                                .to_string(),
                                        );
                                    }
                                }
                            })
                        };

                        let on_error = {
                            let active = active.clone();
                            let status = status.clone();
                            let error = error.clone();
                            Closure::<dyn FnMut(Event)>::new(move |_event: Event| {
                                if !active.get() {
                                    return;
                                }
                                status.set(StreamStatus::Closed);
                                error.set(
                                    "Mất kết nối tới /api/events — trình duyệt sẽ tự thử lại."
                                        .to_string(),
                                );
                            })
                        };

                        let _ = source.add_event_listener_with_callback(
                            "hello",
                            on_hello.as_ref().unchecked_ref(),
                        );
                        let _ = source.add_event_listener_with_callback(
                            "jobs",
                            on_jobs.as_ref().unchecked_ref(),
                        );
                        let _ = source.add_event_listener_with_callback(
                            "log",
                            on_log.as_ref().unchecked_ref(),
                        );
                        let _ = source.add_event_listener_with_callback(
                            "error",
                            on_error.as_ref().unchecked_ref(),
                        );

                        let status_close = status.clone();
                        let active_close = active.clone();
                        Box::new(move || {
                            active_close.set(false);
                            let _ = source.remove_event_listener_with_callback(
                                "hello",
                                on_hello.as_ref().unchecked_ref(),
                            );
                            let _ = source.remove_event_listener_with_callback(
                                "jobs",
                                on_jobs.as_ref().unchecked_ref(),
                            );
                            let _ = source.remove_event_listener_with_callback(
                                "log",
                                on_log.as_ref().unchecked_ref(),
                            );
                            let _ = source.remove_event_listener_with_callback(
                                "error",
                                on_error.as_ref().unchecked_ref(),
                            );
                            source.close();
                            drop(on_hello);
                            drop(on_jobs);
                            drop(on_log);
                            drop(on_error);
                            status_close.set(StreamStatus::Closed);
                        })
                    }
                    Err(_) => {
                        status.set(StreamStatus::Closed);
                        error.set("Không mở được kết nối SSE tới /api/events.".to_string());
                        Box::new(|| {})
                    }
                }
            };

            cleanup
        });
    }

    EventStream {
        status: *status,
        jobs: (*jobs).clone(),
        logs: (*logs).clone(),
        frames: *frames,
        error: (*error).clone(),
        clear_logs,
    }
}
