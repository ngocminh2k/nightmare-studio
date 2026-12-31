//! Advanced settings panels (FIX-23): "Trợ lý AI (ACP)" + "Nhật ký hệ thống".
//! Ports the legacy StudioView ACP chat and MonitorView logs into the noir design.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{
    Element, EventSource, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement, KeyboardEvent,
    MessageEvent,
};
use yew::prelude::*;

use crate::acp::{AcpEvent, AcpHealth, AcpSession, ApprovalPolicy};
use crate::api::{api_path, delete_json, post_empty_json, post_json, use_query_param, use_resource};
use crate::components::ui::noir::{status_label, Chip, LoadingNote};
use crate::format::{
    format_blocked_reason, is_quota_wait_reason, label_for, label_for_job, progress_of, short_stamp,
    stamp,
};
use crate::types::{AgentTasksPayload, ControlPayload, Job, LlmCallTrace};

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

const DEFAULT_SESSION_TITLE: &str = "Orchestrator — Mode B v2";

// ── wire types ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct AcpSessionsPayload {
    pub sessions: Vec<AcpSession>,
    pub total: u64,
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

// ── chat helpers (pure) ─────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatRole {
    User,
    Assistant,
    Tool,
    Thought,
    System,
}

impl ChatRole {
    fn class_suffix(self) -> &'static str {
        match self {
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
            ChatRole::Tool => "tool",
            ChatRole::Thought => "thought",
            ChatRole::System => "system",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            ChatRole::User => "Bạn",
            ChatRole::Assistant => "Trợ lý",
            ChatRole::Tool => "Hoạt động",
            ChatRole::Thought => "Suy nghĩ",
            ChatRole::System => "Hệ thống",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatEntry {
    pub id: String,
    pub role: ChatRole,
    pub text: String,
    pub meta: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingPermission {
    pub request_id: String,
    pub title: String,
    pub kind: String,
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

pub(crate) fn truncate_chars(raw: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn parse_approval_policy(raw: &str) -> ApprovalPolicy {
    match raw {
        "full_auto" => ApprovalPolicy::FullAuto,
        "strict" => ApprovalPolicy::Strict,
        _ => ApprovalPolicy::TrustedStudio,
    }
}

/// Vietnamese label for an agent/subagent role (`narrator`, `acting_director`, …).
pub(crate) fn role_label(raw: &str) -> String {
    let key = raw.trim().to_ascii_lowercase().replace('-', "_");
    match key.as_str() {
        "orchestrator" => "Điều phối",
        "narrator" => "Người kể chuyện",
        "director" => "Đạo diễn",
        "acting_director" => "Đạo diễn diễn xuất",
        "artist" => "Hoạ sĩ",
        "qc" => "Kiểm duyệt",
        "channel_manager" => "Quản lý kênh",
        "publisher" => "Phát hành",
        "" => "Trợ lý",
        _ => "Vai trò khác",
    }
    .to_string()
}

/// (label, chip tone) for an ACP session row.
pub(crate) fn session_status(status: &str, live: bool) -> (&'static str, &'static str) {
    match status.trim().to_ascii_lowercase().as_str() {
        "active" | "running" if live => ("Đang mở", "sage"),
        "active" | "running" => ("Chưa kết nối", "muted"),
        "closed" => ("Đã đóng", "muted"),
        "error" => ("Lỗi", "ember"),
        _ => ("Chưa rõ", "muted"),
    }
}

pub(crate) fn session_title(session: &AcpSession) -> String {
    let t = session.title.trim();
    if t.is_empty() {
        "Phiên không tên".to_string()
    } else {
        t.to_string()
    }
}

pub(crate) fn permission_kind_label(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "exec" | "command" | "shell" => "Chạy lệnh".to_string(),
        "read" => "Đọc tệp".to_string(),
        "edit" | "write" | "fs" | "delete" => "Sửa tệp".to_string(),
        "mcp" | "tool" => "Gọi công cụ".to_string(),
        _ => "Thao tác khác".to_string(),
    }
}

/// Honest one-line health summary; never claims ready when agy is missing/unreachable.
pub(crate) fn health_line(health: Option<&AcpHealth>, error: &str) -> (&'static str, String) {
    match health {
        None if !error.trim().is_empty() => (
            "ember",
            format!("Chưa cấu hình / không kết nối — {}", truncate_chars(error, 160)),
        ),
        None => ("muted", "Đang kiểm tra trợ lý…".to_string()),
        Some(h) if !h.agy_installed => (
            "ember",
            "Chưa cấu hình / không kết nối — chưa cài agy trên máy chủ.".to_string(),
        ),
        Some(h) => (
            "sage",
            format!(
                "Sẵn sàng · {} agent · {} phiên đang chạy",
                h.agents_discovered.len(),
                h.active_sessions
            ),
        ),
    }
}

pub(crate) fn parse_event_json(raw: &str) -> Option<AcpEvent> {
    serde_json::from_str::<AcpEvent>(raw).ok()
}

fn push_unique_event(buf: &mut Vec<AcpEvent>, ev: AcpEvent) -> bool {
    if buf.iter().any(|existing| existing.seq == ev.seq) {
        false
    } else {
        buf.push(ev);
        true
    }
}

pub(crate) fn has_running_turn(events: &[AcpEvent]) -> bool {
    let Some(started) = events.iter().rposition(|e| e.event_type == "turn.started") else {
        return false;
    };
    let last_done = events.iter().rposition(|e| {
        matches!(
            e.event_type.as_str(),
            "turn.completed" | "session.error" | "session.closed"
        )
    });
    last_done.is_none_or(|done| started > done)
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

/// Turn raw ACP events into humanised chat entries + the latest unresolved permission request.
pub(crate) fn build_chat_entries(events: &[AcpEvent]) -> (Vec<ChatEntry>, Option<PendingPermission>) {
    let resolved: HashSet<String> = events
        .iter()
        .filter(|ev| ev.event_type == "permission.resolved")
        .map(|ev| value_to_display(ev.payload.get("request_id"), ""))
        .filter(|id| !id.is_empty())
        .collect();

    let mut entries = Vec::new();
    let mut latest_pending: Option<PendingPermission> = None;

    for ev in events {
        let id = format!("ev_{}", ev.seq);
        let meta = ev.turn_id.clone();
        match ev.event_type.as_str() {
            "turn.started" => entries.push(ChatEntry {
                id,
                role: ChatRole::User,
                text: value_to_display(ev.payload.get("user_text"), ""),
                meta,
            }),
            "message.delta" => {
                let chunk = value_to_display(ev.payload.get("chunk"), "");
                push_delta(&mut entries, ev.seq, ChatRole::Assistant, &ev.turn_id, &chunk);
            }
            "thought.delta" => {
                let chunk = value_to_display(ev.payload.get("chunk"), "");
                push_delta(&mut entries, ev.seq, ChatRole::Thought, &ev.turn_id, &chunk);
            }
            "subagent.update" => {
                let role = role_label(&value_to_display(ev.payload.get("role"), ""));
                let status_raw = value_to_display(ev.payload.get("status"), "running");
                let summary = value_to_display(ev.payload.get("summary"), "");
                let mut text = format!("Trợ lý phụ · {role} — {}", label_for(Some(&status_raw)));
                let summary = summary.trim();
                if !summary.is_empty() && summary != status_raw {
                    text.push_str(": ");
                    text.push_str(&truncate_chars(summary, 120));
                }
                entries.push(ChatEntry {
                    id,
                    role: ChatRole::Tool,
                    text,
                    meta,
                });
            }
            "tool.call" => {
                let name = value_to_display(ev.payload.get("name"), "");
                let name = if name.trim().is_empty() {
                    "không rõ tên".to_string()
                } else {
                    name.trim().replace('_', " ")
                };
                let status_raw = value_to_display(ev.payload.get("status"), "pending");
                entries.push(ChatEntry {
                    id,
                    role: ChatRole::Tool,
                    text: format!("Công cụ · {name} — {}", label_for(Some(&status_raw))),
                    meta,
                });
            }
            "tool.update" => {
                let status_raw = value_to_display(ev.payload.get("status"), "running");
                let preview = value_to_display(ev.payload.get("output_preview"), "");
                let mut text = format!("Công cụ cập nhật — {}", label_for(Some(&status_raw)));
                if !preview.trim().is_empty() {
                    text.push_str(": ");
                    text.push_str(&truncate_chars(&preview, 160));
                }
                entries.push(ChatEntry {
                    id,
                    role: ChatRole::Tool,
                    text,
                    meta,
                });
            }
            "session.error" => {
                let msg = value_to_display(ev.payload.get("message"), "không rõ lỗi");
                entries.push(ChatEntry {
                    id,
                    role: ChatRole::System,
                    text: format!("Lỗi trợ lý: {}", truncate_chars(&msg, 300)),
                    meta,
                });
            }
            "permission.requested" => {
                let req_id = value_to_display(ev.payload.get("request_id"), "");
                if !req_id.is_empty() && !resolved.contains(&req_id) {
                    latest_pending = Some(PendingPermission {
                        request_id: req_id,
                        title: value_to_display(ev.payload.get("title"), "Yêu cầu phê duyệt"),
                        kind: value_to_display(ev.payload.get("kind"), "other"),
                    });
                }
            }
            _ => {}
        }
    }

    (entries, latest_pending)
}

// ── logs helpers (pure) ─────────────────────────────────────────────────────

/// Humanise a technical job/LLM error; unknown strings stay visible but truncated.
pub(crate) fn humanize_error(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_quota_wait_reason(trimmed) {
        return format_blocked_reason(trimmed);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("insufficient credits") || lower.contains("http 402") {
        return "Hết credit nhà cung cấp".to_string();
    }
    if lower.contains("unusual_activity") || lower.contains("unusual activity") {
        return "Google Flow tạm chặn tài khoản (thao tác bất thường)".to_string();
    }
    if lower.contains("quota") || lower.contains("rate limit") || lower.contains("429") {
        return "Bị giới hạn quota / tần suất".to_string();
    }
    if lower.contains("timeout") || lower.contains("timed out") {
        return "Hết thời gian chờ".to_string();
    }
    if lower.contains("provider error") {
        return "Lỗi nhà cung cấp".to_string();
    }
    truncate_chars(trimmed, 140)
}

pub(crate) fn short_id(raw: &str) -> String {
    let t = raw.trim();
    if t.chars().count() <= 8 {
        t.to_string()
    } else {
        t.chars().take(8).collect()
    }
}

pub(crate) fn job_episode_label(job: &Job) -> String {
    job.episode_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            job.episode_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|id| format!("Tập {}", short_id(id)))
        })
        .unwrap_or_else(|| "Không rõ tập".to_string())
}

pub(crate) fn task_kind_label(kind: Option<&str>) -> String {
    let Some(raw) = kind.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Việc khác".to_string();
    };
    match raw {
        "operator_feedback" => "Phản hồi người vận hành".to_string(),
        "quality_review" => "Duyệt chất lượng".to_string(),
        "packaging_review" => "Duyệt đóng gói".to_string(),
        "package_release" => "Phát hành gói".to_string(),
        "plan" => "Lập kế hoạch".to_string(),
        "script" | "write_script" | "rewrite" => "Viết lời".to_string(),
        "storyboard" | "build_storyboard" => "Chia scene".to_string(),
        "acting" | "direct_acting" => "Diễn xuất".to_string(),
        "art_set" | "make_art_set" => "Tạo bộ ảnh".to_string(),
        "specs" | "make_scene_specs" => "Đặc tả scene".to_string(),
        "render_clips" => "Render clip".to_string(),
        "assemble" => "Dựng master".to_string(),
        "audio" => "Giọng đọc".to_string(),
        "video" => "Render video".to_string(),
        "qc" => "Kiểm duyệt".to_string(),
        "packaging" => "Đóng gói".to_string(),
        "publish" => "Phát hành".to_string(),
        other => label_for_job(Some(other)),
    }
}

pub(crate) fn trace_step_label(step: Option<&str>) -> String {
    let Some(raw) = step.map(str::trim).filter(|s| !s.is_empty()) else {
        return "chưa rõ bước".to_string();
    };
    match raw {
        "extract_beats" => "Trích beats".to_string(),
        "extract_episode_cast" => "Trích nhân vật".to_string(),
        "write_script" => "Viết lời".to_string(),
        "build_storyboard" => "Chia scene".to_string(),
        "direct_acting" => "Đạo diễn diễn xuất".to_string(),
        "make_art_set" => "Tạo bộ ảnh".to_string(),
        "make_art_set_background" => "Tạo ảnh nền".to_string(),
        "make_art_set_character" => "Tạo ảnh nhân vật".to_string(),
        "make_art_set_repair" => "Sửa ảnh".to_string(),
        "make_edl" => "Lập EDL".to_string(),
        "make_scene_specs" => "Đặc tả scene".to_string(),
        "render_clips" => "Render clip".to_string(),
        "assemble" => "Dựng master".to_string(),
        other => label_for(Some(other)),
    }
}

pub(crate) fn trace_modality_label(modality: Option<&str>) -> String {
    let Some(raw) = modality.map(str::trim).filter(|s| !s.is_empty()) else {
        return "chưa rõ".to_string();
    };
    match raw {
        "text" => "Chữ".to_string(),
        "image" => "Ảnh".to_string(),
        other => label_for(Some(other)),
    }
}

pub(crate) fn format_duration_ms(ms: Option<f64>) -> String {
    match ms {
        Some(v) if v.is_finite() => {
            if v < 1000.0 {
                format!("{} ms", v.round() as i64)
            } else {
                format!("{:.2} s", v / 1000.0)
            }
        }
        _ => "—".to_string(),
    }
}

pub(crate) fn trace_status(trace: &LlmCallTrace) -> (&'static str, &'static str) {
    if trace.error.trim().is_empty() {
        ("Thành công", "sage")
    } else {
        ("Lỗi", "ember")
    }
}

// ── ACP SSE stream (EventSource, ported from legacy studio.rs) ──────────────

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

struct AcpStreamCallbacks {
    events_state: UseStateHandle<Vec<AcpEvent>>,
    events_buf: Rc<RefCell<Vec<AcpEvent>>>,
    session_state: UseStateHandle<Option<AcpSession>>,
    busy_state: UseStateHandle<bool>,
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
        let Some(parsed) = parse_event_json(&raw) else {
            return;
        };
        let is_closed = parsed.event_type == "session.closed";
        let should_end = matches!(
            parsed.event_type.as_str(),
            "turn.completed" | "session.error" | "session.closed"
        );

        let next_events = {
            let mut buf = cb.events_buf.borrow_mut();
            if push_unique_event(&mut buf, parsed) {
                Some(buf.clone())
            } else {
                None
            }
        };
        if let Some(updated) = next_events {
            cb.events_state.set(updated);
        }

        if is_closed {
            let next = (*cb.session_state).clone().map(|mut s| {
                s.live = Some(false);
                s.status = "closed".to_string();
                s
            });
            cb.session_state.set(next);
        }
        if should_end {
            cb.busy_state.set(false);
        }
    });

