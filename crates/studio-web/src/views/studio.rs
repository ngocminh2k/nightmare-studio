use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{
    Element, EventSource, HtmlSelectElement, HtmlTextAreaElement, KeyboardEvent, MessageEvent,
};
use yew::prelude::*;

use crate::acp::{
    compute_mode_b_steps, derive_subagent_statuses, AcpEvent, AcpHealth, AcpSession,
    ApprovalPolicy, EpisodeBatch, ModeBOverview, SUBAGENT_ROLES,
};
use crate::api::{api_path, delete_json, post_empty_json, post_json, use_resource};
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge, StatusBadge};
use crate::format::Tone;
use crate::types::{ControlPayload, EpisodeBrief};

const ACP_EVENT_TYPES: &[&str] = &[
    "session.ready",
    "turn.started",
    "message.delta",
    "thought.delta",
    "plan.updated",
    "subagent.update",
    "tool.call",
    "tool.update",
    "permission.requested",
    "permission.resolved",
    "turn.completed",
    "session.error",
    "session.closed",
];

const QUICK_SINGLE_EPISODE_PROMPT: &str = "Sản xuất 1 tập Mode B (Agent Runtime) hoàn chỉnh theo quy trình Mode C: tự chọn chủ đề, narrator (beats + script) → director (storyboard + cast) → acting-director (acting + sfx_plan) → narrator (story_tts_markup) → artist (art_set Nano Banana 3 + templates + specs) → Studio (Story TTS + HyperFrames + SFX/BGM assemble) → qc → channel-manager + artist (SEO + Thumbnail A/B) → publisher.";
const QUICK_BATCH_TEN_PROMPT: &str = "Tạo batch 10 tập Mode B (Agent Runtime) bằng create_episode_batch (series_mode='serialized'), rồi xử lý tuần tự từng tập qua các subagent Antigravity và tái dùng tối đa Art Set từ thư viện.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeftTab {
    Overview,
    CastActing,
    ArtSet,
    SpecsJobs,
    QcPack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatRole {
    User,
    Orchestrator,
    Tool,
    Thought,
    System,
}

impl ChatRole {
    fn class_suffix(self) -> &'static str {
        match self {
            ChatRole::User => "user",
            ChatRole::Orchestrator => "orchestrator",
            ChatRole::Tool => "tool",
            ChatRole::Thought => "thought",
            ChatRole::System => "system",
        }
    }

    fn label(self) -> &'static str {
        match self {
            ChatRole::User => "Bạn",
            ChatRole::Orchestrator => "Orchestrator",
            ChatRole::Tool => "Hoạt động",
            ChatRole::Thought => "Suy nghĩ Orchestrator",
            ChatRole::System => "Hệ thống",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChatEntry {
    id: String,
    role: ChatRole,
    text: String,
    meta: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PermissionOption {
    option_id: String,
    label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingPermission {
    request_id: String,
    title: String,
    kind: String,
    options: Vec<PermissionOption>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct BatchesResponse {
    batches: Vec<EpisodeBatch>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct SessionEnvelope {
    session: AcpSession,
}

#[derive(Serialize)]
struct CreateSessionBody {
    project_id: Option<String>,
    episode_id: Option<String>,
    title: String,
    approval_policy: ApprovalPolicy,
}

#[derive(Serialize)]
struct PromptBody {
    text: String,
    include_context: bool,
}

#[derive(Serialize)]
struct PermissionBody {
    request_id: String,
    decision: String,
}

struct ActiveAcpStream {
    source: EventSource,
    listener: Closure<dyn FnMut(MessageEvent)>,
}

impl ActiveAcpStream {
    fn close(self) {
        let func = self.listener.as_ref().unchecked_ref();
        for event_type in ACP_EVENT_TYPES {
            let _ = self
                .source
                .remove_event_listener_with_callback(event_type, func);
        }
        self.source.close();
        drop(self.listener);
    }
}

fn disconnect_stream(slot: &Rc<RefCell<Option<ActiveAcpStream>>>) {
    if let Some(active) = slot.borrow_mut().take() {
        active.close();
    }
}

fn value_to_display(value: Option<&Value>, fallback: &str) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Null) | None => fallback.to_string(),
        Some(other) => other.to_string(),
    }
}

fn parse_approval_policy(raw: &str) -> ApprovalPolicy {
    match raw {
        "full_auto" => ApprovalPolicy::FullAuto,
        "strict" => ApprovalPolicy::Strict,
        _ => ApprovalPolicy::TrustedStudio,
    }
}

fn pick_effective_episode_id(selected: &str, episodes: &[EpisodeBrief]) -> String {
    if !selected.is_empty() && episodes.iter().any(|ep| ep.id == selected) {
        return selected.to_string();
    }
    if let Some(mode_b) = episodes
        .iter()
        .find(|ep| ep.production_mode.as_deref() == Some("code"))
    {
        return mode_b.id.clone();
    }
    episodes.first().map(|ep| ep.id.clone()).unwrap_or_default()
}

fn parse_permission_options(value: Option<&Value>) -> Vec<PermissionOption> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let option_id = value_to_display(obj.get("optionId").or_else(|| obj.get("id")), "");
            let label = value_to_display(obj.get("name").or_else(|| obj.get("kind")), &option_id);
            Some(PermissionOption { option_id, label })
        })
        .collect()
}

fn push_delta(entries: &mut Vec<ChatEntry>, seq: i64, role: ChatRole, turn_id: &str, chunk: &str) {
    if let Some(prev) = entries.last_mut() {
        if prev.role == role && prev.meta == turn_id {
            prev.text.push_str(chunk);
            return;
        }
    }
    entries.push(ChatEntry {
        id: format!("ev_{seq}"),
        role,
        text: chunk.to_string(),
        meta: turn_id.to_string(),
    });
}

