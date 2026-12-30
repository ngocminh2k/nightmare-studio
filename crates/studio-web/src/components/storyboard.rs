use gloo_net::http::Request;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{FormData, HtmlInputElement, HtmlTextAreaElement};
use yew::prelude::*;

use crate::api::{api_path, parse_response, post_empty_json, post_json, request_json};
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge};
use crate::mode_a::{StoryboardScene, StoryboardView};

/// Shared storyboard grid (docs/product/STORYBOARD_VIEW_SPEC.md §3, used by
/// `/review?episode=<id>` for Mode A episodes — MODE_A_FLOW_QUOTA_SPEC §11.3).
/// Fetches `storyboard-view` itself on mount and whenever `episode_id` changes.
#[derive(Properties, PartialEq)]
pub struct StoryboardGridProps {
    pub episode_id: String,
}

#[function_component(StoryboardGrid)]
pub fn storyboard_grid(props: &StoryboardGridProps) -> Html {
    let view_state = use_state(|| None::<StoryboardView>);
    let error = use_state(String::new);
    let show_only_missing = use_state(|| false);
    // Guards against a slow fetch for a previous episode overwriting the new one.
    let generation = use_mut_ref(|| 0u64);

    let load = {
        let view_state = view_state.clone();
        let error = error.clone();
        let generation = generation.clone();
        Callback::from(move |episode_id: String| {
            *generation.borrow_mut() += 1;
            let my_gen = *generation.borrow();
            let view_state = view_state.clone();
            let error = error.clone();
            let generation = generation.clone();
            error.set(String::new());
            spawn_local(async move {
                let result = request_json::<StoryboardView>(&format!(
                    "episodes/{episode_id}/storyboard-view"
                ))
                .await;
                if *generation.borrow() != my_gen {
                    return;
                }
                match result {
                    Ok(value) => view_state.set(Some(value)),
                    // Keep the last good grid on a failed refresh; ErrorNote shows above it.
                    Err(message) => error.set(message),
                }
            });
        })
    };

    {
        let load = load.clone();
        let show_only_missing = show_only_missing.clone();
        let view_state = view_state.clone();
        use_effect_with(props.episode_id.clone(), move |episode_id| {
            view_state.set(None);
            show_only_missing.set(false);
            load.emit(episode_id.clone());
            || ()
        });
    }

    let Some(view_state_value) = view_state.as_ref() else {
        return html! {
            <Panel class_name="block" aria_label="Storyboard tập">
                <PanelHead
                    eyebrow={Some(AttrValue::from("STORYBOARD"))}
                    title={html! { "Đang tải storyboard…" }}
                />
                <ErrorNote message={(*error).clone()} />
            </Panel>
        };
    };

    let episode_id = props.episode_id.clone();
    let visible: Vec<&StoryboardScene> = view_state_value
        .scenes
        .iter()
        .filter(|s| !*show_only_missing || s.needs_manual)
        .collect();

    let refresh_view = {
        let load = load.clone();
        let episode_id = episode_id.clone();
        Callback::from(move |_| load.emit(episode_id.clone()))
    };

    html! {
        <Panel class_name="block" aria_label="Storyboard tập">
            <PanelHead
                eyebrow={Some(AttrValue::from("STORYBOARD"))}
                title={html! { { format!("{} · {} scene", view_state_value.title, view_state_value.total_scenes) }} }
            />
            <ErrorNote message={(*error).clone()} />
            <div class="row wrap" style="gap: 10px; align-items: center; margin-bottom: 12px">
                <span class="card-detail"><strong>{ format!("Đủ cả: {}", view_state_value.complete_scenes) }</strong></span>
                <span class="card-detail" style="color: #f0c674"><strong>{ format!("Thiếu ảnh: {}", view_state_value.missing_image_count) }</strong></span>
                <span class="card-detail" style="color: #e88"><strong>{ format!("Thiếu video: {}", view_state_value.missing_video_count) }</strong></span>
                <button class="button" type="button" onclick={{
                    let show_only_missing = show_only_missing.clone();
                    move |_| show_only_missing.set(!*show_only_missing)
                }}>
                    { if *show_only_missing { "Xem tất cả" } else { "Chỉ cảnh thiếu" } }
                </button>
                <button class="button" type="button" onclick={{
                    let refresh_view = refresh_view.clone();
                    move |_| refresh_view.emit(())
                }}>{ "Làm mới storyboard" }</button>
            </div>
            <div style="display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px">
                { for visible.iter().map(|scene| render_storyboard_frame(scene, &episode_id, refresh_view.clone())) }
            </div>
            { if visible.is_empty() { html! { <EmptyState title="Không có cảnh nào" reason={Some("Bộ lọc đang bật hoặc tập chưa có storyboard.".to_string())} /> } } else { html! {} } }
        </Panel>
    }
}

