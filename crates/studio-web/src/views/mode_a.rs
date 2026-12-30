use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{FormData, HtmlFormElement};
use yew::prelude::*;

use crate::api::post_json;
use crate::components::ui::panel::{Field, Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge};
use crate::mode_a::{validate_create, ModeAStartedEpisode, MODE_A_CREATE_ENDPOINT};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct ModeACreatePayload {
    #[serde(default)]
    project_id: String,
    title: String,
    source_url: String,
    source_text: String,
}

fn form_string(form: &FormData, name: &str) -> String {
    form.get(name).as_string().unwrap_or_default()
}

/// True only for Mode A (`flow`) episodes.
pub fn is_mode_a_episode(mode: Option<&str>) -> bool {
    mode == Some("flow")
}

/// Link to `/review?episode=<id>` with the id percent-encoded (pure Rust so
/// the unit test runs natively).
pub fn review_episode_href(episode_id: &str) -> String {
    let mut out = String::from("/review?episode=");
    for byte in episode_id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[function_component(ModeAView)]
pub fn mode_a_view() -> Html {
    let busy = use_state(|| false);
    let error = use_state(String::new);
    let notice = use_state(String::new);
    // Poll the control payload so the episode list tracks pipeline progress
    // (status, blocked_reason) without a manual reload.
    let control = crate::api::use_resource::<crate::types::ControlPayload>(
        Some("control".to_string()),
        Some(30_000),
    );

    let submit_create = {
        let busy = busy.clone();
        let error = error.clone();
        let notice = notice.clone();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let Some(form) = event.target().and_then(|t| t.dyn_into::<HtmlFormElement>().ok()) else { return; };
            let Ok(data) = FormData::new_with_form(&form) else {
                error.set("Không đọc được biểu mẫu.".to_string());
                return;
            };
            let title = form_string(&data, "title");
            let source_text = form_string(&data, "source_text");
            let invalid = validate_create(&title, &source_text);
            if !invalid.is_empty() {
                error.set(invalid.to_string());
                return;
            }
            let payload = ModeACreatePayload {
                project_id: String::new(),
                title,
                source_url: form_string(&data, "source_url"),
                source_text,
            };
            busy.set(true);
            error.set(String::new());
            let busy = busy.clone();
            let error = error.clone();
            let notice = notice.clone();
            spawn_local(async move {
                match post_json::<_, ModeAStartedEpisode>(MODE_A_CREATE_ENDPOINT, &payload).await {
                    Ok(episode) => {
                        notice.set(format!("Đã tạo tập Mode A: {}", episode.title));
                    }
                    Err(message) => error.set(message),
                }
                busy.set(false);
            });
        })
    };

    let mut flow_episodes: Vec<&crate::types::EpisodeBrief> = control
        .data
        .as_ref()
        .map(|c| {
            c.episodes
                .iter()
                .filter(|ep| is_mode_a_episode(ep.production_mode.as_deref()))
                .collect()
        })
        .unwrap_or_default();
    flow_episodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let flow_count = flow_episodes.len();

    html! {
        <div class="workspace-stack">
            <Panel class_name="hero" aria_label="Tạo tập Mode A">
                <PanelHead eyebrow={Some(AttrValue::from("MODE A"))} title={html! { "Tạo tập bằng Mode A" }} />
                <p class="muted">{"Tập Mode A chạy tự động và tự chạy tiếp khi hết quota. Khi rảnh, bạn có thể mở Xem & Hậu kiểm để theo dõi tiến độ và upload ảnh/video tự làm cho scene còn thiếu."}</p>
                <form class="form" onsubmit={submit_create}>
                    <Field label="Tiêu đề tập"><input name="title" required={true} maxlength="200" placeholder="Tiêu đề horror episode" /></Field>
                    <Field label="URL nguồn (tuỳ chọn)"><input name="source_url" maxlength="2000" /></Field>
                    <Field label="Nội dung truyện"><textarea name="source_text" required={true} maxlength="100000" placeholder="Dán nội dung truyện hoặc brief episode" /></Field>
                    <button type="submit" class="button primary" disabled={*busy}>{ if *busy { "Đang tạo tập…" } else { "Tạo tập bằng Mode A" } }</button>
                </form>
            </Panel>

            <ErrorNote message={(*error).clone()} />
            { if !notice.is_empty() { html! { <p class="notice" role="status">{ (*notice).clone() }</p> } } else { html! {} } }

            <Panel class_name="block" aria_label="Danh sách tập Mode A">
                <PanelHead
                    eyebrow={Some(AttrValue::from("MODE A · EPISODES"))}
                    title={html! { { format!("Các tập Mode A ({flow_count})") }} }
                />
                { if flow_episodes.is_empty() {
                    html! { <EmptyState title="Chưa có tập Mode A nào" reason={Some("Tạo tập mới ở trên — danh sách tự cập nhật theo tiến độ pipeline.".to_string())} /> }
                } else {
                    html! { <div class="workspace-stack">{
                        for flow_episodes.iter().map(|ep| {
                            let blocked = !ep.blocked_reason.is_empty();
                            html! {
                                <article key={ep.id.clone()} class="card" style="display: grid; gap: 8px">
                                    <div class="row wrap" style="justify-content: space-between; align-items: center">
                                        <strong>{ ep.title.clone() }</strong>
                                        <StateBadge tone={
                                            if blocked { crate::format::Tone::Bad }
                                            else if ep.status.contains("review") { crate::format::Tone::Warn }
                                            else if ep.status == "published" || ep.status == "final_approved" { crate::format::Tone::Ok }
                                            else { crate::format::Tone::Idle }
                                        }>{ ep.status.clone() }</StateBadge>
                                    </div>
                                    <p class="muted">{
                                        format!("Cập nhật {} · {} scene{}{}",
                                            ep.updated_at, ep.scene_count,
                                            if ep.cost_total > 0.0 { format!(" · chi phí {:.2}", ep.cost_total) } else { String::new() },
                                            if let Some(url) = ep.master_video_url.as_deref().filter(|s| !s.is_empty()) { format!(" · master: {url}") } else { String::new() })
                                    }</p>
                                    { if blocked { html! { <p class="job-error">{
                                        if crate::format::is_quota_wait_reason(&ep.blocked_reason) {
                                            crate::format::format_blocked_reason(&ep.blocked_reason)
                                        } else {
                                            format!("Bị chặn: {}", ep.blocked_reason)
                                        }
                                    }</p> } } else { html! {} } }
                                    <div class="row wrap" style="gap: 8px">
                                        <a href={review_episode_href(&ep.id)} class="button primary">{ "Mở xem & Hậu kiểm" }</a>
                                    </div>
                                </article>
                            }
                        })
                    }</div> }
                }}
            </Panel>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_href_keeps_uuid_and_encodes_special_chars() {
        assert_eq!(
            review_episode_href("666382b2-d95e-4ff6-9203-16bf25474900"),
            "/review?episode=666382b2-d95e-4ff6-9203-16bf25474900"
        );
        assert_eq!(
            review_episode_href("a?b&c=d/e f"),
            "/review?episode=a%3Fb%26c%3Dd%2Fe%20f"
        );
    }

    #[test]
    fn only_flow_is_mode_a() {
        assert!(is_mode_a_episode(Some("flow")));
        assert!(!is_mode_a_episode(Some("code")));
        assert!(!is_mode_a_episode(Some("gemini")));
        assert!(!is_mode_a_episode(Some("FLOW")));
        assert!(!is_mode_a_episode(None));
    }
}