    let func = listener.as_ref().unchecked_ref();
    for event_type in ACP_EVENT_TYPES {
        let _ = source.add_event_listener_with_callback(event_type, func);
    }
    *stream_slot.borrow_mut() = Some(ActiveAcpStream { source, listener });
}

// ── Trợ lý AI (ACP) panel ───────────────────────────────────────────────────

#[derive(Properties, PartialEq)]
pub struct AcpPanelProps {
    #[prop_or_default]
    pub health: Option<AcpHealth>,
    #[prop_or_default]
    pub health_error: AttrValue,
}

#[function_component(AcpPanel)]
pub fn acp_panel(props: &AcpPanelProps) -> Html {
    let sessions_res =
        use_resource::<AcpSessionsPayload>(Some("acp/sessions".to_string()), Some(10_000));
    let active = use_state(|| None::<AcpSession>);
    let events = use_state(Vec::<AcpEvent>::new);
    let stream_slot = use_mut_ref(|| None::<ActiveAcpStream>);
    let busy = use_state(|| false);
    let creating = use_state(|| false);
    let error = use_state(String::new);
    let title = use_state(String::new);
    let policy = use_state(|| ApprovalPolicy::TrustedStudio);
    let prompt = use_state(String::new);
    let chat_bottom_ref = use_node_ref();

    let active_id = (*active).as_ref().map(|s| s.id.clone());
    {
        let stream_slot = stream_slot.clone();
        let events = events.clone();
        let active = active.clone();
        let busy = busy.clone();
        use_effect_with(active_id.clone(), move |id| {
            disconnect_stream(&stream_slot);
            events.set(Vec::new());
            if let Some(sid) = id.clone() {
                let buf = Rc::new(RefCell::new(Vec::new()));
                open_acp_stream(
                    &sid,
                    &stream_slot,
                    AcpStreamCallbacks {
                        events_state: events.clone(),
                        events_buf: buf,
                        session_state: active.clone(),
                        busy_state: busy.clone(),
                    },
                );
            }
            move || disconnect_stream(&stream_slot)
        });
    }
    {
        let chat_bottom_ref = chat_bottom_ref.clone();
        let event_count = events.len();
        use_effect_with(event_count, move |_| {
            if let Some(el) = chat_bottom_ref.cast::<Element>() {
                el.scroll_into_view();
            }
            || ()
        });
    }

    let on_title_input = {
        let title = title.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
                title.set(input.value());
            }
        })
    };
    let on_select_policy = {
        let policy = policy.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                policy.set(parse_approval_policy(&sel.value()));
            }
        })
    };
    let on_create = {
        let active = active.clone();
        let error = error.clone();
        let title = title.clone();
        let policy = policy.clone();
        let creating = creating.clone();
        let refresh = sessions_res.refresh.clone();
        Callback::from(move |e: SubmitEvent| {
            e.prevent_default();
            if *creating {
                return;
            }
            let raw_title = title.trim().to_string();
            let body = CreateSessionBody {
                project_id: None,
                episode_id: None,
                title: if raw_title.is_empty() {
                    DEFAULT_SESSION_TITLE.to_string()
                } else {
                    raw_title
                },
                approval_policy: *policy,
            };
            error.set(String::new());
            creating.set(true);
            let active = active.clone();
            let error = error.clone();
            let title = title.clone();
            let creating = creating.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_json::<_, SessionEnvelope>("acp/sessions", &body).await {
                    Ok(created) => {
                        title.set(String::new());
                        creating.set(false);
                        active.set(Some(created.session));
                        refresh.emit(());
                    }
                    Err(msg) => {
                        error.set(if msg.is_empty() {
                            "Không tạo được phiên trợ lý.".to_string()
                        } else {
                            msg
                        });
                        creating.set(false);
                    }
                }
            });
        })
    };

    let send_prompt: Callback<()> = {
        let active = active.clone();
        let prompt = prompt.clone();
        let busy = busy.clone();
        let error = error.clone();
        Callback::from(move |_: ()| {
            let Some(act) = (*active).clone() else {
                error.set("Chọn hoặc tạo một phiên trước khi gửi yêu cầu.".to_string());
                return;
            };
            let text = prompt.trim().to_string();
            if text.is_empty() || *busy {
                return;
            }
            error.set(String::new());
            busy.set(true);
            let id = act.id.clone();
            let prompt = prompt.clone();
            let busy = busy.clone();
            let error = error.clone();
            spawn_local(async move {
                let body = PromptBody {
                    text,
                    include_context: true,
                };
                match post_json::<_, Value>(&format!("acp/sessions/{id}/prompt"), &body).await {
                    Ok(_) => prompt.set(String::new()),
                    Err(msg) => {
                        error.set(if msg.is_empty() {
                            "Không gửi được yêu cầu tới trợ lý.".to_string()
                        } else {
                            msg
                        });
                        busy.set(false);
                    }
                }
            });
        })
    };

    let on_prompt_input = {
        let prompt = prompt.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(area) = e.target_dyn_into::<HtmlTextAreaElement>() {
                prompt.set(area.value());
            }
        })
    };
    let on_submit = {
        let send_prompt = send_prompt.clone();
        Callback::from(move |e: SubmitEvent| {
            e.prevent_default();
            send_prompt.emit(());
        })
    };
    let on_keydown = {
        let send_prompt = send_prompt.clone();
        Callback::from(move |e: KeyboardEvent| {
            if e.key() == "Enter" && !e.shift_key() {
                e.prevent_default();
                send_prompt.emit(());
            }
        })
    };

    let on_cancel = {
        let active = active.clone();
        let busy = busy.clone();
        let error = error.clone();
        Callback::from(move |_: MouseEvent| {
            let Some(act) = (*active).clone() else {
                return;
            };
            let id = act.id.clone();
            let busy = busy.clone();
            let error = error.clone();
            spawn_local(async move {
                match post_empty_json::<Value>(&format!("acp/sessions/{id}/cancel")).await {
                    Ok(_) => busy.set(false),
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không dừng được lượt đang chạy.".to_string()
                    } else {
                        msg
                    }),
                }
            });
        })
    };

    let on_delete = {
        let active = active.clone();
        let busy = busy.clone();
        let error = error.clone();
        let refresh = sessions_res.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            let Some(act) = (*active).clone() else {
                return;
            };
            let id = act.id.clone();
            let active = active.clone();
            let busy = busy.clone();
            let error = error.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match delete_json::<Value>(&format!("acp/sessions/{id}")).await {
                    Ok(_) => {
                        busy.set(false);
                        active.set(None);
                        refresh.emit(());
                    }
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không xoá được phiên.".to_string()
                    } else {
                        msg
                    }),
                }
            });
        })
    };

    let reply_permission = {
        let active = active.clone();
        let error = error.clone();
        Callback::from(move |(request_id, decision): (String, &'static str)| {
            let Some(act) = (*active).clone() else {
                return;
            };
            let id = act.id.clone();
            let error = error.clone();
            spawn_local(async move {
                let body = PermissionBody {
                    request_id,
                    decision: decision.to_string(),
                };
                if let Err(msg) = post_json::<_, Value>(
                    &format!("acp/sessions/{id}/permission"),
                    &body,
                )
                .await
                {
                    error.set(if msg.is_empty() {
                        "Không gửi được phản hồi phê duyệt.".to_string()
                    } else {
                        msg
                    });
                }
            });
        })
    };

    // ── render data ─────────────────────────────────────────────────────────
    let (health_tone, health_text) = health_line(props.health.as_ref(), props.health_error.as_str());
    let sessions = sessions_res
        .data
        .as_ref()
        .map(|p| p.sessions.as_slice())
        .unwrap_or(&[]);
    let active_session = (*active).clone();
    let (entries, pending_permission) = build_chat_entries(&events);
    let running = *busy || has_running_turn(&events);

    let sessions_body = if sessions_res.data.is_none() && sessions_res.loading {
        html! { <LoadingNote /> }
    } else if sessions_res.data.is_none() && !sessions_res.error.is_empty() {
        html! {
            <p class="ns-set-warn">
                { format!("Không đọc được danh sách phiên — {}", sessions_res.error) }
            </p>
        }
    } else if sessions.is_empty() {
        html! { <p class="ns-set-note">{ "Chưa có phiên trợ lý nào. Tạo phiên mới để bắt đầu." }</p> }
    } else {
        html! {
            <ul class="ns-acp-list">
                { for sessions.iter().map(|s| {
                    let selected = active_session.as_ref().is_some_and(|a| a.id == s.id);
                    let (status_text, tone) = session_status(&s.status, s.live.unwrap_or(false));
                    let s_click = s.clone();
                    let active = active.clone();
                    let error = error.clone();
                    let onclick = Callback::from(move |_: MouseEvent| {
                        error.set(String::new());
                        active.set(Some(s_click.clone()));
                    });
                    html! {
                        <li key={s.id.clone()}>
                            <button
                                type="button"
                                class={classes!("ns-acp-sess", selected.then_some("ns-on"))}
                                aria-current={selected.then_some("true")}
                                onclick={onclick}
                            >
                                <b>{ session_title(s) }</b>
                                <span class="ns-acp-sess-meta">
                                    <Chip tone={tone} dot={s.live.unwrap_or(false)}>{ status_text }</Chip>
                                    <time>{ stamp(Some(&s.updated_at)) }</time>
                                </span>
                            </button>
                        </li>
                    }
                }) }
            </ul>
        }
    };

    let chat_header = match &active_session {
        Some(s) => {
            let (label, tone) = session_status(&s.status, s.live.unwrap_or(false));
            html! {
                <div class="ns-acp-head">
                    <b>{ session_title(s) }</b>
                    <span class="ns-acp-head-actions">
                        <Chip tone={tone} dot={s.live.unwrap_or(false)}>{ label }</Chip>
                        <button type="button" class="ns-btn ns-danger ns-sm" onclick={on_delete.clone()}>
                            { "Xoá phiên" }
                        </button>
                    </span>
                </div>
            }
        }
        None => html! {
            <p class="ns-set-note">{ "Chọn một phiên trong danh sách hoặc tạo phiên mới." }</p>
        },
    };

    let chat_entries = if active_session.is_none() {
        html! { <p class="ns-acp-empty">{ "Chưa chọn phiên. Lịch sử hội thoại sẽ hiện ở đây." }</p> }
    } else if entries.is_empty() {
        html! { <p class="ns-acp-empty">{ "Phiên chưa có nội dung. Gửi yêu cầu đầu tiên bên dưới." }</p> }
    } else {
        html! {
            <>
                { for entries.iter().map(|entry| {
                    if entry.role == ChatRole::Thought {
                        html! {
                            <details key={entry.id.clone()} class="ns-acp-thought">
                                <summary>{ entry.role.label() }</summary>
                                <p>{ &entry.text }</p>
                            </details>
                        }
                    } else {
                        html! {
                            <div key={entry.id.clone()} class={classes!("ns-acp-msg", entry.role.class_suffix())}>
                                <div class="ns-acp-role">{ entry.role.label() }</div>
                                <div class="ns-acp-text">{ &entry.text }</div>
                            </div>
                        }
                    }
                }) }
            </>
        }
    };

    let perm_box = pending_permission.map(|perm| {
        let req_once = perm.request_id.clone();
        let req_session = perm.request_id.clone();
        let req_deny = perm.request_id.clone();
        let reply_once = reply_permission.clone();
        let reply_session = reply_permission.clone();
        let reply_deny = reply_permission.clone();
        let on_allow_once = Callback::from(move |_: MouseEvent| {
            reply_once.emit((req_once.clone(), "allow_once"));
        });
        let on_allow_session = Callback::from(move |_: MouseEvent| {
            reply_session.emit((req_session.clone(), "allow_session"));
        });
        let on_deny = Callback::from(move |_: MouseEvent| {
            reply_deny.emit((req_deny.clone(), "deny"));
        });
        html! {
            <div class="ns-acp-perm" role="alert">
                <strong>{ "Phê duyệt quyền" }</strong>
                <div class="ns-acp-perm-body">
                    <span>{ perm.title.clone() }</span>
                    <Chip tone="gold">{ permission_kind_label(&perm.kind) }</Chip>
                </div>
                <div class="ns-acp-perm-actions">
                    <button type="button" class="ns-btn ns-primary ns-sm" onclick={on_allow_once}>
                        { "Cho phép lần này" }
                    </button>
                    <button type="button" class="ns-btn ns-ghost ns-sm" onclick={on_allow_session}>
                        { "Cho phép cả phiên" }
                    </button>
                    <button type="button" class="ns-btn ns-danger ns-sm" onclick={on_deny}>
                        { "Từ chối" }
                    </button>
                </div>
            </div>
        }
    });

    html! {
        <div class="ns-adv">
            <p class="ns-adv-health">
                <Chip tone={health_tone} dot={health_tone == "sage"}>{ health_text }</Chip>
            </p>
            { if !error.is_empty() {
                html! { <p class="ns-set-warn" role="alert">{ (*error).clone() }</p> }
            } else { html! {} }}

            <div class="ns-acp-grid">
                <div class="ns-acp-col">
                    <div class="ns-grp-label">{ "Phiên trợ lý" }</div>
                    { sessions_body }
                    <form class="ns-acp-create" onsubmit={on_create}>
                        <input
                            class="ns-set-input"
                            type="text"
                            value={(*title).clone()}
                            oninput={on_title_input}
                            placeholder="Tên phiên mới (để trống = mặc định)"
                            aria-label="Tên phiên mới"
                            disabled={*creating}
                            spellcheck="false"
                        />
                        <select
                            class="ns-p-select"
                            value={policy.as_str()}
                            onchange={on_select_policy}
                            disabled={*creating}
                            aria-label="Quyền phê duyệt cho phiên mới"
                        >
                            <option value="trusted_studio" selected={*policy == ApprovalPolicy::TrustedStudio}>
                                { "Tin cậy studio" }
                            </option>
                            <option value="full_auto" selected={*policy == ApprovalPolicy::FullAuto}>
                                { "Tự động toàn phần" }
                            </option>
                            <option value="strict" selected={*policy == ApprovalPolicy::Strict}>
                                { "Chặt — hỏi mọi thao tác" }
                            </option>
                        </select>
                        <button type="submit" class="ns-btn ns-ghost ns-sm" disabled={*creating}>
                            { if *creating { "Đang tạo…" } else { "Phiên mới" } }
                        </button>
                    </form>
                </div>

                <div class="ns-acp-col">
                    { chat_header }
                    <div class="ns-acp-stream" aria-live="polite">
                        { chat_entries }
                        <div ref={chat_bottom_ref}></div>
                    </div>
                    { if let Some(perm) = perm_box { perm } else { html! {} } }
                    <form class="ns-acp-composer" onsubmit={on_submit}>
                        <textarea
                            class="ns-set-input ns-acp-textarea"
                            rows="2"
                            value={(*prompt).clone()}
                            oninput={on_prompt_input}
                            onkeydown={on_keydown}
                            aria-label="Yêu cầu gửi trợ lý"
                            placeholder={ if active_session.is_some() {
                                "Nhập yêu cầu cho trợ lý… (Enter để gửi, Shift+Enter xuống dòng)"
                            } else {
                                "Chọn hoặc tạo phiên trước khi gửi yêu cầu"
                            }}
                            disabled={active_session.is_none()}
                        />
                        <div class="ns-acp-composer-actions">
                            { if running {
                                html! {
                                    <button type="button" class="ns-btn ns-danger ns-sm" onclick={on_cancel.clone()}>
                                        { "Dừng" }
                                    </button>
                                }
                            } else { html! {} }}
                            <button
                                type="submit"
                                class="ns-btn ns-primary ns-sm"
                                disabled={running || prompt.trim().is_empty() || active_session.is_none()}
                            >
                                { "Gửi yêu cầu" }
                            </button>
                        </div>
                    </form>
                </div>
            </div>
        </div>
    }
}

