"use client";

import { FormEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  AcpEvent,
  AcpHealth,
  AcpSession,
  ApprovalPolicy,
  computeModeBSteps,
  deriveSubagentStatuses,
  EpisodeBatch,
  ModeBOverview,
  SUBAGENT_ROLES,
} from "../lib/acp";
import { apiPath, messageOf, request, useResource } from "../lib/api";
import type { ControlPayload } from "../lib/types";
import { Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge, StatusBadge } from "./ui/State";

type LeftTab = "overview" | "cast_acting" | "art_set" | "specs_jobs" | "qc_pack";

type ChatEntry = {
  id: string;
  role: "user" | "orchestrator" | "tool" | "thought" | "system";
  text: string;
  meta?: string;
};

type PendingPermission = {
  request_id: string;
  title: string;
  kind: string;
  options: Array<{ optionId?: string; id?: string; name?: string; kind?: string }>;
};

function buildChatEntries(events: AcpEvent[]): { entries: ChatEntry[]; pendingPermission: PendingPermission | null } {
  const entries: ChatEntry[] = [];
  const resolvedPerms = new Set<string>();
  let latestPending: PendingPermission | null = null;

  for (const ev of events) {
    if (ev.type === "permission.resolved") {
      resolvedPerms.add(String(ev.payload.request_id ?? ""));
    }
  }

  for (const ev of events) {
    if (ev.type === "turn.started") {
      entries.push({ id: `ev_${ev.seq}`, role: "user", text: String(ev.payload.user_text ?? "") });
    } else if (ev.type === "message.delta") {
      const chunk = String(ev.payload.chunk ?? "");
      const prev = entries[entries.length - 1];
      if (prev && prev.role === "orchestrator" && prev.meta === ev.turn_id) {
        entries[entries.length - 1] = { ...prev, text: prev.text + chunk };
      } else {
        entries.push({ id: `ev_${ev.seq}`, role: "orchestrator", text: chunk, meta: ev.turn_id });
      }
    } else if (ev.type === "thought.delta") {
      const chunk = String(ev.payload.chunk ?? "");
      const prev = entries[entries.length - 1];
      if (prev && prev.role === "thought" && prev.meta === ev.turn_id) {
        entries[entries.length - 1] = { ...prev, text: prev.text + chunk };
      } else {
        entries.push({ id: `ev_${ev.seq}`, role: "thought", text: chunk, meta: ev.turn_id });
      }
    } else if (ev.type === "subagent.update") {
      entries.push({
        id: `ev_${ev.seq}`,
        role: "tool",
        text: `Subagent [${String(ev.payload.role ?? "subagent")}] — ${String(ev.payload.summary ?? ev.payload.status ?? "running")}`,
        meta: String(ev.payload.status ?? ""),
      });
    } else if (ev.type === "tool.call") {
      entries.push({
        id: `ev_${ev.seq}`,
        role: "tool",
        text: `MCP/Tool: ${String(ev.payload.name ?? "tool")}`,
        meta: String(ev.payload.status ?? ""),
      });
    } else if (ev.type === "session.error") {
      entries.push({
        id: `ev_${ev.seq}`,
        role: "system",
        text: `Lỗi ACP: ${String(ev.payload.message ?? "unknown error")}`,
      });
    } else if (ev.type === "permission.requested") {
      const reqId = String(ev.payload.request_id ?? "");
      if (reqId && !resolvedPerms.has(reqId)) {
        latestPending = {
          request_id: reqId,
          title: String(ev.payload.title ?? "Yêu cầu phê duyệt"),
          kind: String(ev.payload.kind ?? "other"),
          options: Array.isArray(ev.payload.options)
            ? (ev.payload.options as PendingPermission["options"])
            : [],
        };
      }
    }
  }
  return { entries, pendingPermission: latestPending };
}