fn render_storyboard_frame(
    scene: &StoryboardScene,
    episode_id: &str,
    on_changed: Callback<()>,
) -> Html {
    let border = if !scene.image_missing && !scene.video_missing {
        "1px solid #7fb99b" // pastel green — complete
    } else {
        "1px solid #c9a15a" // amber — has gaps
    };
    let on_upload_done = on_changed.clone();
    let scene_number = scene.scene_number;
    // An accepted task is done — badge/confirm only while it still needs work.
    let active_task = scene.manual_task.as_ref().filter(|t| t.status != "accepted");
    html! {
        <article key={scene_number} class="card" style={format!("display: grid; gap: 8px; border: {border}; padding: 10px")}>
            <div class="row wrap" style="justify-content: space-between; align-items: center">
                <strong>{ format!("SCENE {:03}", scene.scene_number) }</strong>
                <span class="muted">{ format!("{}", scene.shot) }</span>
                { if active_task.is_some() {
                    html! { <StateBadge tone={crate::format::Tone::Warn}>{ "CẦN HỖ TRỢ" }</StateBadge> }
                } else { html! {} } }
            </div>
            <div style="aspect-ratio: 16/9; background: #111; display: grid; place-items: center; border: 1px dashed #444; overflow: hidden">
                { if let Some(url) = scene.image_url.as_ref() {
                    html! { <img src={url.clone()} style="width: 100%; height: 100%; object-fit: cover" alt={format!("Scene {} starting frame", scene.scene_number)} /> }
                } else {
                    html! { <span style="color: #f0c674">{ "THIẾU ẢNH" }</span> }
                } }
            </div>
            <div style="aspect-ratio: 16/9; background: #111; display: grid; place-items: center; border: 1px dashed #444; overflow: hidden">
                { if let Some(url) = scene.video_url.as_ref() {
                    html! { <video src={url.clone()} controls={true} preload="metadata" style="width: 100%; height: 100%" /> }
                } else {
                    html! { <span style="color: #e88">{ "THIẾU VIDEO" }</span> }
                } }
            </div>
            <p class="muted" style="margin: 0; max-height: 3em; overflow: hidden">{ scene.narration.clone() }</p>
            <div class="row wrap" style="gap: 8px; align-items: center">
                { if let Some(d) = scene.duration_seconds { html! { <span class="muted">{ format!("⏱ {d}s") }</span> } } else { html! {} } }
                { if !scene.image_prompt.is_empty() { html! { <CopyPromptButton label="Copy prompt ảnh" text={scene.image_prompt.clone()} /> } } else { html! {} } }
                { if !scene.video_prompt.is_empty() { html! { <CopyPromptButton label="Copy prompt video" text={scene.video_prompt.clone()} /> } } else { html! {} } }
            </div>
            { if !scene.image_prompt.is_empty() || !scene.video_prompt.is_empty() {
                html! {
                    <details>
                        <summary class="muted" style="cursor: pointer">{ "Xem prompt" }</summary>
                        { if !scene.image_prompt.is_empty() {
                            html! { <div><small class="muted">{ "PROMPT ẢNH" }</small><textarea readonly={true} style="width: 100%; min-height: 70px" value={scene.image_prompt.clone()} /></div> }
                        } else { html! {} } }
                        { if !scene.video_prompt.is_empty() {
                            html! { <div><small class="muted">{ "PROMPT VIDEO" }</small><textarea readonly={true} style="width: 100%; min-height: 70px" value={scene.video_prompt.clone()} /></div> }
                        } else { html! {} } }
                    </details>
                }
            } else { html! {} } }
            <div class="row wrap" style="gap: 8px; align-items: center">
                { if scene.image_missing { html! { <StoryboardUpload episode_id={episode_id.to_string()} scene_number={scene_number} role="output_image" label="Upload ảnh" on_done={on_upload_done.clone()} /> } } else { html! {} } }
                { if scene.video_missing { html! { <StoryboardUpload episode_id={episode_id.to_string()} scene_number={scene_number} role="output_video" label="Upload video" on_done={on_upload_done} /> } } else { html! {} } }
            </div>
            { if let Some(task) = active_task {
                html! {
                    <>
                        <StoryboardConfirm
                            episode_id={episode_id.to_string()}
                            task_id={task.task_id.clone()}
                            disabled={!task.missing.is_empty()}
                            on_done={on_changed.clone()}
                        />
                        { if !task.reason.is_empty() {
                            html! { <p class="job-error" style="margin: 0">{ task.reason.clone() }</p> }
                        } else { html! {} } }
                    </>
                }
            } else { html! {} } }
        </article>
    }
}

