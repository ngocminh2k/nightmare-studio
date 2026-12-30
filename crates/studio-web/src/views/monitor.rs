use web_sys::HtmlSelectElement;
use yew::prelude::*;

use crate::api::{use_query_param, use_resource};
use crate::components::ui::data_table::{Align, Column, DataTable, Meter};
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::{
    EmptyState, ErrorNote, LevelBadge, StateBadge, StatusBadge, UnavailableBlock,
};
use crate::format::{clock_delay, label_for, label_for_job, short_stamp, stamp, Tone};
use crate::llm_trace::{
    format_duration, label_for_modality, label_for_trace_step, parse_trace_payload, trace_failed,
    trace_status_label, TracePayload,
};
use crate::sse::{use_event_stream, StreamStatus};
use crate::types::{AgentTasksPayload, ControlPayload, Job, LlmCallTrace, Unavailable};

#[derive(Properties, PartialEq)]
struct TracePayloadViewProps {
    label: AttrValue,
    payload: TracePayload,
}

#[function_component(TracePayloadView)]
fn trace_payload_view(props: &TracePayloadViewProps) -> Html {
    html! {
        <div class="stack">
            <p class="eyebrow">{ props.label.clone() }</p>
            { if !props.payload.text.is_empty() {
                html! { <pre class="evidence-json">{ &props.payload.text }</pre> }
            } else {
                html! {
                    <p class="muted" style="margin: 0">
                        { "Rỗng — không có payload cho phần này." }
                    </p>
                }
            }}
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct LlmTracePayloadProps {
    trace: LlmCallTrace,
}

#[function_component(LlmTracePayload)]
fn llm_trace_payload(props: &LlmTracePayloadProps) -> Html {
    let request = parse_trace_payload(Some(&props.trace.request_json));
    let response = parse_trace_payload(Some(&props.trace.response_json));
    let parsed = parse_trace_payload(Some(&props.trace.parsed_json));

    html! {
        <details style="max-width: 560px">
            <summary style="cursor: pointer" class="muted">
                { "Xem gửi gì / nhận về gì" }
            </summary>
            <div class="stack" style="margin-top: 8px">
                <TracePayloadView label="Payload gửi đi (request_json)" payload={request} />
                <TracePayloadView label="Payload nhận về (response_json)" payload={response} />
                <TracePayloadView label="Kết quả sau khi parse (parsed_json)" payload={parsed} />
            </div>
        </details>
    }
}

/// Monitor (`/monitor`): live stage, job, queue, failure, Mode C LLM traces, and agent-task view over SSE.
#[function_component(MonitorView)]
pub fn monitor_view() -> Html {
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

    let selected_id = if episode_id.is_empty() {
        None
    } else {
        Some((*episode_id).clone())
    };
    let stream = use_event_stream(selected_id.clone());
    let control = use_resource::<ControlPayload>(Some("control".to_string()), Some(5_000));
    let tasks = use_resource::<AgentTasksPayload>(Some("agent/tasks".to_string()), Some(5_000));
    let trace_path = selected_id
        .as_deref()
        .map(|id| format!("episodes/{id}/llm-calls"));
    let traces = use_resource::<Vec<LlmCallTrace>>(trace_path, Some(5_000));

    let episodes = control
        .data
        .as_ref()
        .map(|d| d.episodes.as_slice())
        .unwrap_or(&[]);
    let selected = episodes.iter().find(|ep| ep.id == *episode_id);
    let jobs: Vec<Job> = if episode_id.is_empty() {
        stream.jobs.clone()
    } else {
        stream
            .jobs
            .iter()
            .filter(|job| job.episode_id.as_deref() == Some(episode_id.as_str()))
            .cloned()
            .collect()
    };
    let running: Vec<&Job> = jobs.iter().filter(|j| j.status == "running").collect();
    let queued: Vec<&Job> = jobs.iter().filter(|j| j.status == "queued").collect();
    let failed: Vec<&Job> = jobs.iter().filter(|j| j.status == "failed").collect();

    let (stream_tone, stream_label) = match stream.status {
        StreamStatus::Open => (Tone::Ok, "SSE đang nhận sự kiện"),
        StreamStatus::Connecting => (Tone::Warn, "SSE đang kết nối"),
        StreamStatus::Unsupported => (Tone::Warn, "Trình duyệt không hỗ trợ SSE"),
        StreamStatus::Closed => (Tone::Bad, "SSE đã ngắt"),
    };

    let on_select_episode = {
        let episode_id = episode_id.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                episode_id.set(sel.value());
            }
        })
    };

    let on_clear_logs = {
        let clear = stream.clear_logs.clone();
        Callback::from(move |_: MouseEvent| clear.emit(()))
    };

    let trace_rows = traces.data.clone().unwrap_or_default();
    let trace_count = trace_rows.len();

    let trace_columns = vec![
        Column::<LlmCallTrace> {
            key: "step",
            label: "Bước",
            align: Align::Start,
            render: Callback::from(|trace: LlmCallTrace| {
                html! {
                    <div class="stack" style="gap: 2px">
                        <strong>{ label_for_trace_step(Some(&trace.step)) }</strong>
                        <small class="muted">{ &trace.step }</small>
                        <small class="muted">{ short_stamp(Some(&trace.created_at)) }</small>
                    </div>
                }
            }),
        },
        Column::<LlmCallTrace> {
            key: "model",
            label: "Model",
            align: Align::Start,
            render: Callback::from(|trace: LlmCallTrace| {
                html! {
                    <div class="stack" style="gap: 2px">
                        <span>{ &trace.model }</span>
                        <small class="muted">{ &trace.provider }</small>
                    </div>
                }
            }),
        },
        Column::<LlmCallTrace> {
            key: "modality",
            label: "Loại",
            align: Align::Start,
            render: Callback::from(|trace: LlmCallTrace| {
                html! { { label_for_modality(Some(&trace.modality)) } }
            }),
        },
        Column::<LlmCallTrace> {
            key: "duration_ms",
            label: "Thời gian",
            align: Align::End,
            render: Callback::from(|trace: LlmCallTrace| {
                html! { { format_duration(Some(trace.duration_ms)) } }
            }),
        },
        Column::<LlmCallTrace> {
            key: "status",
            label: "Trạng thái",
            align: Align::Start,
            render: Callback::from(|trace: LlmCallTrace| {
                let failed = trace_failed(&trace);
                html! {
                    <div class="stack" style="gap: 4px">
                        <StateBadge tone={if failed { Tone::Bad } else { Tone::Ok }}>
                            { trace_status_label(&trace) }
                        </StateBadge>
                        { if failed {
                            html! { <span class="job-error">{ &trace.error }</span> }
                        } else {
                            html! {}
                        }}
                    </div>
                }
            }),
        },
        Column::<LlmCallTrace> {
            key: "payload",
            label: "Payload",
            align: Align::Start,
            render: Callback::from(|trace: LlmCallTrace| {
                html! { <LlmTracePayload trace={trace} /> }
            }),
        },
    ];

    let job_columns = vec![
        Column::<Job> {
            key: "kind",
            label: "Job",
            align: Align::Start,
            render: Callback::from(|job: Job| html! { { label_for_job(Some(&job.kind)) } }),
        },
        Column::<Job> {
            key: "episode",
            label: "Tập",
            align: Align::Start,
            render: Callback::from(|job: Job| {
                html! {
                    { job.episode_title
                        .as_deref()
                        .or(job.episode_id.as_deref())
                        .unwrap_or("—") }
                }
            }),
        },
        Column::<Job> {
            key: "status",
            label: "Trạng thái",
            align: Align::Start,
            render: Callback::from(|job: Job| html! { <StatusBadge status={Some(job.status)} /> }),
        },
        Column::<Job> {
            key: "progress",
            label: "Tiến độ",
            align: Align::End,
            render: Callback::from(|job: Job| {
                html! { { format!("{}%", job.progress.unwrap_or(0.0).round() as i32) } }
            }),
        },
        Column::<Job> {
            key: "created_at",
            label: "Tạo",
            align: Align::Start,
            render: Callback::from(|job: Job| html! { { stamp(job.created_at.as_deref()) } }),
        },
        Column::<Job> {
            key: "error",
            label: "Lỗi",
            align: Align::Start,
            render: Callback::from(|job: Job| {
                match job.error.as_deref().filter(|s| !s.is_empty()) {
                    Some(err) => html! { <span class="job-error">{ err }</span> },
                    None => html! { { "—" } },
                }
            }),
        },
    ];

    let top_error = if !control.error.is_empty() {
        control.error.clone()
    } else {
        stream.error.clone()
    };

    let media_mode = control
        .data
        .as_ref()
        .and_then(|d| d.providers.get("media"))
        .and_then(|p| p.mode.as_deref())
        .unwrap_or("chưa rõ");
    let pending_total = tasks.data.as_ref().map(|t| t.pending_total).unwrap_or(0);
    let quota_block = Unavailable {
        state: "unavailable".to_string(),
        detail: Some(
            "Chưa có nguồn quota ảnh: Mode A cần quota Flow theo Google account, Mode B cần quota Antigravity theo agent. Không endpoint nào trả hai số này."
                .to_string(),
        ),
        ..Default::default()
    };
    let trace_ep_label = if episode_id.is_empty() {
        "{episode_id}".to_string()
    } else {
        (*episode_id).clone()
    };
    let logs_reversed: Vec<_> = stream.logs.iter().rev().cloned().collect();

    html! {
        <>
            <ErrorNote message={top_error} />

            <Panel class_name="block" aria_label="Chọn tập để theo dõi">
                <div class="monitor-head">
                    <div>
                        <p class="eyebrow">{ "Monitor realtime" }</p>
                        <h2>
                            { selected
                                .map(|ep| ep.title.as_str())
                                .unwrap_or("Tất cả tập đang có job") }
                        </h2>
                        <p class="muted">
                            { "Nguồn: " }
                            <code>{ "GET /api/events" }</code>
                            { " (bảng " }
                            <code>{ "job_events" }</code>
                            { " + " }
                            <code>{ "jobs" }</code>
                            { format!(
                                "), khung cuối {} · cập nhật tổng quan {}",
                                stream.frames,
                                clock_delay(Some(&control.loaded_at))
                            )}
                        </p>
                    </div>
                    <div class="monitor-controls">
                        <StateBadge tone={stream_tone}>{ stream_label }</StateBadge>
                        <label class="field inline">
                            <span>{ "Tập" }</span>
                            <select value={(*episode_id).clone()} onchange={on_select_episode}>
                                <option value="">{ "Tất cả" }</option>
                                { for episodes.iter().map(|ep| html! {
                                    <option key={ep.id.clone()} value={ep.id.clone()}>
                                        { format!("{} — {}", ep.title, label_for(Some(&ep.status))) }
                                    </option>
                                })}
                            </select>
                        </label>
                    </div>
                </div>
                { if let Some(ep) = selected {
                    html! {
                        <div class="monitor-meta">
                            <StatusBadge status={Some(ep.status.clone())} />
                            <span class="muted">{ format!("Giai đoạn hiện tại: {}", label_for(Some(&ep.status))) }</span>
                            <span class="muted">{ format!("Mode media: {media_mode}") }</span>
                            <span class="muted">{ format!("Scene: {}", ep.scene_count) }</span>
                            <span class="muted">{ format!("Job mở: {}", ep.open_jobs) }</span>
                            { if !ep.blocked_reason.is_empty() {
                                html! { <span class="job-error">{
                                    if crate::format::is_quota_wait_reason(&ep.blocked_reason) {
                                        crate::format::format_blocked_reason(&ep.blocked_reason)
                                    } else {
                                        format!("Bị chặn: {}", ep.blocked_reason)
                                    }
                                }</span> }
                            } else {
                                html! {}
                            }}
                        </div>
                    }
                } else {
                    html! {}
                }}
            </Panel>

            <div class="monitor-grid">
                <Panel class_name="block" aria_label="Job đang chạy">
                    <PanelHead eyebrow="Đang chạy" title={html! { { format!("{} job đang chạy", running.len()) } }} />
                    { if !running.is_empty() {
                        html! {
                            <ul class="stage-list">
                                { for running.into_iter().map(|job| html! {
                                    <li key={job.id.clone()}>
                                        <div class="row">
                                            <strong>{ label_for_job(Some(&job.kind)) }</strong>
                                            <StatusBadge status={Some(job.status.clone())} />
                                        </div>
                                        <Meter
                                            value={job.progress.unwrap_or(0.0)}
                                            label={format!("Tiến độ {}", label_for_job(Some(&job.kind)))}
                                        />
                                        <small class="muted">
                                            { format!(
                                                "{} · bắt đầu {} · giữ bởi {} · thử {} lần",
                                                job.episode_title.as_deref().or(job.episode_id.as_deref()).unwrap_or(""),
                                                stamp(job.started_at.as_deref()),
                                                job.claimed_by.as_deref().filter(|s| !s.is_empty()).unwrap_or("chưa ghi"),
                                                job.attempts.unwrap_or(0)
                                            )}
                                        </small>
                                        { if let Some(err) = job.error.as_deref().filter(|s| !s.is_empty()) {
                                            html! { <p class="job-error">{ err }</p> }
                                        } else {
                                            html! {}
                                        }}
                                    </li>
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Không có job nào đang chạy"
                                reason={Some("Luồng SSE hiện không có job ở trạng thái running.".to_string())}
                                next_step={Some("Bấm “Bắt đầu” ở Control để agent chạy tập mới.".to_string())}
                            />
                        }
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Hàng đợi">
                    <PanelHead eyebrow="Hàng đợi" title={html! { { format!("{} job chờ", queued.len()) } }} />
                    { if !queued.is_empty() {
                        html! {
                            <ul class="queue-list">
                                { for queued.into_iter().map(|job| html! {
                                    <li key={job.id.clone()}>
                                        <span>{ label_for_job(Some(&job.kind)) }</span>
                                        <span class="muted">
                                            { job.episode_title.as_deref().or(job.episode_id.as_deref()).unwrap_or("") }
                                        </span>
                                        <StatusBadge status={Some(job.status.clone())} />
                                    </li>
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Hàng đợi trống"
                                reason={Some("Không job nào ở trạng thái queued.".to_string())}
                            />
                        }
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Lỗi">
                    <PanelHead eyebrow="Lỗi" title={html! { { format!("{} job lỗi gần đây", failed.len()) } }} />
                    { if !failed.is_empty() {
                        html! {
                            <ul class="queue-list">
                                { for failed.into_iter().map(|job| html! {
                                    <li key={job.id.clone()}>
                                        <span>{ label_for_job(Some(&job.kind)) }</span>
                                        <span class="muted">
                                            { job.episode_title.as_deref().or(job.episode_id.as_deref()).unwrap_or("") }
                                        </span>
                                        <span class="job-error">
                                            { job.error.as_deref().filter(|s| !s.is_empty()).unwrap_or("không ghi nguyên nhân") }
                                        </span>
                                    </li>
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Không có job lỗi"
                                reason={Some("Không job nào ở trạng thái failed.".to_string())}
                            />
                        }
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Ngân sách">
                    <PanelHead eyebrow="Ngân sách" title={html! { "Hai dòng tách biệt" }} />
                    <div class="stack">
                        <UnavailableBlock
                            label="Credit Mode A (Google Flow)"
                            block={control.data.as_ref().and_then(|d| d.credit.clone())}
                            next_step={Some("Kiểm tra trạng thái & quota muse2api (:18610) qua studio API rồi hiển thị ở đây.".to_string())}
                        />
                        <UnavailableBlock
                            label="Quota ảnh (tách theo mode)"
                            block={Some(quota_block)}
                            next_step={Some("Thêm endpoint đọc quota ảnh theo mode; không gộp chung với credit.".to_string())}
                        />
                    </div>
                </Panel>

                <Panel class_name="block wide" aria_label="Khối agent">
                    <PanelHead
                        eyebrow="Agent"
                        title={html! { { format!("{pending_total} việc đang chờ agent") } }}
                        actions={html! {
                            <StateBadge tone={if pending_total > 0 { Tone::Warn } else { Tone::Idle }}>
                                { if pending_total > 0 { "có việc chờ" } else { "không có việc chờ" } }
                            </StateBadge>
                        }}
                    />
                    <p class="muted">
                        { tasks.data.as_ref().map(|t| t.detail.as_str()).unwrap_or("Chưa đọc được agent_tasks.") }
                    </p>
                    { if let Some(t) = tasks.data.as_ref().filter(|t| !t.roles.is_empty()) {
                        html! {
                            <ul class="role-list">
                                { for t.roles.iter().map(|role| {
                                    let count = t.by_role.get(role).copied().unwrap_or(0);
                                    html! {
                                        <li key={role.clone()}>
                                            <strong>{ role }</strong>
                                            <span class="muted">{ format!("{count} việc chờ") }</span>
                                        </li>
                                    }
                                })}
                            </ul>
                        }
                    } else {
                        html! {}
                    }}
                    <p class="caution">
                        { "Studio vẫn chạy tiếp khi agent ngoại tuyến: job đã xếp hàng không phụ thuộc agent, và màn này chỉ báo “có việc chờ” chứ không suy ra online/offline." }
                    </p>
                </Panel>
            </div>

            <Panel class_name="block" aria_label="LLM Trace Mode C">
                <PanelHead
                    eyebrow="Mode C"
                    title={html! { "LLM Trace — gửi gì cho LLM, nhận về gì" }}
                    actions={html! {
                        <StateBadge tone={if trace_count > 0 { Tone::Ok } else { Tone::Idle }}>
                            { if trace_count > 0 {
                                format!("{trace_count} lời gọi")
                            } else {
                                "chưa có lời gọi".to_string()
                            }}
                        </StateBadge>
                    }}
                />
                <p class="muted">
                    { "Nguồn: " }
                    <code>{ format!("GET /api/episodes/{trace_ep_label}/llm-calls") }</code>
                    { " (bảng " }
                    <code>{ "llm_call_traces" }</code>
                    { format!(") · mới nhất trước · cập nhật {}", clock_delay(Some(&traces.loaded_at))) }
                </p>
                <ErrorNote message={traces.error.clone()} />
                { if episode_id.is_empty() {
                    html! {
                        <EmptyState
                            title="Chọn một tập để xem trace"
                            reason={Some("Endpoint đọc trace theo episode_id, nên cần chọn tập ở thanh trên.".to_string())}
                            next_step={Some("Chọn tập trong ô “Tập” rồi trace sẽ tự tải.".to_string())}
                        />
                    }
                } else {
                    html! {
                        <DataTable<LlmCallTrace>
                            caption="Các lời gọi LLM của tập đang chọn"
                            rows={trace_rows}
                            row_key={Callback::from(|t: LlmCallTrace| t.id)}
                            page_size={20}
                            columns={trace_columns}
                            empty={html! {
                                <EmptyState
                                    title="Tập này chưa có lời gọi LLM nào"
                                    reason={Some("Bảng llm_call_traces chưa ghi dòng nào cho tập đang chọn.".to_string())}
                                    next_step={Some("Chạy Mode C (gemini) để mỗi bước ghi một trace.".to_string())}
                                />
                            }}
                        />
                    }
                }}
            </Panel>

            <Panel class_name="block" aria_label="Log agent">
                <PanelHead
                    eyebrow="Log"
                    title={html! { "Sự kiện job (live)" }}
                    actions={html! {
                        <button type="button" class="button" onclick={on_clear_logs}>
                            { "Xoá log" }
                        </button>
                    }}
                />
                { if !logs_reversed.is_empty() {
                    html! {
                        <ul class="log-list" aria-live="polite">
                            { for logs_reversed.into_iter().map(|entry| {
                                let key = format!("{}-{}", entry.id, entry.seq.unwrap_or_default());
                                let short_job: String = entry.job_id.chars().take(8).collect();
                                html! {
                                    <li key={key}>
                                        <time>{ short_stamp(Some(&entry.created_at)) }</time>
                                        <LevelBadge level={entry.level} />
                                        <span>{ entry.message }</span>
                                        <small class="muted">{ short_job }</small>
                                    </li>
                                }
                            })}
                        </ul>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Chưa có sự kiện nào trong phiên này"
                            reason={Some("Bảng job_events chưa trả về khung log mới kể từ khi kết nối.".to_string())}
                            next_step={Some("Chạy một job; mỗi bước của job ghi một dòng vào job_events.".to_string())}
                        />
                    }
                }}
            </Panel>

            <Panel class_name="block" aria_label="Toàn bộ job">
                <PanelHead eyebrow="Bảng jobs" title={html! { "Mọi job studio đã ghi" }} />
                <DataTable<Job>
                    caption="Toàn bộ job trong studio"
                    rows={jobs}
                    row_key={Callback::from(|j: Job| j.id)}
                    page_size={20}
                    columns={job_columns}
                    empty={html! {
                        <EmptyState
                            title="Chưa có job nào"
                            reason={Some("Luồng SSE chưa gửi khung jobs, hoặc bảng jobs trống.".to_string())}
                            next_step={Some("Chạy một job từ Control.".to_string())}
                        />
                    }}
                />
            </Panel>
        </>
    }
}