fn build_chat_entries(events: &[AcpEvent]) -> (Vec<ChatEntry>, Option<PendingPermission>) {
    let resolved_perms: HashSet<String> = events
        .iter()
        .filter(|ev| ev.event_type == "permission.resolved")
        .map(|ev| value_to_display(ev.payload.get("request_id"), ""))
        .filter(|id| !id.is_empty())
        .collect();

    let mut entries = Vec::new();
    let mut latest_pending: Option<PendingPermission> = None;

    for ev in events {
        match ev.event_type.as_str() {
            "turn.started" => entries.push(ChatEntry {
                id: format!("ev_{}", ev.seq),
                role: ChatRole::User,
                text: value_to_display(ev.payload.get("user_text"), ""),
                meta: String::new(),
            }),
            "message.delta" => {
                let chunk = value_to_display(ev.payload.get("chunk"), "");
                push_delta(
                    &mut entries,
                    ev.seq,
                    ChatRole::Orchestrator,
                    &ev.turn_id,
                    &chunk,
                );
            }
            "thought.delta" => {
                let chunk = value_to_display(ev.payload.get("chunk"), "");
                push_delta(&mut entries, ev.seq, ChatRole::Thought, &ev.turn_id, &chunk);
            }
            "subagent.update" => {
                let role = value_to_display(ev.payload.get("role"), "subagent");
                let summary = value_to_display(
                    ev.payload
                        .get("summary")
                        .or_else(|| ev.payload.get("status")),
                    "running",
                );
                entries.push(ChatEntry {
                    id: format!("ev_{}", ev.seq),
                    role: ChatRole::Tool,
                    text: format!("Subagent [{role}] — {summary}"),
                    meta: value_to_display(ev.payload.get("status"), ""),
                });
            }
            "tool.call" => {
                let name = value_to_display(ev.payload.get("name"), "tool");
                entries.push(ChatEntry {
                    id: format!("ev_{}", ev.seq),
                    role: ChatRole::Tool,
                    text: format!("MCP/Tool: {name}"),
                    meta: value_to_display(ev.payload.get("status"), ""),
                });
            }
            "session.error" => {
                let msg = value_to_display(ev.payload.get("message"), "unknown error");
                entries.push(ChatEntry {
                    id: format!("ev_{}", ev.seq),
                    role: ChatRole::System,
                    text: format!("Lỗi ACP: {msg}"),
                    meta: String::new(),
                });
            }
            "permission.requested" => {
                let req_id = value_to_display(ev.payload.get("request_id"), "");
                if !req_id.is_empty() && !resolved_perms.contains(&req_id) {
                    latest_pending = Some(PendingPermission {
                        request_id: req_id,
                        title: value_to_display(ev.payload.get("title"), "Yêu cầu phê duyệt"),
                        kind: value_to_display(ev.payload.get("kind"), "other"),
                        options: parse_permission_options(ev.payload.get("options")),
                    });
                }
            }
            _ => {}
        }
    }

    (entries, latest_pending)
}