// ── Nhật ký hệ thống panel ──────────────────────────────────────────────────

#[function_component(SystemLogsPanel)]
pub fn system_logs_panel() -> Html {
    let initial_episode = use_query_param("episode");
    let episode_id = use_state(|| initial_episode.clone());
    {
        let episode_id = episode_id.clone();
        use_effect_with(initial_episode, move |next| {
            if !next.is_empty() {
                episode_id.set(next.clone());
            }
            || ()
        });
    }
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(20_000));
    let jobs_res = use_resource::<Vec<Job>>(Some("jobs?limit=40".to_string()), Some(5_000));
    let tasks_res =
        use_resource::<AgentTasksPayload>(Some("agent/tasks".to_string()), Some(5_000));

    let episodes = control
        .data
        .as_ref()
        .map(|d| d.episodes.as_slice())
        .unwrap_or(&[]);
    let selected_raw = (*episode_id).clone();
    let effective_episode: Option<String> = if !selected_raw.is_empty() {
        Some(selected_raw)
    } else {
        episodes.first().map(|e| e.id.clone())
    };
    let trace_path = effective_episode
        .as_ref()
        .map(|id| format!("episodes/{id}/llm-calls"));
    let traces_res = use_resource::<Vec<LlmCallTrace>>(trace_path, Some(5_000));

    let on_select_episode = {
        let episode_id = episode_id.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                episode_id.set(sel.value());
            }
        })
    };

    // ── jobs ────────────────────────────────────────────────────────────────
    let all_jobs = jobs_res.data.clone().unwrap_or_default();
    let running: Vec<Job> = all_jobs
        .iter()
        .filter(|j| j.status == "running" || j.status == "queued")
        .cloned()
        .collect();
    let failed: Vec<Job> = all_jobs
        .iter()
        .filter(|j| j.status == "failed")
        .take(10)
        .cloned()
        .collect();

    let job_row = |job: Job, show_error: bool| -> Html {
        let kind = label_for_job(Some(&job.kind));
        let episode = job_episode_label(&job);
        let status_text = label_for(Some(&job.status));
        let tone = if job.status == "failed" {
            "ember"
        } else if job.status == "running" {
            "gold"
        } else {
            "muted"
        };
        let pct = progress_of(job.progress);
        let err = humanize_error(job.error.as_deref().unwrap_or(""));
        let when = stamp(job.created_at.as_deref());
        html! {
            <li key={job.id.clone()} class="ns-adv-row">
                <div class="ns-adv-row-top">
                    <span class="ns-adv-main">
                        <b>{ kind }</b>
                        <span class="ns-adv-sub">{ episode }</span>
                    </span>
                    <span class="ns-adv-side">
                        <Chip tone={tone} dot={job.status == "running"}>{ status_text }</Chip>
                        { if show_error {
                            html! { <span class="ns-adv-time">{ when }</span> }
                        } else {
                            html! { <span class="ns-adv-prog">{ format!("{pct:.0}%") }</span> }
                        }}
                    </span>
                </div>
                { if show_error {
                    html! {
                        <p class="ns-adv-err">
                            { if err.is_empty() { "Không rõ nguyên nhân".to_string() } else { err } }
                        </p>
                    }
                } else {
                    html! {
                        <div class="ns-bar"><i style={format!("width:{pct:.0}%")}></i></div>
                    }
                }}
            </li>
        }
    };

    let running_body = if jobs_res.data.is_none() && jobs_res.loading {
        html! { <LoadingNote /> }
    } else if jobs_res.data.is_none() && !jobs_res.error.is_empty() {
        html! { <p class="ns-set-warn">{ format!("Không đọc được job — {}", jobs_res.error) }</p> }
    } else if running.is_empty() {
        html! { <p class="ns-set-note">{ "Không có job nào đang chạy hoặc chờ." }</p> }
    } else {
        html! {
            <ul class="ns-adv-list">
                { for running.iter().map(|j| job_row(j.clone(), false)) }
            </ul>
        }
    };

    let failed_body = if failed.is_empty() {
        html! { <p class="ns-set-note">{ "Không có job nào bị lỗi gần đây." }</p> }
    } else {
        html! {
            <ul class="ns-adv-list">
                { for failed.iter().map(|j| job_row(j.clone(), true)) }
            </ul>
        }
    };

    // ── pending agent tasks ─────────────────────────────────────────────────
    let tasks = tasks_res.data.as_ref();
    let pending = tasks.map(|t| t.pending.as_slice()).unwrap_or(&[]);
    let pending_total = tasks.map(|t| t.pending_total).unwrap_or(0);
    let episode_title_for = |ep_id: Option<&str>| -> String {
        let Some(id) = ep_id.filter(|s| !s.is_empty()) else {
            return "Không rõ tập".to_string();
        };
        episodes
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.title.clone())
            .unwrap_or_else(|| format!("Tập {}", short_id(id)))
    };

    let tasks_body = if tasks_res.data.is_none() && tasks_res.loading {
        html! { <LoadingNote /> }
    } else if tasks_res.data.is_none() && !tasks_res.error.is_empty() {
        html! { <p class="ns-set-warn">{ format!("Không đọc được việc chờ trợ lý — {}", tasks_res.error) }</p> }
    } else if pending.is_empty() {
        html! { <p class="ns-set-note">{ "Không có việc nào đang chờ trợ lý." }</p> }
    } else {
        html! {
            <ul class="ns-adv-list">
                { for pending.iter().take(10).map(|task| {
                    let role = role_label(&task.role);
                    let kind = task_kind_label(Some(&task.kind));
                    let status = label_for(Some(&task.status));
                    let episode = episode_title_for(task.episode_id.as_deref());
                    let err = humanize_error(task.error.as_deref().unwrap_or(""));
                    html! {
                        <li key={task.id.clone()} class="ns-adv-row">
                            <div class="ns-adv-row-top">
                                <span class="ns-adv-main">
                                    <Chip tone="steel">{ role }</Chip>
                                    <b>{ kind }</b>
                                    <span class="ns-adv-sub">{ episode }</span>
                                </span>
                                <span class="ns-adv-side">
                                    <Chip tone="gold" dot={true}>{ status }</Chip>
                                    <span class="ns-adv-time">{ short_stamp(Some(&task.created_at)) }</span>
                                </span>
                            </div>
                            { if !err.is_empty() {
                                html! { <p class="ns-adv-err">{ err }</p> }
                            } else { html! {} }}
                        </li>
                    }
                }) }
            </ul>
        }
    };

    // ── LLM calls for the selected (or latest) episode ──────────────────────
    let picker = if episodes.is_empty() {
        html! {
            <p class="ns-set-note">
                { if control.loading { "Đang tải danh sách tập…" } else { "Chưa có tập nào để xem lời gọi LLM." } }
            </p>
        }
    } else {
        let current = effective_episode.clone().unwrap_or_default();
        html! {
            <div class="ns-set-sel-row ns-adv-pick">
                <label for="ns-llm-ep">{ "Tập" }</label>
                <select id="ns-llm-ep" class="ns-p-select" value={current.clone()} onchange={on_select_episode}>
                    { for episodes.iter().map(|ep| html! {
                        <option key={ep.id.clone()} value={ep.id.clone()} selected={ep.id == current}>
                            { format!("{} · {}", ep.title, status_label(&ep.status)) }
                        </option>
                    }) }
                </select>
            </div>
        }
    };

    let trace_rows: Vec<LlmCallTrace> = traces_res.data.clone().unwrap_or_default();
    let trace_body = if effective_episode.is_none() {
        html! { <p class="ns-set-note">{ "Chọn một tập để xem lời gọi LLM." }</p> }
    } else if traces_res.data.is_none() && traces_res.loading {
        html! { <LoadingNote /> }
    } else if traces_res.data.is_none() && !traces_res.error.is_empty() {
        html! { <p class="ns-set-warn">{ format!("Không đọc được lời gọi LLM — {}", traces_res.error) }</p> }
    } else if trace_rows.is_empty() {
        html! { <p class="ns-set-note">{ "Tập này chưa ghi lời gọi LLM nào." }</p> }
    } else {
        html! {
            <div class="ns-adv-tablewrap">
                <table class="ns-table">
                    <thead>
                        <tr>
                            <th>{ "Bước" }</th>
                            <th>{ "Model" }</th>
                            <th>{ "Loại" }</th>
                            <th>{ "Thời gian" }</th>
                            <th>{ "Trạng thái" }</th>
                            <th>{ "Lúc" }</th>
                        </tr>
                    </thead>
                    <tbody>
                        { for trace_rows.iter().take(20).map(|trace| {
                            let (status_text, tone) = trace_status(trace);
                            let model = if !trace.model.trim().is_empty() {
                                trace.model.clone()
                            } else if !trace.provider.trim().is_empty() {
                                trace.provider.clone()
                            } else {
                                "Không rõ model".to_string()
                            };
                            let err = humanize_error(&trace.error);
                            html! {
                                <tr key={trace.id.clone()}>
                                    <td>{ trace_step_label(Some(&trace.step)) }</td>
                                    <td>{ truncate_chars(&model, 36) }</td>
                                    <td class="ns-nowrap">{ trace_modality_label(Some(&trace.modality)) }</td>
                                    <td class="ns-num">{ format_duration_ms(Some(trace.duration_ms)) }</td>
                                    <td>
                                        <Chip tone={tone} dot={!trace.error.trim().is_empty()}>{ status_text }</Chip>
                                        { if !err.is_empty() {
                                            html! { <span class="ns-adv-err">{ err }</span> }
                                        } else { html! {} }}
                                    </td>
                                    <td class="ns-nowrap ns-adv-time">{ short_stamp(Some(&trace.created_at)) }</td>
                                </tr>
                            }
                        }) }
                    </tbody>
                </table>
            </div>
        }
    };

    html! {
        <div class="ns-adv">
            <p class="ns-adv-health">
                <Chip tone="muted">{ "Chỉ đọc · tự cập nhật mỗi 5 giây" }</Chip>
            </p>

            <div class="ns-adv-block">
                <div class="ns-grp-label">{ format!("Job đang chạy / chờ ({})", running.len()) }</div>
                { running_body }
            </div>

            <div class="ns-adv-block">
                <div class="ns-grp-label">{ format!("Job lỗi gần đây ({})", failed.len()) }</div>
                { failed_body }
            </div>

            <div class="ns-adv-block">
                <div class="ns-grp-label">{ format!("Việc chờ trợ lý ({pending_total})") }</div>
                { tasks_body }
            </div>

            <div class="ns-adv-block">
                <div class="ns-grp-label">{ "Lời gọi LLM gần đây" }</div>
                { picker }
                { trace_body }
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
    fn concatenates_deltas_and_humanises_events() {
        let events = vec![
            ev(1, "t1", "turn.started", json!({"user_text": "Xin chào"})),
            ev(2, "t1", "thought.delta", json!({"chunk": "Kế hoạch "})),
            ev(3, "t1", "thought.delta", json!({"chunk": "rõ"})),
            ev(4, "t1", "message.delta", json!({"chunk": "Xin "})),
            ev(5, "t1", "message.delta", json!({"chunk": "chào"})),
            ev(6, "t2", "message.delta", json!({"chunk": "Lượt sau"})),
            ev(
                7,
                "t2",
                "subagent.update",
                json!({"role": "acting_director", "status": "completed", "summary": "xong"}),
            ),
            ev(
                8,
                "t2",
                "tool.call",
                json!({"name": "save_script", "status": "completed"}),
            ),
            ev(
                9,
                "t2",
                "tool.update",
                json!({"status": "completed", "output_preview": "đã lưu"}),
            ),
            ev(10, "t2", "session.error", json!({"message": "Hết giờ"})),
        ];

        let (entries, pending) = build_chat_entries(&events);
        assert!(pending.is_none());
        assert_eq!(entries.len(), 8);
        assert_eq!(entries[0].role, ChatRole::User);
        assert_eq!(entries[0].text, "Xin chào");
        assert_eq!(entries[1].role, ChatRole::Thought);
        assert_eq!(entries[1].text, "Kế hoạch rõ");
        assert_eq!(entries[2].role, ChatRole::Assistant);
        assert_eq!(entries[2].text, "Xin chào");
        assert_eq!(entries[3].role, ChatRole::Assistant);
        assert_eq!(entries[3].text, "Lượt sau");
        assert_eq!(entries[4].role, ChatRole::Tool);
        assert!(entries[4].text.contains("Đạo diễn diễn xuất"));
        assert!(entries[4].text.contains("Hoàn tất"));
        assert!(entries[4].text.contains("xong"));
        assert!(entries[5].text.contains("Công cụ"));
        assert!(entries[5].text.contains("save script"));
        assert!(entries[6].text.contains("Công cụ cập nhật"));
        assert!(entries[6].text.contains("đã lưu"));
        assert_eq!(entries[7].role, ChatRole::System);
        assert_eq!(entries[7].text, "Lỗi trợ lý: Hết giờ");
        for entry in &entries {
            assert!(!entry.text.contains("Subagent"));
            assert!(!entry.text.contains("MCP/Tool"));
        }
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
                json!({"request_id": "r2", "title": "Delete", "kind": "fs"}),
            ),
        ];

        let (_entries, pending) = build_chat_entries(&events);
        let perm = pending.expect("should return unresolved request");
        assert_eq!(perm.request_id, "r2");
        assert_eq!(perm.title, "Delete");
        assert_eq!(perm.kind, "fs");
        assert_eq!(permission_kind_label("exec"), "Chạy lệnh");
        assert_eq!(permission_kind_label("fs"), "Sửa tệp");
        assert_eq!(permission_kind_label("something_unknown"), "Thao tác khác");
    }

    #[test]
    fn health_line_is_honest_for_every_state() {
        let (tone, text) = health_line(None, "mất kết nối");
        assert_eq!(tone, "ember");
        assert!(text.contains("Chưa cấu hình / không kết nối"));

        let (tone, _) = health_line(None, "");
        assert_eq!(tone, "muted");

        let (tone, text) = health_line(Some(&AcpHealth::default()), "");
        assert_eq!(tone, "ember");
        assert!(text.contains("Chưa cấu hình / không kết nối"));

        let ready = AcpHealth {
            agy_installed: true,
            agents_discovered: vec!["director".to_string(), "narrator".to_string()],
            active_sessions: 2,
            ..Default::default()
        };
        let (tone, text) = health_line(Some(&ready), "");
        assert_eq!(tone, "sage");
        assert!(text.contains("Sẵn sàng"));
        assert!(text.contains("2 agent"));
        assert!(text.contains("2 phiên"));
    }

    #[test]
    fn session_status_role_and_task_labels() {
        assert_eq!(session_status("active", true), ("Đang mở", "sage"));
        assert_eq!(session_status("active", false), ("Chưa kết nối", "muted"));
        assert_eq!(session_status("closed", false), ("Đã đóng", "muted"));
        assert_eq!(session_status("error", false), ("Lỗi", "ember"));
        assert_eq!(session_status("weird", true), ("Chưa rõ", "muted"));

        assert_eq!(role_label("narrator"), "Người kể chuyện");
        assert_eq!(role_label("acting-director"), "Đạo diễn diễn xuất");
        assert_eq!(role_label("acting_director"), "Đạo diễn diễn xuất");
        assert_eq!(role_label("channel_manager"), "Quản lý kênh");
        assert_eq!(role_label("bogus_role"), "Vai trò khác");

        assert_eq!(task_kind_label(Some("operator_feedback")), "Phản hồi người vận hành");
        assert_eq!(task_kind_label(Some("plan")), "Lập kế hoạch");
        assert_eq!(task_kind_label(Some("qc")), "Kiểm duyệt");
        assert_eq!(task_kind_label(Some("quality_review")), "Duyệt chất lượng");
        assert_eq!(task_kind_label(Some("package_release")), "Phát hành gói");
        assert_eq!(task_kind_label(None), "Việc khác");

        assert_eq!(trace_step_label(Some("write_script")), "Viết lời");
        assert_eq!(trace_step_label(Some("make_art_set")), "Tạo bộ ảnh");
        assert_eq!(trace_step_label(Some("make_edl")), "Lập EDL");
        assert_eq!(trace_step_label(Some("extract_episode_cast")), "Trích nhân vật");
        assert_eq!(trace_step_label(None), "chưa rõ bước");
    }

    #[test]
    fn parses_sse_frame_lines_and_dedupes_events() {
        let raw = "id: 3\nevent: message.delta\ndata: {\"seq\":3,\"session_id\":\"s1\",\"turn_id\":\"t1\",\"ts\":\"\",\"type\":\"message.delta\",\"payload\":{\"chunk\":\"hi\"}}\n\n";
        let frame = parse_sse_frame(raw).expect("valid frame");
        assert_eq!(frame.seq, 3);
        assert_eq!(frame.event_type, "message.delta");
        assert_eq!(frame.payload.get("chunk").and_then(Value::as_str), Some("hi"));

        assert!(parse_sse_frame("event: ping\n\n").is_none());
        assert!(parse_event_json("{ không phải JSON").is_none());

        let mut buf = Vec::new();
        assert!(push_unique_event(&mut buf, frame.clone()));
        assert!(!push_unique_event(&mut buf, frame));
        assert_eq!(buf.len(), 1);
    }

    fn parse_sse_frame(raw: &str) -> Option<AcpEvent> {
        let mut data = String::new();
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest.trim_start());
            }
        }
        if data.is_empty() {
            return None;
        }
        parse_event_json(&data)
    }

    #[test]
    fn truncates_and_humanises_errors() {
        assert_eq!(truncate_chars("abcdef", 4), "abc…");
        assert_eq!(truncate_chars("abc", 4), "abc");
        assert_eq!(truncate_chars("  abc  ", 4), "abc");
        assert_eq!(truncate_chars("abcdef", 0), "");
        assert_eq!(truncate_chars("Tiếng Việt rất dài", 6), "Tiếng…");

        assert_eq!(
            humanize_error("HTTP 402 insufficient credits"),
            "Hết credit nhà cung cấp"
        );
        assert_eq!(humanize_error("Request timed out"), "Hết thời gian chờ");
        assert_eq!(humanize_error("Provider error: boom"), "Lỗi nhà cung cấp");
        assert_eq!(
            humanize_error("PUBLIC_ERROR_UNUSUAL_ACTIVITY_TOO_MUCH_TRAFFIC"),
            "Google Flow tạm chặn tài khoản (thao tác bất thường)"
        );
        assert!(humanize_error("flow_quota_wait:video:1700000000").contains("Google Flow"));
        assert_eq!(humanize_error("   "), "");

        let long = "x".repeat(300);
        let out = humanize_error(&long);
        assert_eq!(out.chars().count(), 140);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn derives_running_turn_state() {
        let started = ev(1, "t1", "turn.started", json!({"user_text": "a"}));
        let done = ev(2, "t1", "turn.completed", json!({"stop_reason": "end_turn"}));
        assert!(!has_running_turn(&[]));
        assert!(has_running_turn(&[started.clone()]));
        assert!(!has_running_turn(&[started.clone(), done]));
        let second = ev(3, "t2", "turn.started", json!({"user_text": "b"}));
        assert!(has_running_turn(&[started.clone(), ev(2, "t1", "turn.completed", json!({})), second]));
        let err = ev(4, "t2", "session.error", json!({"message": "x"}));
        assert!(!has_running_turn(&[started, ev(2, "t1", "turn.completed", json!({})), ev(3, "t2", "turn.started", json!({})), err]));
    }

    #[test]
    fn formats_trace_and_job_fields() {
        assert_eq!(format_duration_ms(Some(999.0)), "999 ms");
        assert_eq!(format_duration_ms(Some(1000.0)), "1.00 s");
        assert_eq!(format_duration_ms(Some(1234.5)), "1.23 s");
        assert_eq!(format_duration_ms(None), "—");
        assert_eq!(format_duration_ms(Some(f64::NAN)), "—");

        assert_eq!(trace_modality_label(Some("text")), "Chữ");
        assert_eq!(trace_modality_label(Some("image")), "Ảnh");
        assert_eq!(trace_modality_label(None), "chưa rõ");

        let ok = LlmCallTrace::default();
        assert_eq!(trace_status(&ok), ("Thành công", "sage"));
        let bad = LlmCallTrace {
            error: "429 quota".to_string(),
            ..Default::default()
        };
        assert_eq!(trace_status(&bad), ("Lỗi", "ember"));

        assert_eq!(short_id("abcdefghij"), "abcdefgh");
        assert_eq!(short_id("abc"), "abc");

        let with_title = Job {
            episode_title: Some("Tập thử".to_string()),
            episode_id: Some("abcdefghij".to_string()),
            ..Default::default()
        };
        assert_eq!(job_episode_label(&with_title), "Tập thử");
        let with_id_only = Job {
            episode_id: Some("abcdefghij".to_string()),
            ..Default::default()
        };
        assert_eq!(job_episode_label(&with_id_only), "Tập abcdefgh");
        assert_eq!(job_episode_label(&Job::default()), "Không rõ tập");
    }
}