#[derive(Properties, PartialEq)]
struct StoryboardConfirmProps {
    episode_id: String,
    task_id: String,
    disabled: bool,
    on_done: Callback<()>,
}

/// Optional confirm for a manual task (AC-50): enabled only once the frame has
/// no missing artifacts; the human can also just do nothing (hold TTL resumes).
#[function_component(StoryboardConfirm)]
fn storyboard_confirm(props: &StoryboardConfirmProps) -> Html {
    let busy = use_state(|| false);
    let message = use_state(String::new);
    let path = format!(
        "episodes/{}/mode-a-manual/{}/confirm",
        props.episode_id, props.task_id
    );
    let on_click = {
        let busy = busy.clone();
        let message = message.clone();
        let on_done = props.on_done.clone();
        Callback::from(move |_: MouseEvent| {
            if *busy {
                return;
            }
            let busy = busy.clone();
            let message = message.clone();
            let on_done = on_done.clone();
            let path = path.clone();
            busy.set(true);
            message.set(String::new());
            spawn_local(async move {
                match post_empty_json::<serde_json::Value>(&path).await {
                    Ok(_) => on_done.emit(()),
                    Err(err) => message.set(format!("Xác nhận thất bại: {err}")),
                }
                busy.set(false);
            });
        })
    };
    html! {
        <div class="row wrap" style="gap: 6px; align-items: center">
            <button type="button" class="button primary" disabled={props.disabled || *busy} onclick={on_click}>
                { if *busy { "Đang xác nhận…" } else { "Xác nhận tiếp tục" } }
            </button>
            { if !message.is_empty() { html! { <small class="muted">{ (*message).clone() }</small> } } else { html! {} } }
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct StoryboardUploadProps {
    episode_id: String,
    scene_number: i64,
    role: &'static str,
    label: &'static str,
    on_done: Callback<()>,
}

#[function_component(StoryboardUpload)]
fn storyboard_upload(props: &StoryboardUploadProps) -> Html {
    let input_ref = use_node_ref();
    let busy = use_state(|| false);
    let message = use_state(String::new);
    let on_click = {
        let input_ref = input_ref.clone();
        let busy = busy.clone();
        let message = message.clone();
        let props_episode = props.episode_id.clone();
        let props_scene = props.scene_number;
        let props_role = props.role;
        let on_done = props.on_done.clone();
        Callback::from(move |_: MouseEvent| {
            let Some(input) = input_ref.cast::<HtmlInputElement>() else { return; };
            let Some(file) = input.files().and_then(|files| files.get(0)) else {
                message.set("Chọn file trước.".to_string());
                return;
            };
            let Ok(form) = FormData::new() else { return; };
            let _ = form.append_with_blob_and_filename("file", &file, &file.name());
            let _ = form.append_with_str("role", props_role);
            busy.set(true);
            let busy = busy.clone();
            let message = message.clone();
            let on_done = on_done.clone();
            let episode_id = props_episode.clone();
            let scene = props_scene;
            spawn_local(async move {
                // Ensure a manual task exists for this scene (STORYBOARD_VIEW_SPEC §2.2):
                // POST returns the existing task or creates one with scene prompts.
                let task_id = match post_json::<serde_json::Value, serde_json::Value>(
                    &format!("episodes/{episode_id}/mode-a-manual/scenes/{scene}"),
                    &serde_json::json!({}),
                )
                .await
                {
                    Ok(task) => task["id"].as_str().map(str::to_string),
                    Err(err) => {
                        message.set(format!("Không tạo được manual task: {err}"));
                        busy.set(false);
                        return;
                    }
                };
                let Some(task_id) = task_id else {
                    message.set("Manual task không có id.".to_string());
                    busy.set(false);
                    return;
                };
                let path = format!("episodes/{episode_id}/mode-a-manual/{task_id}/upload");
                let result = Request::post(&api_path(&path)).body(form).ok().map(|request| async move { request.send().await });
                match result {
                    Some(future) => match future.await {
                        Ok(response) => match parse_response::<serde_json::Value>(response).await {
                            Ok(_) => {
                                message.set("Đã upload.".to_string());
                                on_done.emit(());
                            }
                            Err(err) => message.set(err),
                        },
                        Err(err) => message.set(format!("Upload thất bại: {err}")),
                    },
                    None => message.set("Không tạo được request upload.".to_string()),
                }
                busy.set(false);
            });
        })
    };
    html! {
        <div class="row wrap" style="gap: 6px">
            <input ref={input_ref} type="file"
                accept={if props.role == "output_video" { "video/mp4,video/webm,video/quicktime" } else { "image/png,image/jpeg,image/webp" }} />
            <button type="button" class="button" disabled={*busy} onclick={on_click}>
                { if *busy { "Đang upload…" } else { props.label } }
            </button>
            { if !message.is_empty() { html! { <small class="muted">{ (*message).clone() }</small> } } else { html! {} } }
        </div>
    }
}

/// Copy synchronously inside the click handler via a temporary textarea.
/// Works on insecure origins (e.g. http://LAN-IP) where `navigator.clipboard`
/// is unavailable or GNU/Linux/Playwright rejects `writeText`.
fn copy_text_exec(text: &str) -> Option<bool> {
    let window = web_sys::window()?;
    let document = window.document()?;
    let body = document.body()?;
    let el = document.create_element("textarea").ok()?;
    let area = el.clone().dyn_into::<HtmlTextAreaElement>().ok()?;
    area.set_value(text);
    area.set_attribute("readonly", "").ok();
    area.set_attribute(
        "style",
        "position: fixed; top: -9999px; left: -9999px; opacity: 0;",
    )
    .ok();
    body.append_child(&el).ok()?;
    area.focus().ok();
    area.select();
    let doc_val: &wasm_bindgen::JsValue = document.unchecked_ref();
    let exec = js_sys::Reflect::get(doc_val, &wasm_bindgen::JsValue::from_str("execCommand"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    let ok = exec
        .and_then(|f| {
            f.call1(doc_val, &wasm_bindgen::JsValue::from_str("copy"))
                .ok()
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(false);
    body.remove_child(&el).ok();
    Some(ok)
}

fn try_clipboard_api(text: String, on_done: Callback<bool>) {
    let Some(window) = web_sys::window() else {
        on_done.emit(false);
        return;
    };
    let nav = window.navigator();
    let nav_val: &wasm_bindgen::JsValue = nav.unchecked_ref();
    let clip_val = js_sys::Reflect::get(nav_val, &wasm_bindgen::JsValue::from_str("clipboard"))
        .unwrap_or(wasm_bindgen::JsValue::UNDEFINED);
    if clip_val.is_undefined() || clip_val.is_null() {
        on_done.emit(false);
        return;
    }
    let Ok(clipboard) = clip_val.dyn_into::<web_sys::Clipboard>() else {
        on_done.emit(false);
        return;
    };
    let promise = clipboard.write_text(&text);
    spawn_local(async move {
        let ok = wasm_bindgen_futures::JsFuture::from(promise).await.is_ok();
        on_done.emit(ok);
    });
}

#[derive(Properties, PartialEq)]
pub struct CopyPromptButtonProps {
    pub label: &'static str,
    pub text: String,
    #[prop_or_default]
    pub primary: bool,
}

#[function_component(CopyPromptButton)]
pub fn copy_prompt_button(props: &CopyPromptButtonProps) -> Html {
    let feedback = use_state(|| None::<bool>);
    let on_click = {
        let text = props.text.clone();
        let feedback = feedback.clone();
        Callback::from(move |_: MouseEvent| {
            if copy_text_exec(&text) == Some(true) {
                feedback.set(Some(true));
                let fb = feedback.clone();
                gloo_timers::callback::Timeout::new(2000, move || fb.set(None)).forget();
            } else {
                let feedback_inner = feedback.clone();
                let on_done = Callback::from(move |ok: bool| {
                    feedback_inner.set(Some(ok));
                    if ok {
                        let fb = feedback_inner.clone();
                        gloo_timers::callback::Timeout::new(2000, move || fb.set(None)).forget();
                    }
                });
                try_clipboard_api(text.clone(), on_done);
            }
        })
    };
    let status_text = match *feedback {
        Some(true) => "Đã copy ✓",
        Some(false) => "Copy thất bại — chọn prompt & Ctrl+C",
        None => props.label,
    };
    let class = if props.primary { "button primary" } else { "button" };
    html! {
        <button {class} type="button" onclick={on_click}>
            { status_text }
        </button>
    }
}