/** Mode B v2 Split-View Workspace (`/studio`): single Orchestrator ACP chat + live studio artifacts. */
export function StudioView() {
  const control = useResource<ControlPayload>("control", { pollMs: 6_000 });
  const acpHealth = useResource<AcpHealth>("acp/health", { pollMs: 15_000 });
  const batches = useResource<{ batches: EpisodeBatch[] }>("batches", { pollMs: 10_000 });

  const episodes = useMemo(() => control.data?.episodes ?? [], [control.data?.episodes]);
  const [episodeId, setEpisodeId] = useState<string>("");
  const [leftTab, setLeftTab] = useState<LeftTab>("overview");
  const [approvalPolicy, setApprovalPolicy] = useState<ApprovalPolicy>("trusted_studio");

  const effectiveEpisodeId = useMemo(() => {
    if (episodeId && episodes.some((e) => e.id === episodeId)) return episodeId;
    const modeB = episodes.find((e) => e.production_mode === "code");
    return modeB?.id ?? episodes[0]?.id ?? "";
  }, [episodeId, episodes]);

  const overview = useResource<ModeBOverview>(
    effectiveEpisodeId ? `episodes/${effectiveEpisodeId}/mode-b-overview` : null,
    { pollMs: 4_000 },
  );

  const [session, setSession] = useState<AcpSession | null>(null);
  const [events, setEvents] = useState<AcpEvent[]>([]);
  const [promptText, setPromptText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const streamRef = useRef<EventSource | null>(null);
  const chatBottomRef = useRef<HTMLDivElement | null>(null);

  const disconnectStream = useCallback(() => {
    if (streamRef.current) {
      streamRef.current.close();
      streamRef.current = null;
    }
  }, []);

  const connectStream = useCallback(
    (sessionId: string) => {
      disconnectStream();
      if (typeof EventSource === "undefined") return;
      const es = new EventSource(apiPath(`acp/sessions/${sessionId}/events`));
      const onEvent = (evt: MessageEvent) => {
        try {
          const parsed = JSON.parse(evt.data) as AcpEvent;
          setEvents((prev) => (prev.some((e) => e.seq === parsed.seq) ? prev : [...prev, parsed]));
          if (parsed.type === "turn.completed" || parsed.type === "session.error" || parsed.type === "session.closed") {
            setBusy(false);
            void overview.refresh();
            void control.refresh();
            void batches.refresh();
          }
        } catch {
          // ignore malformed SSE frames
        }
      };
      const eventTypes = [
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
      for (const t of eventTypes) es.addEventListener(t, onEvent as EventListener);
      streamRef.current = es;
    },
    [batches, control, disconnectStream, overview],
  );

  useEffect(() => () => disconnectStream(), [disconnectStream]);

  useEffect(() => {
    chatBottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [events.length]);

  const ensureSession = useCallback(async (): Promise<AcpSession> => {
    if (session && session.live && session.status !== "closed") return session;
    const selectedEp = episodes.find((e) => e.id === effectiveEpisodeId);
    const created = await request<{ session: AcpSession }>("acp/sessions", {
      method: "POST",
      body: JSON.stringify({
        project_id: selectedEp?.project_id ?? null,
        episode_id: effectiveEpisodeId || null,
        title: selectedEp ? `Orchestrator — ${selectedEp.title}` : "Orchestrator — Mode B v2",
        approval_policy: approvalPolicy,
      }),
    });
    setSession(created.session);
    setEvents([]);
    connectStream(created.session.id);
    return created.session;
  }, [approvalPolicy, connectStream, effectiveEpisodeId, episodes, session]);

  const sendMessage = useCallback(
    async (text: string) => {
      const cleaned = text.trim();
      if (!cleaned) return;
      setError("");
      setBusy(true);
      try {
        const active = await ensureSession();
        await request(`acp/sessions/${active.id}/prompt`, {
          method: "POST",
          body: JSON.stringify({ text: cleaned, include_context: true }),
        });
        setPromptText("");
      } catch (reason) {
        setError(messageOf(reason, "Không gửi được lệnh tới Orchestrator (agy acp)"));
        setBusy(false);
      }
    },
    [ensureSession],
  );

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    void sendMessage(promptText);
  };

  const replyPermission = async (requestId: string, decision: "allow_once" | "allow_session" | "deny") => {
    if (!session) return;
    try {
      await request(`acp/sessions/${session.id}/permission`, {
        method: "POST",
        body: JSON.stringify({ request_id: requestId, decision }),
      });
    } catch (reason) {
      setError(messageOf(reason, "Không gửi được phản hồi permission"));
    }
  };

  const cancelTurn = async () => {
    if (!session) return;
    try {
      await request(`acp/sessions/${session.id}/cancel`, { method: "POST" });
      setBusy(false);
    } catch (reason) {
      setError(messageOf(reason, "Không thể hủy lượt đang chạy"));
    }
  };

  const closeSession = async () => {
    if (!session) return;
    disconnectStream();
    try {
      await request(`acp/sessions/${session.id}`, { method: "DELETE" });
    } catch {
      // ignore close error
    }
    setSession(null);
    setBusy(false);
  };

  const steps = useMemo(() => computeModeBSteps(overview.data), [overview.data]);
  const subagentStatuses = useMemo(() => deriveSubagentStatuses(events), [events]);
  const { entries, pendingPermission } = useMemo(() => buildChatEntries(events), [events]);

  return (
    <div className="studio-page">
      <ErrorNote message={error || control.error || acpHealth.error} />

      <div className="studio-topbar">
        <div className="studio-topbar-group">
          <label htmlFor="studio-ep-select" className="muted">
            Tập đang xem:
          </label>
          <select
            id="studio-ep-select"
            value={effectiveEpisodeId}
            onChange={(e) => setEpisodeId(e.target.value)}
          >
            {episodes.length === 0 ? <option value="">(Chưa có tập — giao Orchestrator tạo mới)</option> : null}
            {episodes.map((ep) => (
              <option key={ep.id} value={ep.id}>
                {ep.title} [{ep.production_mode ?? "flow"}] · {ep.status}
              </option>
            ))}
          </select>
        </div>

        <div className="studio-topbar-group">
          <label htmlFor="studio-policy-select" className="muted">
            Quyền agy:
          </label>
          <select
            id="studio-policy-select"
            value={approvalPolicy}
            onChange={(e) => setApprovalPolicy(e.target.value as ApprovalPolicy)}
            disabled={Boolean(session?.live)}
            title="Cấu hình 1 lần — Trusted Studio tự duyệt toàn bộ MCP nightmare-studio, subagent và templates/mode_b"
          >
            <option value="trusted_studio">Trusted Studio (không hỏi lặt vặt)</option>
            <option value="full_auto">Full Auto (chạy xuyên suốt)</option>
            <option value="strict">Strict (hỏi duyệt mọi tool)</option>
          </select>

          <StateBadge tone={acpHealth.data?.agy_installed ? "ok" : "bad"}>
            {acpHealth.data?.agy_installed
              ? `agy sẵn sàng (${acpHealth.data.agents_discovered.length} agents)`
              : "Chưa thấy agy CLI"}
          </StateBadge>
          {session?.live ? (
            <button type="button" className="btn-ghost" onClick={() => void closeSession()}>
              Đóng phiên
            </button>
          ) : null}
        </div>
      </div>

      <div className="studio-split">
        {/* LEFT PANEL: Mode B v2 12-Step Progress & Live Post-Check Artifacts */}
        <Panel className="studio-left" ariaLabel="Tiến trình và artifact Mode B">
          <PanelHead
            title={overview.data?.episode.title ?? "Mode B — Agent Runtime (Hậu kiểm & Tiến độ)"}
            actions={
              overview.data ? (
                <StatusBadge status={overview.data.episode.status} />
              ) : (
                <span className="muted">Chọn hoặc giao Orchestrator tạo tập mới</span>
              )
            }
          />

          <div className="studio-stepper" role="list" aria-label="12 bước Mode B v2">
            {steps.map((step, idx) => (
              <div
                key={step.label}
                role="listitem"
                className={`step-pill ${step.done ? "is-done" : step.active ? "is-active" : ""}`}
              >
                <span className="step-idx">{idx + 1}</span>
                <span>{step.label}</span>
              </div>
            ))}
          </div>

          <div className="studio-tabs" role="tablist">
            {(
              [
                ["overview", "Tổng quan & Batch"],
                ["cast_acting", `Cast (${overview.data?.cast.length ?? 0}) & Acting`],
                ["art_set", `Art Set (${overview.data?.assets.length ?? 0})`],
                ["specs_jobs", `Specs (${overview.data?.specs_count ?? 0}) & Jobs`],
                ["qc_pack", "QC & Packaging"],
              ] as Array<[LeftTab, string]>
            ).map(([key, label]) => (
              <button
                key={key}
                type="button"
                role="tab"
                aria-selected={leftTab === key}
                className={`studio-tab ${leftTab === key ? "is-selected" : ""}`}
                onClick={() => setLeftTab(key)}
              >
                {label}
              </button>
            ))}
          </div>

          <div className="studio-left-body">
            {leftTab === "overview" ? (
              <div className="studio-stack">
                {overview.data ? (
                  <div className="studio-metrics">
                    <div className="metric-card">
                      <span className="muted">Scenes</span>
                      <strong>{overview.data.episode.scene_count}</strong>
                    </div>
                    <div className="metric-card">
                      <span className="muted">Assets</span>
                      <strong>{overview.data.assets.length}</strong>
                    </div>
                    <div className="metric-card">
                      <span className="muted">Specs</span>
                      <strong>{overview.data.specs_count}</strong>
                    </div>
                    <div className="metric-card">
                      <span className="muted">Clips MP4</span>
                      <strong>{overview.data.episode.clips_ready}</strong>
                    </div>
                  </div>
                ) : (
                  <EmptyState
                    title="Chưa có tập Mode B được chọn"
                    reason="Bấm nút Giao 1 tập hoặc Tạo Batch 10 tập ở khung Orchestrator bên phải."
                  />
                )}

                {(batches.data?.batches?.length ?? 0) > 0 ? (
                  <div className="studio-subblock">
                    <h3>Hàng đợi Batch nhiều tập</h3>
                    {batches.data?.batches.map((b) => (
                      <div key={b.id} className="studio-row-card">
                        <div>
                          <strong>{b.name}</strong>
                          <div className="muted">
                            {b.episode_ids.length} tập · mode={b.production_mode} · {b.series_mode}
                          </div>
                        </div>
                        <button
                          type="button"
                          className="btn-ghost"
                          onClick={() =>
                            void sendMessage(
                              `Kiểm tra tiến độ batch ${b.id} qua get_batch_progress và tiếp tục sản xuất tập kế tiếp.`,
                            )
                          }
                        >
                          Tiếp tục batch
                        </button>
                      </div>
                    ))}
                  </div>
                ) : null}
              </div>
            ) : null}

            {leftTab === "cast_acting" ? (
              <div className="studio-stack">
                <h3>Episode Cast ({overview.data?.cast.length ?? 0})</h3>
                {(overview.data?.cast.length ?? 0) === 0 ? (
                  <p className="muted">Director chưa nộp episode cast.</p>
                ) : (
                  overview.data?.cast.map((c) => (
                    <div key={c.name} className="studio-row-card">
                      <div>
                        <strong>{c.name}</strong>{" "}
                        <span className="muted">
                          [{c.role ?? "character"}] {c.reused_from_roster ? "· Roster cố định" : "· Mới"}
                        </span>
                        {c.aliases?.length ? <div className="muted">Aliases: {c.aliases.join(", ")}</div> : null}
                      </div>
                    </div>
                  ))
                )}

                <h3>Acting Direction ({overview.data?.acting.scenes?.length ?? 0} scenes)</h3>
                {(overview.data?.acting.scenes?.length ?? 0) === 0 ? (
                  <p className="muted">Acting Director chưa nộp kế hoạch rig/chuyển động.</p>
                ) : (
                  overview.data?.acting.scenes?.slice(0, 20).map((row, idx) => (
                    <div key={idx} className="studio-row-card">
                      <div>
                        <strong>Scene #{String(row.scene_number ?? idx + 1)}</strong> ·{" "}
                        <code>{String(row.rig_mode ?? "none")}</code> ({String(row.subject_type ?? "human")})
                        {row.required_action_asset ? (
                          <div className="muted">Đạo cụ: {String(row.required_action_asset)}</div>
                        ) : null}
                      </div>
                    </div>
                  ))
                )}
              </div>
            ) : null}

            {leftTab === "art_set" ? (
              <div className="art-grid">
                {(overview.data?.assets.length ?? 0) === 0 ? (
                  <EmptyState
                    title="Chưa có Art Set"
                    reason="Artist sẽ gọi get_art_set_plan, tái dùng ảnh thư viện và nộp PNG RGBA qua MCP."
                  />
                ) : (
                  overview.data?.assets.map((asset) => {
                    const meta = asset.metadata ?? {};
                    const isLibrary = meta.source === "library" || Boolean(meta.library_path);
                    return (
                      <div key={asset.id} className="art-card">
                        <div className="art-checker">
                          <span className="muted">{asset.kind}</span>
                        </div>
                        <div className="art-meta">
                          <strong>{asset.label}</strong>
                          <span className="muted">{isLibrary ? "Thư viện tái dùng" : "Mới sinh"}</span>
                        </div>
                      </div>
                    );
                  })
                )}
              </div>
            ) : null}

            {leftTab === "specs_jobs" ? (
              <div className="studio-stack">
                <h3>Jobs Studio ({overview.data?.jobs.length ?? 0})</h3>
                {(overview.data?.jobs.length ?? 0) === 0 ? (
                  <p className="muted">Chưa có job cơ học (render/audio/assemble).</p>
                ) : (
                  overview.data?.jobs.map((job) => (
                    <div key={job.id} className="studio-row-card">
                      <div>
                        <strong>{job.kind}</strong> · <code>{job.status}</code>
                        {job.error ? <div className="error-text">{job.error}</div> : null}
                      </div>
                    </div>
                  ))
                )}
                <h3>Scene Specs ({overview.data?.specs_count ?? 0})</h3>
                {overview.data?.specs_sample.map((s) => (
                  <div key={s.scene_number} className="studio-row-card">
                    <span>
                      Scene #{s.scene_number} → <code>{s.template || "comic_scene_v2.html"}</code>
                    </span>
                  </div>
                ))}
              </div>
            ) : null}

            {leftTab === "qc_pack" ? (
              <div className="studio-stack">
                <h3>QC Verdict</h3>
                {overview.data?.qc_verdict ? (
                  <div className="studio-row-card">
                    <div>
                      <strong>Verdict: {overview.data.qc_verdict.verdict}</strong> · Điểm:{" "}
                      {overview.data.qc_verdict.overall ?? "—"}
                    </div>
                  </div>
                ) : (
                  <p className="muted">QC Agent chưa chấm tập này.</p>
                )}

                <h3>Packaging & Lịch đăng</h3>
                {overview.data?.package ? (
                  <div className="studio-row-card">
                    <div>
                      <strong>{overview.data.package.title || "(chưa có tiêu đề)"}</strong>
                      <div className="muted">
                        Trạng thái: {overview.data.package.publish_status}
                        {overview.data.package.scheduled_for ? ` · Lịch: ${overview.data.package.scheduled_for}` : ""}
                      </div>
                    </div>
                  </div>
                ) : (
                  <p className="muted">Channel Manager & Publisher chưa đóng gói tập này.</p>
                )}
              </div>
            ) : null}
          </div>
        </Panel>

        {/* RIGHT PANEL: Single Orchestrator ACP Chat + Subagent Status Strip */}
        <Panel className="studio-right" ariaLabel="Orchestrator ACP Chat">
          <PanelHead
            title="Agent Runtime · Orchestrator (1 cửa vào duy nhất)"
            actions={
              <StateBadge tone={busy ? "warn" : session?.live ? "ok" : "idle"}>
                {busy ? "Đang điều phối..." : session?.live ? "Đã kết nối agy acp" : "Sẵn sàng khởi động"}
              </StateBadge>
            }
          />

          <div className="subagent-strip" aria-label="Tiến độ 7 subagent trong agy">
            {SUBAGENT_ROLES.map((role) => {
              const st = subagentStatuses[role.id] ?? "idle";
              return (
                <span key={role.id} className={`subagent-chip is-${st}`}>
                  {role.label}
                </span>
              );
            })}
          </div>

          <div className="studio-quick-actions">
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                void sendMessage(
                  "Sản xuất 1 tập Mode B (Agent Runtime) hoàn chỉnh theo quy trình Mode C: tự chọn chủ đề, narrator (beats + script) → director (storyboard + cast) → acting-director (acting + sfx_plan) → narrator (story_tts_markup) → artist (art_set Nano Banana 3 + templates + specs) → Studio (Story TTS + HyperFrames + SFX/BGM assemble) → qc → channel-manager + artist (SEO + Thumbnail A/B) → publisher.",
                )
              }
            >
              ▶ Giao 1 tập Agent Runtime
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                void sendMessage(
                  "Tạo batch 10 tập Mode B (Agent Runtime) bằng create_episode_batch (series_mode='serialized'), rồi xử lý tuần tự từng tập qua các subagent Antigravity và tái dùng tối đa Art Set từ thư viện.",
                )
              }
            >
              ▶ Tạo Batch 10 tập
            </button>
          </div>

          <div className="acp-stream" aria-live="polite">
            {entries.length === 0 ? (
              <EmptyState
                title="Chỉ cần giao việc cho Orchestrator"
                reason="Orchestrator sẽ tự gọi 7 subagent chuyên môn trong agy và nộp toàn bộ sản phẩm qua MCP :8200. Kết quả tự hiện ở bảng bên trái."
              />
            ) : (
              entries.map((entry) =>
                entry.role === "thought" ? (
                  <details key={entry.id} className="acp-thought">
                    <summary>Suy nghĩ Orchestrator</summary>
                    <pre>{entry.text}</pre>
                  </details>
                ) : (
                  <div key={entry.id} className={`acp-msg is-${entry.role}`}>
                    <div className="acp-msg-role">
                      {entry.role === "user"
                        ? "Bạn"
                        : entry.role === "orchestrator"
                          ? "Orchestrator"
                          : entry.role === "tool"
                            ? "Hoạt động"
                            : "Hệ thống"}
                    </div>
                    <div className="acp-msg-text">{entry.text}</div>
                  </div>
                ),
              )
            )}
            <div ref={chatBottomRef} />
          </div>

          {pendingPermission ? (
            <div className="acp-permission-box" role="alert">
              <strong>Cần bạn xác nhận thao tác ngoài whitelist:</strong>
              <div>
                {pendingPermission.title} (<code>{pendingPermission.kind}</code>)
              </div>
              <div className="acp-permission-actions">
                <button type="button" onClick={() => void replyPermission(pendingPermission.request_id, "allow_once")}>
                  Cho phép lần này
                </button>
                <button
                  type="button"
                  onClick={() => void replyPermission(pendingPermission.request_id, "allow_session")}
                >
                  Cho phép cả phiên
                </button>
                <button
                  type="button"
                  className="btn-danger"
                  onClick={() => void replyPermission(pendingPermission.request_id, "deny")}
                >
                  Từ chối
                </button>
              </div>
            </div>
          ) : null}

          <form className="acp-composer" onSubmit={onSubmit}>
            <textarea
              rows={2}
              value={promptText}
              onChange={(e) => setPromptText(e.target.value)}
              placeholder="Giao việc cho Orchestrator (vd: 'Tạo 10 tập Mode B về căn hầm cũ' hoặc 'Sửa lại thumbnail tập này')..."
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  void sendMessage(promptText);
                }
              }}
            />
            <div className="acp-composer-actions">
              {busy ? (
                <button type="button" className="btn-danger" onClick={() => void cancelTurn()}>
                  Dừng
                </button>
              ) : null}
              <button type="submit" disabled={busy || !promptText.trim()}>
                Gửi
              </button>
            </div>
          </form>
        </Panel>
      </div>
    </div>
  );
}