fn is_library_asset(meta: Option<&HashMap<String, Value>>) -> bool {
    let Some(m) = meta else {
        return false;
    };
    if m.get("source").and_then(Value::as_str) == Some("library") {
        return true;
    }
    m.get("library_path")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

fn is_session_live(session: Option<&AcpSession>) -> bool {
    session.is_some_and(|s| s.live.unwrap_or(false) && s.status != "closed")
}

struct AcpStreamCallbacks {
    events_state: UseStateHandle<Vec<AcpEvent>>,
    events_buf: Rc<RefCell<Vec<AcpEvent>>>,
    session_state: UseStateHandle<Option<AcpSession>>,
    session_ref: Rc<RefCell<Option<AcpSession>>>,
    busy: UseStateHandle<bool>,
    overview_refresh: Callback<()>,
    control_refresh: Callback<()>,
    batches_refresh: Callback<()>,
}

fn open_acp_stream(
    session_id: &str,
    stream_slot: &Rc<RefCell<Option<ActiveAcpStream>>>,
    cb: AcpStreamCallbacks,
) {
    disconnect_stream(stream_slot);
    let url = api_path(&format!("acp/sessions/{session_id}/events"));
    let Ok(source) = EventSource::new(&url) else {
        return;
    };

    let listener = Closure::<dyn FnMut(MessageEvent)>::new(move |evt: MessageEvent| {
        let Some(raw) = evt.data().as_string() else {
            return;
        };
        let Ok(parsed) = serde_json::from_str::<AcpEvent>(&raw) else {
            return;
        };
        let should_refresh = matches!(
            parsed.event_type.as_str(),
            "turn.completed" | "session.error" | "session.closed"
        );
        let is_closed = parsed.event_type == "session.closed";

        let next_events = {
            let mut buf = cb.events_buf.borrow_mut();
            if buf.iter().any(|existing| existing.seq == parsed.seq) {
                None
            } else {
                buf.push(parsed);
                Some(buf.clone())
            }
        };
        if let Some(updated) = next_events {
            cb.events_state.set(updated);
        }

        if is_closed {
            let closed_session = {
                let mut guard = cb.session_ref.borrow_mut();
                if let Some(ref mut active) = *guard {
                    active.live = Some(false);
                    active.status = "closed".to_string();
                }
                guard.clone()
            };
            cb.session_state.set(closed_session);
        }

        if should_refresh {
            cb.busy.set(false);
            cb.overview_refresh.emit(());
            cb.control_refresh.emit(());
            cb.batches_refresh.emit(());
        }
    });

    let func = listener.as_ref().unchecked_ref();
    for event_type in ACP_EVENT_TYPES {
        let _ = source.add_event_listener_with_callback(event_type, func);
    }
    *stream_slot.borrow_mut() = Some(ActiveAcpStream { source, listener });
}

fn render_overview_tab(
    overview: Option<&ModeBOverview>,
    batches: &[EpisodeBatch],
    on_continue_batch: &Callback<String>,
) -> Html {
    html! {
        <div class="studio-stack">
            { if let Some(ov) = overview {
                html! {
                    <div class="studio-metrics">
                        <div class="metric-card">
                            <span class="muted">{ "Scenes" }</span>
                            <strong>{ ov.episode.scene_count }</strong>
                        </div>
                        <div class="metric-card">
                            <span class="muted">{ "Assets" }</span>
                            <strong>{ ov.assets.len() }</strong>
                        </div>
                        <div class="metric-card">
                            <span class="muted">{ "Specs" }</span>
                            <strong>{ ov.specs_count }</strong>
                        </div>
                        <div class="metric-card">
                            <span class="muted">{ "Clips MP4" }</span>
                            <strong>{ ov.episode.clips_ready }</strong>
                        </div>
                    </div>
                }
            } else {
                html! {
                    <EmptyState
                        title="Chưa có tập Mode B được chọn"
                        reason={Some("Bấm nút Chạy 1 tập Agent Runtime hoặc Tạo lô 10 tập ở khung Orchestrator bên phải.".to_string())}
                    />
                }
            }}

            { if !batches.is_empty() {
                html! {
                    <div class="studio-subblock">
                        <h3>{ "Hàng đợi Batch nhiều tập" }</h3>
                        { for batches.iter().map(|b| {
                            let batch_id = b.id.clone();
                            let cb = on_continue_batch.clone();
                            let onclick = Callback::from(move |_: MouseEvent| {
                                cb.emit(format!(
                                    "Kiểm tra tiến độ batch {batch_id} qua get_batch_progress và tiếp tục sản xuất tập kế tiếp."
                                ));
                            });
                            html! {
                                <div key={b.id.clone()} class="studio-row-card">
                                    <div>
                                        <strong>{ &b.name }</strong>
                                        <div class="muted">
                                            { format!("{} tập · mode={} · {}", b.episode_ids.len(), b.production_mode, b.series_mode) }
                                        </div>
                                    </div>
                                    <button type="button" class="btn-ghost" onclick={onclick}>
                                        { "Tiếp tục batch" }
                                    </button>
                                </div>
                            }
                        })}
                    </div>
                }
            } else {
                html! {}
            }}
        </div>
    }
}

fn render_cast_acting_tab(overview: Option<&ModeBOverview>) -> Html {
    let cast = overview.map(|o| o.cast.as_slice()).unwrap_or(&[]);
    let acting = overview
        .and_then(|o| o.acting.scenes.as_deref())
        .unwrap_or(&[]);
    html! {
        <div class="studio-stack">
            <h3>{ format!("Episode Cast ({})", cast.len()) }</h3>
            { if cast.is_empty() {
                html! { <p class="muted">{ "Director chưa nộp episode cast." }</p> }
            } else {
                html! {
                    <>
                        { for cast.iter().map(|c| {
                            let role = c.role.as_deref().unwrap_or("character");
                            let origin = if c.reused_from_roster.unwrap_or(false) {
                                "· Roster cố định"
                            } else {
                                "· Mới"
                            };
                            html! {
                                <div key={c.name.clone()} class="studio-row-card">
                                    <div>
                                        <strong>{ &c.name }</strong>
                                        { " " }
                                        <span class="muted">{ format!("[{role}] {origin}") }</span>
                                        { if let Some(aliases) = c.aliases.as_ref().filter(|a| !a.is_empty()) {
                                            html! { <div class="muted">{ format!("Aliases: {}", aliases.join(", ")) }</div> }
                                        } else {
                                            html! {}
                                        }}
                                    </div>
                                </div>
                            }
                        })}
                    </>
                }
            }}

            <h3>{ format!("Acting Direction ({} scenes)", acting.len()) }</h3>
            { if acting.is_empty() {
                html! { <p class="muted">{ "Acting Director chưa nộp kế hoạch rig/chuyển động." }</p> }
            } else {
                html! {
                    <>
                        { for acting.iter().take(20).enumerate().map(|(idx, row)| {
                            let scene_num = value_to_display(row.get("scene_number"), &(idx + 1).to_string());
                            let rig_mode = value_to_display(row.get("rig_mode"), "none");
                            let subject = value_to_display(row.get("subject_type"), "human");
                            let prop = row.get("required_action_asset").filter(|v| !v.is_null()).map(|v| value_to_display(Some(v), ""));
                            html! {
                                <div key={idx} class="studio-row-card">
                                    <div>
                                        <strong>{ format!("Scene #{scene_num}") }</strong>
                                        { " · " }
                                        <code>{ rig_mode }</code>
                                        { format!(" ({subject})") }
                                        { if let Some(p) = prop.filter(|s| !s.is_empty()) {
                                            html! { <div class="muted">{ format!("Đạo cụ: {p}") }</div> }
                                        } else {
                                            html! {}
                                        }}
                                    </div>
                                </div>
                            }
                        })}
                    </>
                }
            }}
        </div>
    }
}

fn render_art_set_tab(overview: Option<&ModeBOverview>) -> Html {
    let assets = overview.map(|o| o.assets.as_slice()).unwrap_or(&[]);
    html! {
        <div class="art-grid">
            { if assets.is_empty() {
                html! {
                    <EmptyState
                        title="Chưa có Art Set"
                        reason={Some("Artist sẽ gọi get_art_set_plan, tái dùng ảnh thư viện và nộp PNG RGBA qua MCP.".to_string())}
                    />
                }
            } else {
                html! {
                    <>
                        { for assets.iter().map(|asset| {
                            let source_label = if is_library_asset(asset.metadata.as_ref()) {
                                "Thư viện tái dùng"
                            } else {
                                "Mới sinh"
                            };
                            html! {
                                <div key={asset.id.clone()} class="art-card">
                                    <div class="art-checker">
                                        <span class="muted">{ &asset.kind }</span>
                                    </div>
                                    <div class="art-meta">
                                        <strong>{ &asset.label }</strong>
                                        <span class="muted">{ source_label }</span>
                                    </div>
                                </div>
                            }
                        })}
                    </>
                }
            }}
        </div>
    }
}

fn render_specs_jobs_tab(overview: Option<&ModeBOverview>) -> Html {
    let jobs = overview.map(|o| o.jobs.as_slice()).unwrap_or(&[]);
    let specs_count = overview.map(|o| o.specs_count).unwrap_or(0);
    let specs = overview.map(|o| o.specs_sample.as_slice()).unwrap_or(&[]);
    html! {
        <div class="studio-stack">
            <h3>{ format!("Jobs Studio ({})", jobs.len()) }</h3>
            { if jobs.is_empty() {
                html! { <p class="muted">{ "Chưa có job cơ học (render/audio/assemble)." }</p> }
            } else {
                html! {
                    <>
                        { for jobs.iter().map(|job| html! {
                            <div key={job.id.clone()} class="studio-row-card">
                                <div>
                                    <strong>{ &job.kind }</strong>
                                    { " · " }
                                    <code>{ &job.status }</code>
                                    { if let Some(err) = job.error.as_deref().filter(|s| !s.is_empty()) {
                                        html! { <div class="error-text">{ err }</div> }
                                    } else {
                                        html! {}
                                    }}
                                </div>
                            </div>
                        })}
                    </>
                }
            }}

            <h3>{ format!("Scene Specs ({specs_count})") }</h3>
            { for specs.iter().map(|s| {
                let tmpl = s.template.as_deref().filter(|t| !t.is_empty()).unwrap_or("comic_scene_v2.html");
                html! {
                    <div key={s.scene_number} class="studio-row-card">
                        <span>
                            { format!("Scene #{} → ", s.scene_number) }
                            <code>{ tmpl }</code>
                        </span>
                    </div>
                }
            })}
        </div>
    }
}

fn render_qc_pack_tab(overview: Option<&ModeBOverview>) -> Html {
    html! {
        <div class="studio-stack">
            <h3>{ "QC Verdict" }</h3>
            { if let Some(qc) = overview.and_then(|o| o.qc_verdict.as_ref()) {
                let verdict = qc.verdict.as_deref().unwrap_or("—");
                let score = qc.overall.map(|n| format!("{n}")).unwrap_or_else(|| "—".to_string());
                html! {
                    <div class="studio-row-card">
                        <div>
                            <strong>{ format!("Verdict: {verdict}") }</strong>
                            { format!(" · Điểm: {score}") }
                        </div>
                    </div>
                }
            } else {
                html! { <p class="muted">{ "QC Agent chưa chấm tập này." }</p> }
            }}

            <h3>{ "Packaging & Lịch đăng" }</h3>
            { if let Some(pkg) = overview.and_then(|o| o.package.as_ref()) {
                let title = pkg.title.as_deref().filter(|s| !s.is_empty()).unwrap_or("(chưa có tiêu đề)");
                let status = pkg.publish_status.as_deref().unwrap_or("—");
                let sched = pkg.scheduled_for.as_deref().filter(|s| !s.is_empty());
                html! {
                    <div class="studio-row-card">
                        <div>
                            <strong>{ title }</strong>
                            <div class="muted">
                                { format!("Trạng thái: {status}") }
                                { sched.map(|s| format!(" · Lịch: {s}")).unwrap_or_default() }
                            </div>
                        </div>
                    </div>
                }
            } else {
                html! { <p class="muted">{ "Channel Manager & Publisher chưa đóng gói tập này." }</p> }
            }}
        </div>
    }
}

/// Mode B v2 Split-View Workspace (`/studio`): single Orchestrator ACP chat + live studio artifacts.
#[function_component(StudioView)]
pub fn studio_view() -> Html {
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(6_000));
    let acp_health = use_resource::<AcpHealth>(Some("acp/health".to_string()), Some(15_000));
    let batches = use_resource::<BatchesResponse>(Some("batches".to_string()), Some(10_000));

    let episode_id = use_state(String::new);
    let left_tab = use_state(|| LeftTab::Overview);
    let approval_policy = use_state(|| ApprovalPolicy::TrustedStudio);

    let episodes = control
        .data
        .as_ref()
        .map(|d| d.episodes.as_slice())
        .unwrap_or(&[]);
    let effective_episode_id = pick_effective_episode_id(&episode_id, episodes);

    let overview_path = if effective_episode_id.is_empty() {
        None
    } else {
        Some(format!("episodes/{effective_episode_id}/mode-b-overview"))
    };
    let overview = use_resource::<ModeBOverview>(overview_path, Some(4_000));

    let session = use_state(|| None::<AcpSession>);
    let session_ref = use_mut_ref(|| None::<AcpSession>);
    let events = use_state(Vec::<AcpEvent>::new);
    let events_buf = use_mut_ref(Vec::<AcpEvent>::new);
    let prompt_text = use_state(String::new);
    let busy = use_state(|| false);
    let error = use_state(String::new);
    let stream_slot = use_mut_ref(|| None::<ActiveAcpStream>);
    let chat_bottom_ref = use_node_ref();

    {
        let stream_slot = stream_slot.clone();
        use_effect_with((), move |()| move || disconnect_stream(&stream_slot));
    }

    {
        let chat_bottom_ref = chat_bottom_ref.clone();
        use_effect_with(events.len(), move |_| {
            if let Some(el) = chat_bottom_ref.cast::<Element>() {
                el.scroll_into_view();
            }
            || {}
        });
    }

    let send_message = {
        let episodes_owned = episodes.to_vec();
        let effective_episode_id = effective_episode_id.clone();
        let approval_policy = *approval_policy;
        let session = session.clone();
        let session_ref = session_ref.clone();
        let events = events.clone();
        let events_buf = events_buf.clone();
        let prompt_text = prompt_text.clone();
        let busy = busy.clone();
        let error = error.clone();
        let stream_slot = stream_slot.clone();
        let overview_refresh = overview.refresh.clone();
        let control_refresh = control.refresh.clone();
        let batches_refresh = batches.refresh.clone();
        Callback::from(move |raw_text: String| {
            let cleaned = raw_text.trim().to_string();
            if cleaned.is_empty() {
                return;
            }
            error.set(String::new());
            busy.set(true);

            let selected_ep = episodes_owned
                .iter()
                .find(|e| e.id == effective_episode_id)
                .cloned();
            let ep_id = if effective_episode_id.is_empty() {
                None
            } else {
                Some(effective_episode_id.clone())
            };
            let session = session.clone();
            let session_ref = session_ref.clone();
            let events = events.clone();
            let events_buf = events_buf.clone();
            let prompt_text = prompt_text.clone();
            let busy = busy.clone();
            let error = error.clone();
            let stream_slot = stream_slot.clone();
            let overview_refresh = overview_refresh.clone();
            let control_refresh = control_refresh.clone();
            let batches_refresh = batches_refresh.clone();

            spawn_local(async move {
                let existing = session_ref.borrow().clone();
                let active = if is_session_live(existing.as_ref()) {
                    existing
                } else {
                    let body = CreateSessionBody {
                        project_id: selected_ep.as_ref().map(|e| e.project_id.clone()),
                        episode_id: ep_id,
                        title: selected_ep
                            .as_ref()
                            .map(|e| format!("Orchestrator — {}", e.title))
                            .unwrap_or_else(|| "Orchestrator — Mode B v2".to_string()),
                        approval_policy,
                    };
                    match post_json::<_, SessionEnvelope>("acp/sessions", &body).await {
                        Ok(created) => {
                            let new_session = created.session;
                            *session_ref.borrow_mut() = Some(new_session.clone());
                            session.set(Some(new_session.clone()));
                            events_buf.borrow_mut().clear();
                            events.set(Vec::new());
                            open_acp_stream(
                                &new_session.id,
                                &stream_slot,
                                AcpStreamCallbacks {
                                    events_state: events.clone(),
                                    events_buf: events_buf.clone(),
                                    session_state: session.clone(),
                                    session_ref: session_ref.clone(),
                                    busy: busy.clone(),
                                    overview_refresh,
                                    control_refresh,
                                    batches_refresh,
                                },
                            );
                            Some(new_session)
                        }
                        Err(msg) => {
                            error.set(if msg.is_empty() {
                                "Không gửi được lệnh tới Orchestrator (agy acp)".to_string()
                            } else {
                                msg
                            });
                            busy.set(false);
                            return;
                        }
                    }
                };

                let Some(active_session) = active else {
                    busy.set(false);
                    return;
                };
                let body = PromptBody {
                    text: cleaned,
                    include_context: true,
                };
                match post_json::<_, Value>(
                    &format!("acp/sessions/{}/prompt", active_session.id),
                    &body,
                )
                .await
                {
                    Ok(_) => prompt_text.set(String::new()),
                    Err(msg) => {
                        error.set(if msg.is_empty() {
                            "Không gửi được lệnh tới Orchestrator (agy acp)".to_string()
                        } else {
                            msg
                        });
                        busy.set(false);
                    }
                }
            });
        })
    };

    let on_select_episode = {
        let episode_id = episode_id.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                episode_id.set(sel.value());
            }
        })
    };

    let on_select_policy = {
        let approval_policy = approval_policy.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                approval_policy.set(parse_approval_policy(&sel.value()));
            }
        })
    };

    let on_close_session = {
        let session = session.clone();
        let session_ref = session_ref.clone();
        let busy = busy.clone();
        let stream_slot = stream_slot.clone();
        Callback::from(move |_: MouseEvent| {
            let current = session_ref.borrow().clone();
            let Some(active) = current else {
                return;
            };
            disconnect_stream(&stream_slot);
            let session = session.clone();
            let session_ref = session_ref.clone();
            let busy = busy.clone();
            spawn_local(async move {
                let _ = delete_json::<Value>(&format!("acp/sessions/{}", active.id)).await;
                *session_ref.borrow_mut() = None;
                session.set(None);
                busy.set(false);
            });
        })
    };

    let on_cancel_turn = {
        let session_ref = session_ref.clone();
        let busy = busy.clone();
        let error = error.clone();
        Callback::from(move |_: MouseEvent| {
            let Some(active) = session_ref.borrow().clone() else {
                return;
            };
            let busy = busy.clone();
            let error = error.clone();
            spawn_local(async move {
                match post_empty_json::<Value>(&format!("acp/sessions/{}/cancel", active.id)).await
                {
                    Ok(_) => busy.set(false),
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không thể hủy lượt đang chạy".to_string()
                    } else {
                        msg
                    }),
                }
            });
        })
    };

    let reply_permission = {
        let session_ref = session_ref.clone();
        let error = error.clone();
        Callback::from(move |(request_id, decision): (String, &'static str)| {
            let Some(active) = session_ref.borrow().clone() else {
                return;
            };
            let error = error.clone();
            spawn_local(async move {
                let body = PermissionBody {
                    request_id,
                    decision: decision.to_string(),
                };
                if let Err(msg) =
                    post_json::<_, Value>(&format!("acp/sessions/{}/permission", active.id), &body)
                        .await
                {
                    error.set(if msg.is_empty() {
                        "Không gửi được phản hồi permission".to_string()
                    } else {
                        msg
                    });
                }
            });
        })
    };

    let on_prompt_input = {
        let prompt_text = prompt_text.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(area) = e.target_dyn_into::<HtmlTextAreaElement>() {
                prompt_text.set(area.value());
            }
        })
    };

    let on_submit = {
        let send_message = send_message.clone();
        let prompt_text = prompt_text.clone();
        Callback::from(move |e: SubmitEvent| {
            e.prevent_default();
            send_message.emit((*prompt_text).clone());
        })
    };

    let on_keydown = {
        let send_message = send_message.clone();
        let prompt_text = prompt_text.clone();
        Callback::from(move |e: KeyboardEvent| {
            if e.key() == "Enter" && !e.shift_key() {
                e.prevent_default();
                send_message.emit((*prompt_text).clone());
            }
        })
    };

    let on_quick_single = {
        let send_message = send_message.clone();
        Callback::from(move |_: MouseEvent| {
            send_message.emit(QUICK_SINGLE_EPISODE_PROMPT.to_string())
        })
    };
    let on_quick_batch = {
        let send_message = send_message.clone();
        Callback::from(move |_: MouseEvent| send_message.emit(QUICK_BATCH_TEN_PROMPT.to_string()))
    };

    let steps = compute_mode_b_steps(overview.data.as_ref());
    let subagent_statuses = derive_subagent_statuses(&events);
    let (entries, pending_permission) = build_chat_entries(&events);
    let live = is_session_live((*session).as_ref());
    let batch_list = batches
        .data
        .as_ref()
        .map(|b| b.batches.as_slice())
        .unwrap_or(&[]);

    let combined_error = if !error.is_empty() {
        (*error).clone()
    } else if !control.error.is_empty() {
        control.error.clone()
    } else {
        acp_health.error.clone()
    };

    let agy_ready = acp_health.data.as_ref().is_some_and(|h| h.agy_installed);
    let agy_agents = acp_health
        .data
        .as_ref()
        .map(|h| h.agents_discovered.len())
        .unwrap_or(0);

    let tabs = [
        (LeftTab::Overview, "Tổng quan & Batch".to_string()),
        (
            LeftTab::CastActing,
            format!(
                "Cast ({}) & Acting",
                overview.data.as_ref().map(|o| o.cast.len()).unwrap_or(0)
            ),
        ),
        (
            LeftTab::ArtSet,
            format!(
                "Art Set ({})",
                overview.data.as_ref().map(|o| o.assets.len()).unwrap_or(0)
            ),
        ),
        (
            LeftTab::SpecsJobs,
            format!(
                "Specs ({}) & Jobs",
                overview.data.as_ref().map(|o| o.specs_count).unwrap_or(0)
            ),
        ),
        (LeftTab::QcPack, "QC & Packaging".to_string()),
    ];

    html! {
        <div class="studio-page">
            <ErrorNote message={combined_error} />

            <div class="studio-topbar">
                <div class="studio-topbar-group">
                    <label for="studio-ep-select" class="muted">{ "Tập đang xem:" }</label>
                    <select
                        id="studio-ep-select"
                        value={effective_episode_id.clone()}
                        onchange={on_select_episode}
                    >
                        { if episodes.is_empty() {
                            html! { <option value="">{ "(Chưa có tập — giao Orchestrator tạo mới)" }</option> }
                        } else {
                            html! {}
                        }}
                        { for episodes.iter().map(|ep| {
                            let mode = ep.production_mode.as_deref().unwrap_or("flow");
                            html! {
                                <option
                                    key={ep.id.clone()}
                                    value={ep.id.clone()}
                                    selected={ep.id == effective_episode_id}
                                >
                                    { format!("{} [{}] · {}", ep.title, mode, ep.status) }
                                </option>
                            }
                        })}
                    </select>
                </div>

                <div class="studio-topbar-group">
                    <label for="studio-policy-select" class="muted">{ "Quyền agy:" }</label>
                    <select
                        id="studio-policy-select"
                        value={approval_policy.as_str()}
                        onchange={on_select_policy}
                        disabled={live}
                        title="Cấu hình 1 lần — Trusted Studio tự duyệt toàn bộ MCP nightmare-studio, subagent và templates/mode_b"
                    >
                        <option value="trusted_studio" selected={*approval_policy == ApprovalPolicy::TrustedStudio}>
                            { "Trusted Studio (không hỏi lặt vặt)" }
                        </option>
                        <option value="full_auto" selected={*approval_policy == ApprovalPolicy::FullAuto}>
                            { "Full Auto (chạy xuyên suốt)" }
                        </option>
                        <option value="strict" selected={*approval_policy == ApprovalPolicy::Strict}>
                            { "Strict (hỏi duyệt mọi tool)" }
                        </option>
                    </select>

                    <StateBadge tone={if agy_ready { Tone::Ok } else { Tone::Bad }}>
                        { if agy_ready {
                            format!("agy sẵn sàng ({agy_agents} agents)")
                        } else {
                            "Chưa thấy agy CLI".to_string()
                        }}
                    </StateBadge>
                    { if live {
                        html! {
                            <button type="button" class="btn-ghost" onclick={on_close_session}>
                                { "Đóng phiên" }
                            </button>
                        }
                    } else {
                        html! {}
                    }}
                </div>
            </div>

            <div class="studio-split">
                <Panel class_name="studio-left" aria_label="Tiến trình và artifact Mode B">
                    <PanelHead
                        title={html! {
                            { overview
                                .data
                                .as_ref()
                                .map(|o| o.episode.title.as_str())
                                .unwrap_or("Mode B — Agent Runtime (Hậu kiểm & Tiến độ)") }
                        }}
                        actions={Some(if let Some(ov) = overview.data.as_ref() {
                            html! { <StatusBadge status={Some(ov.episode.status.clone())} /> }
                        } else {
                            html! { <span class="muted">{ "Chọn hoặc giao Orchestrator tạo tập mới" }</span> }
                        })}
                    />

                    <div class="studio-stepper" role="list" aria-label="12 bước Mode B v2">
                        { for steps.iter().enumerate().map(|(idx, step)| {
                            let cls = if step.done {
                                "step-pill is-done"
                            } else if step.active {
                                "step-pill is-active"
                            } else {
                                "step-pill"
                            };
                            html! {
                                <div key={step.label} role="listitem" class={cls}>
                                    <span class="step-idx">{ idx + 1 }</span>
                                    <span>{ step.label }</span>
                                </div>
                            }
                        })}
                    </div>

                    <div class="studio-tabs" role="tablist">
                        { for tabs.into_iter().map(|(tab_key, label)| {
                            let selected = *left_tab == tab_key;
                            let left_tab = left_tab.clone();
                            let onclick = Callback::from(move |_: MouseEvent| left_tab.set(tab_key));
                            let cls = if selected { "studio-tab is-selected" } else { "studio-tab" };
                            html! {
                                <button
                                    type="button"
                                    role="tab"
                                    aria-selected={selected.to_string()}
                                    class={cls}
                                    onclick={onclick}
                                >
                                    { label }
                                </button>
                            }
                        })}
                    </div>

                    <div class="studio-left-body">
                        { match *left_tab {
                            LeftTab::Overview => render_overview_tab(overview.data.as_ref(), batch_list, &send_message),
                            LeftTab::CastActing => render_cast_acting_tab(overview.data.as_ref()),
                            LeftTab::ArtSet => render_art_set_tab(overview.data.as_ref()),
                            LeftTab::SpecsJobs => render_specs_jobs_tab(overview.data.as_ref()),
                            LeftTab::QcPack => render_qc_pack_tab(overview.data.as_ref()),
                        }}
                    </div>
                </Panel>

                <Panel class_name="studio-right" aria_label="Orchestrator ACP Chat">
                    <PanelHead
                        title={html! { "Agent Runtime · Orchestrator (1 cửa vào duy nhất)" }}
                        actions={Some(html! {
                            <StateBadge tone={if *busy { Tone::Warn } else if live { Tone::Ok } else { Tone::Idle }}>
                                { if *busy {
                                    "Đang điều phối..."
                                } else if live {
                                    "Đã kết nối agy acp"
                                } else {
                                    "Sẵn sàng khởi động"
                                }}
                            </StateBadge>
                        })}
                    />

                    <div class="subagent-strip" aria-label="Tiến độ 7 subagent trong agy">
                        { for SUBAGENT_ROLES.iter().map(|role| {
                            let status = subagent_statuses.get(role.id).map(String::as_str).unwrap_or("idle");
                            let cls = format!("subagent-chip is-{status}");
                            html! {
                                <span key={role.id} class={cls}>
                                    { role.label }
                                </span>
                            }
                        })}
                    </div>

                    <div class="studio-quick-actions">
                        <button type="button" disabled={*busy} onclick={on_quick_single}>
                            { "▶ Chạy 1 tập Agent Runtime" }
                        </button>
                        <button type="button" disabled={*busy} onclick={on_quick_batch}>
                            { "▶ Tạo lô 10 tập" }
                        </button>
                    </div>

                    <div class="acp-stream" aria-live="polite">
                        { if entries.is_empty() {
                            html! {
                                <EmptyState
                                    title="Chỉ cần giao việc cho Orchestrator"
                                    reason={Some("Orchestrator sẽ tự gọi 7 subagent chuyên môn trong agy và nộp toàn bộ sản phẩm qua MCP :8200. Kết quả tự hiện ở bảng bên trái.".to_string())}
                                />
                            }
                        } else {
                            html! {
                                <>
                                    { for entries.iter().map(|entry| {
                                        if entry.role == ChatRole::Thought {
                                            html! {
                                                <details key={entry.id.clone()} class="acp-thought">
                                                    <summary>{ entry.role.label() }</summary>
                                                    <pre>{ &entry.text }</pre>
                                                </details>
                                            }
                                        } else {
                                            let cls = format!("acp-msg is-{}", entry.role.class_suffix());
                                            html! {
                                                <div key={entry.id.clone()} class={cls}>
                                                    <div class="acp-msg-role">{ entry.role.label() }</div>
                                                    <div class="acp-msg-text">{ &entry.text }</div>
                                                </div>
                                            }
                                        }
                                    })}
                                </>
                            }
                        }}
                        <div ref={chat_bottom_ref} />
                    </div>

                    { if let Some(perm) = pending_permission {
                        let req_once = perm.request_id.clone();
                        let req_sess = perm.request_id.clone();
                        let req_deny = perm.request_id.clone();
                        let reply_once = reply_permission.clone();
                        let reply_sess = reply_permission.clone();
                        let reply_deny = reply_permission.clone();
                        let on_allow_once = Callback::from(move |_: MouseEvent| {
                            reply_once.emit((req_once.clone(), "allow_once"));
                        });
                        let on_allow_session = Callback::from(move |_: MouseEvent| {
                            reply_sess.emit((req_sess.clone(), "allow_session"));
                        });
                        let on_deny = Callback::from(move |_: MouseEvent| {
                            reply_deny.emit((req_deny.clone(), "deny"));
                        });
                        html! {
                            <div class="acp-permission-box" role="alert">
                                <strong>{ "Cần bạn xác nhận thao tác ngoài whitelist:" }</strong>
                                <div>
                                    { &perm.title }
                                    { " (" }
                                    <code>{ &perm.kind }</code>
                                    { ")" }
                                </div>
                                <div class="acp-permission-actions">
                                    <button type="button" onclick={on_allow_once}>
                                        { "Cho phép lần này" }
                                    </button>
                                    <button type="button" onclick={on_allow_session}>
                                        { "Cho phép cả phiên" }
                                    </button>
                                    <button type="button" class="btn-danger" onclick={on_deny}>
                                        { "Từ chối" }
                                    </button>
                                </div>
                            </div>
                        }
                    } else {
                        html! {}
                    }}

                    <form class="acp-composer" onsubmit={on_submit}>
                        <textarea
                            rows="2"
                            value={(*prompt_text).clone()}
                            oninput={on_prompt_input}
                            onkeydown={on_keydown}
                            placeholder="Giao việc cho Orchestrator (vd: 'Tạo 10 tập Mode B về căn hầm cũ' hoặc 'Sửa lại thumbnail tập này')..."
                        />
                        <div class="acp-composer-actions">
                            { if *busy {
                                html! {
                                    <button type="button" class="btn-danger" onclick={on_cancel_turn}>
                                        { "Dừng" }
                                    </button>
                                }
                            } else {
                                html! {}
                            }}
                            <button type="submit" disabled={*busy || prompt_text.trim().is_empty()}>
                                { "Gửi" }
                            </button>
                        </div>
                    </form>
                </Panel>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(seq: i64, turn_id: &str, event_type: &str, payload: Value) -> AcpEvent {
        let map = payload
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        AcpEvent {
            seq,
            session_id: "s1".to_string(),
            turn_id: turn_id.to_string(),
            ts: String::new(),
            event_type: event_type.to_string(),
            payload: map,
        }
    }

    #[test]
    fn concatenates_deltas_per_turn_and_tracks_entries() {
        let events = vec![
            ev(1, "t1", "turn.started", json!({"user_text": "Start"})),
            ev(2, "t1", "thought.delta", json!({"chunk": "Plan "})),
            ev(3, "t1", "thought.delta", json!({"chunk": "steps"})),
            ev(4, "t1", "message.delta", json!({"chunk": "Hello "})),
            ev(5, "t1", "message.delta", json!({"chunk": "world"})),
            ev(6, "t2", "message.delta", json!({"chunk": "Next turn"})),
            ev(
                7,
                "t2",
                "subagent.update",
                json!({"role": "director", "summary": "done", "status": "completed"}),
            ),
            ev(
                8,
                "t2",
                "tool.call",
                json!({"name": "save_script", "status": "ok"}),
            ),
            ev(9, "t2", "session.error", json!({"message": "timeout"})),
        ];

        let (entries, pending) = build_chat_entries(&events);
        assert!(pending.is_none());
        assert_eq!(entries.len(), 7);
        assert_eq!(entries[0].role, ChatRole::User);
        assert_eq!(entries[1].role, ChatRole::Thought);
        assert_eq!(entries[1].text, "Plan steps");
        assert_eq!(entries[2].role, ChatRole::Orchestrator);
        assert_eq!(entries[2].text, "Hello world");
        assert_eq!(entries[3].role, ChatRole::Orchestrator);
        assert_eq!(entries[3].text, "Next turn");
        assert_eq!(entries[4].text, "Subagent [director] — done");
        assert_eq!(entries[5].text, "MCP/Tool: save_script");
        assert_eq!(entries[6].text, "Lỗi ACP: timeout");
    }

    #[test]
    fn surfaces_only_unresolved_permission_request() {
        let events = vec![
            ev(
                1,
                "t1",
                "permission.requested",
                json!({"request_id": "r1", "title": "Old", "kind": "exec"}),
            ),
            ev(2, "t1", "permission.resolved", json!({"request_id": "r1"})),
            ev(
                3,
                "t1",
                "permission.requested",
                json!({"request_id": "r2", "title": "Delete", "kind": "fs", "options": [{"optionId": "allow_once", "name": "Allow"}]}),
            ),
        ];

        let (_entries, pending) = build_chat_entries(&events);
        let perm = pending.expect("should return unresolved request");
        assert_eq!(perm.request_id, "r2");
        assert_eq!(perm.title, "Delete");
        assert_eq!(perm.kind, "fs");
        assert_eq!(perm.options.len(), 1);
        assert_eq!(perm.options[0].option_id, "allow_once");
    }

    #[test]
    fn picks_mode_b_episode_by_default() {
        let episodes = vec![
            EpisodeBrief {
                id: "ep_flow".to_string(),
                production_mode: Some("flow".to_string()),
                ..Default::default()
            },
            EpisodeBrief {
                id: "ep_code".to_string(),
                production_mode: Some("code".to_string()),
                ..Default::default()
            },
        ];
        assert_eq!(pick_effective_episode_id("", &episodes), "ep_code");
        assert_eq!(pick_effective_episode_id("ep_flow", &episodes), "ep_flow");
        assert_eq!(pick_effective_episode_id("missing", &episodes), "ep_code");
        assert_eq!(pick_effective_episode_id("", &[]), "");
    }

    #[test]
    fn parses_policy_and_library_asset_metadata() {
        assert_eq!(parse_approval_policy("full_auto"), ApprovalPolicy::FullAuto);
        assert_eq!(parse_approval_policy("strict"), ApprovalPolicy::Strict);
        assert_eq!(
            parse_approval_policy("unknown"),
            ApprovalPolicy::TrustedStudio
        );

        let mut meta = HashMap::new();
        meta.insert("source".to_string(), json!("library"));
        assert!(is_library_asset(Some(&meta)));
        assert!(!is_library_asset(None));
    }
}
