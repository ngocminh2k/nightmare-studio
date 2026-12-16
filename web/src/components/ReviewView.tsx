"use client";

import { useEffect, useState } from "react";

import { messageOf, request, useQueryParam, useResource } from "../lib/api";
import { labelFor, stamp, toneForStatus } from "../lib/format";
import type { Decision, Episode, ReviewPayload } from "../lib/types";
import { DataTable, KeyValue } from "./ui/DataTable";
import { Field, Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge, StatusBadge } from "./ui/State";

type ReviewTab = "script" | "qc" | "feedback" | "details";

/** Review (`/review`): compact broadcast cockpit with tabbed lower workspace (zero scroll bloat). */
export function ReviewView() {
  const initialEpisode = useQueryParam("episode");
  const episodes = useResource<Episode[]>("episodes", { pollMs: 30_000 });
  const [episodeId, setEpisodeId] = useState("");
  const [activeTab, setActiveTab] = useState<ReviewTab>("script");
  const [copied, setCopied] = useState(false);
  const [note, setNote] = useState("");
  const [sending, setSending] = useState(false);
  const [sent, setSent] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    if (episodeId) return;
    const list = episodes.data ?? [];
    if (!list.length) return;
    setEpisodeId(initialEpisode && list.some((item) => item.id === initialEpisode) ? initialEpisode : list[0].id);
  }, [episodes.data, episodeId, initialEpisode]);

  const review = useResource<ReviewPayload>(episodeId ? `episodes/${episodeId}/review` : null, {
    pollMs: 30_000,
  });

  const submitFeedback = async () => {
    if (!episodeId || !note.trim()) return;
    setSending(true);
    setError("");
    setSent("");
    try {
      await request(`episodes/${episodeId}/review`, { method: "POST", body: JSON.stringify({ note }) });
      setSent("Đã ghi góp ý và xếp vào hàng đợi orchestrator.");
      setNote("");
      await review.refresh();
    } catch (reason) {
      setError(messageOf(reason, "Không gửi được góp ý"));
    } finally {
      setSending(false);
    }
  };

  const payload = review.data;
  const episode = payload?.episode;
  const verdict = payload?.verdict;
  const verdictIsEmpty = verdict?.state === "empty" || (verdict && verdict.overall === undefined);
  const scriptText = episode?.script_final || episode?.script_draft || "";
  const wordCount = scriptText.trim() ? scriptText.trim().split(/\s+/).length : 0;

  const copyScript = async () => {
    if (!scriptText) return;
    try {
      await navigator.clipboard.writeText(scriptText);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      setCopied(false);
    }
  };

  return (
    <>
      {/* 1. Compact Control Bar */}
      <Panel className="review-toolbar" ariaLabel="Chọn tập hậu kiểm">
        <label className="field inline">
          <span>Tập</span>
          <select value={episodeId} onChange={(event) => setEpisodeId(event.currentTarget.value)}>
            {(episodes.data ?? []).map((item) => (
              <option key={item.id} value={item.id}>
                {item.title} ({labelFor(item.status)})
              </option>
            ))}
          </select>
        </label>

        <div className="row wrap">
          {episode ? <StatusBadge status={episode.status} /> : null}
          {payload?.media?.duration_seconds ? (
            <StateBadge tone="ok">{(payload.media.duration_seconds / 60).toFixed(1)} phút</StateBadge>
          ) : null}
          {payload?.media?.size_mb ? <StateBadge tone="idle">{payload.media.size_mb} MB</StateBadge> : null}
          {payload?.media?.youtube?.watch_url ? (
            <a className="button primary" href={payload.media.youtube.watch_url} target="_blank" rel="noreferrer">
              Xem YouTube
            </a>
          ) : null}
          {payload?.media?.youtube?.studio_url ? (
            <a className="button" href={payload.media.youtube.studio_url} target="_blank" rel="noreferrer">
              YouTube Studio
            </a>
          ) : null}
        </div>
      </Panel>

      <ErrorNote message={episodes.error || review.error || error} />

      {!(episodes.data ?? []).length ? (
        <Panel className="block" ariaLabel="Chưa có tập">
          <EmptyState title="Chưa có tập nào trong studio.db" reason="Bảng episodes đang trống." />
        </Panel>
      ) : null}

      {episode && payload ? (
        <>
          {/* 2. Above-the-Fold Split Cockpit: Video (Left) + Thumbnails, QC & Acting (Right) */}
          <Panel className="block" ariaLabel="Bàn duyệt tổng quan">
            <div className="review-hero">
              <div>
                {payload.media?.master_video_url ? (
                  <video
                    controls
                    preload="metadata"
                    poster={payload.media.thumbnail_url ?? undefined}
                    src={payload.media.master_video_url}
                    style={{
                      width: "100%",
                      aspectRatio: "16/9",
                      borderRadius: "8px",
                      background: "#08090c",
                      border: "1px solid var(--line)",
                      display: "block",
                    }}
                  />
                ) : (
                  <EmptyState title="Chưa có video master" reason="Chưa có final_master_with_voiceover.mp4." />
                )}

                {payload.agent_tasks?.length ? (
                  <div className="agent-strip">
                    {payload.agent_tasks.map((t) => (
                      <StateBadge key={t.id} tone={t.status === "submitted" ? "ok" : "warn"}>
                        {t.role}: {t.status}
                      </StateBadge>
                    ))}
                  </div>
                ) : null}
              </div>

              <div className="stack">
                {/* Thumbnails & Channel Manager */}
                <div className="verdict">
                  <div className="row wrap" style={{ justifyContent: "space-between" }}>
                    <span className="eyebrow" style={{ margin: 0 }}>Channel Manager · Packaging</span>
                    {payload.packaging_review ? (
                      <StateBadge tone={payload.packaging_review.verdict === "approve" ? "ok" : "warn"}>
                        {payload.packaging_review.verdict.toUpperCase()} · {payload.packaging_review.score}/10
                      </StateBadge>
                    ) : null}
                  </div>
                  <div className="thumb-pair">
                    {payload.media?.thumbnail_url ? (
                      <figure>
                        <a href={payload.media.thumbnail_url} target="_blank" rel="noreferrer">
                          <img src={payload.media.thumbnail_url} alt="Thumbnail chính" />
                        </a>
                        <figcaption>Thumbnail chính (Live)</figcaption>
                      </figure>
                    ) : null}
                    {payload.media?.backup_thumbnail_url ? (
                      <figure>
                        <a href={payload.media.backup_thumbnail_url} target="_blank" rel="noreferrer">
                          <img src={payload.media.backup_thumbnail_url} alt="Thumbnail dự phòng B" />
                        </a>
                        <figcaption>Bản dự phòng B (12h A/B)</figcaption>
                      </figure>
                    ) : null}
                  </div>
                  {payload.packaging_review?.critique_notes ? (
                    <p className="muted" style={{ margin: 0, fontSize: "12px" }}>
                      {payload.packaging_review.critique_notes}
                    </p>
                  ) : null}
                </div>

                {/* QC Score & Acting Summary side-by-side */}
                <div className="verdict">
                  <div className="row wrap" style={{ justifyContent: "space-between" }}>
                    <span className="eyebrow" style={{ margin: 0 }}>QC &amp; Acting Director</span>
                    {!verdictIsEmpty ? (
                      <StateBadge tone={toneForStatus(verdict?.verdict)}>
                        {verdict?.overall}/10 · {labelFor(verdict?.verdict)}
                      </StateBadge>
                    ) : (
                      <StateBadge tone="idle">Chưa chấm QC</StateBadge>
                    )}
                  </div>
                  {!verdictIsEmpty ? (
                    <ul className="kv-list">
                      {Object.entries(verdict?.scores ?? {}).map(([dimension, score]) => (
                        <li key={dimension}>
                          <span className="muted">{dimension}</span>
                          <strong>{typeof score === "object" && score !== null ? JSON.stringify(score) : String(score)}</strong>
                        </li>
                      ))}
                    </ul>
                  ) : null}
                  {payload.acting_direction ? (
                    <div className="row wrap" style={{ gap: "5px", marginTop: "4px" }}>
                      {Object.entries(payload.acting_direction.rig_counts).map(([mode, count]) => (
                        <StateBadge key={mode} tone={mode === "uncanny_horror_rig" ? "warn" : "idle"}>
                          {mode}: {count}
                        </StateBadge>
                      ))}
                    </div>
                  ) : null}
                </div>
              </div>
            </div>
          </Panel>

          {/* 3. Tabbed Detail Workspace — Eliminates Endless Vertical Scrolling */}
          <Panel className="block" ariaLabel="Chi tiết tập theo thẻ">
            <div className="workspace-tabs" role="tablist">
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "script"}
                className={`workspace-tab ${activeTab === "script" ? "active" : ""}`}
                onClick={() => setActiveTab("script")}
              >
                Kịch bản đầy đủ ({wordCount.toLocaleString("vi-VN")} từ)
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "qc"}
                className={`workspace-tab ${activeTab === "qc" ? "active" : ""}`}
                onClick={() => setActiveTab("qc")}
              >
                Khung hình QC ({payload.media?.qc_frames?.length ?? 0})
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "feedback"}
                className={`workspace-tab ${activeTab === "feedback" ? "active" : ""}`}
                onClick={() => setActiveTab("feedback")}
              >
                Góp ý &amp; Quyết định ({payload.decisions.length + payload.reviews.length})
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "details"}
                className={`workspace-tab ${activeTab === "details" ? "active" : ""}`}
                onClick={() => setActiveTab("details")}
              >
                Thông số &amp; Nhật ký
              </button>
            </div>

            {activeTab === "script" ? (
              <div className="stack">
                <div className="row wrap" style={{ justifyContent: "space-between" }}>
                  <div className="row wrap">
                    <strong>{episode.title}</strong>
                    <span className="muted">
                      · {payload.media?.scene_count || (episode.storyboard ?? []).length} scene · {wordCount.toLocaleString("vi-VN")} từ
                    </span>
                  </div>
                  {scriptText ? (
                    <button type="button" className="button" onClick={() => void copyScript()}>
                      {copied ? "Đã chép kịch bản" : "Chép toàn bộ kịch bản"}
                    </button>
                  ) : null}
                </div>
                <div className="script-reader-box">
                  <pre className="script-prose">
                    {scriptText || "Chưa có kịch bản trong studio.db cho tập này."}
                  </pre>
                </div>
              </div>
            ) : null}

            {activeTab === "qc" ? (
              payload.media?.qc_frames?.length ? (
                <div className="qc-grid">
                  {payload.media.qc_frames.map((src) => {
                    const fileName = src.split("/").pop() ?? "frame.png";
                    return (
                      <a key={src} className="qc-card" href={src} target="_blank" rel="noreferrer">
                        <img src={src} alt={fileName} loading="lazy" />
                        <span>{fileName}</span>
                      </a>
                    );
                  })}
                </div>
              ) : (
                <EmptyState title="Chưa có ảnh QC" reason="Thư mục qc_frames của tập này đang trống." />
              )
            ) : null}

            {activeTab === "feedback" ? (
              <div className="columns-2">
                <div className="stack">
                  <Field label="Gửi góp ý cho Orchestrator">
                    <textarea
                      value={note}
                      maxLength={4000}
                      onChange={(event) => setNote(event.currentTarget.value)}
                      placeholder="Ví dụ: đoạn mở đầu tập này cần cắt gọn hơn, đẩy cao nhịp ở scene 15."
                    />
                  </Field>
                  <div className="action-row">
                    <button
                      type="button"
                      className="button primary"
                      onClick={() => void submitFeedback()}
                      disabled={sending || !note.trim()}
                    >
                      {sending ? "Đang gửi…" : "Gửi góp ý"}
                    </button>
                    {sent ? <span className="notice">{sent}</span> : null}
                  </div>
                  <DataTable
                    caption="Lịch sử góp ý"
                    rows={payload.reviews}
                    rowKey={(row) => row.id}
                    columns={[
                      { key: "gate", label: "Mục" },
                      { key: "decision", label: "Trạng thái", render: (row) => labelFor(row.decision) },
                      { key: "note", label: "Nội dung" },
                      { key: "created_at", label: "Lúc", render: (row) => stamp(row.created_at) },
                    ]}
                    empty={<EmptyState title="Chưa có góp ý" reason="Chưa có dòng nào trong bảng reviews." />}
                  />
                </div>

                <div className="stack">
                  <PanelHead eyebrow="Agent Decisions" title={`${payload.decisions.length} quyết định`} level={3} />
                  {payload.decisions.length ? (
                    <ul className="decision-list">
                      {payload.decisions.map((decision: Decision) => (
                        <li key={decision.id}>
                          <div className="row" style={{ justifyContent: "space-between" }}>
                            <strong>{decision.decision_type}</strong>
                            <StateBadge tone={decision.evidence_strength === "strong" ? "ok" : "idle"}>
                              {decision.evidence_strength}
                            </StateBadge>
                          </div>
                          <p>{decision.rationale}</p>
                        </li>
                      ))}
                    </ul>
                  ) : (
                    <EmptyState title="Chưa có quyết định riêng" reason="Bảng agent_decisions chưa có dòng nào cho tập này." />
                  )}
                </div>
              </div>
            ) : null}

            {activeTab === "details" ? (
              <div className="stack">
                <KeyValue
                  items={[
                    { label: "Episode ID", value: <code>{episode.id}</code> },
                    { label: "Trạng thái", value: <StatusBadge status={episode.status} /> },
                    { label: "Số scene", value: `${payload.media?.scene_count || (episode.storyboard ?? []).length}` },
                    { label: "Đường dẫn output", value: <code>{episode.output_path || "chưa có"}</code> },
                    { label: "Nguồn truyện", value: episode.source_url || "thủ công" },
                    { label: "Cập nhật", value: stamp(episode.updated_at) },
                  ]}
                />
                {verdict?.evidence?.length ? (
                  <div>
                    <p className="eyebrow">Bằng chứng QC</p>
                    <ul className="evidence-list">
                      {verdict.evidence.map((line, index) => (
                        <li key={index}>{typeof line === "string" ? line : JSON.stringify(line)}</li>
                      ))}
                    </ul>
                  </div>
                ) : null}
                <DataTable
                  caption="Nhật ký hoạt động gần nhất"
                  rows={payload.activity}
                  rowKey={(row) => row.id}
                  columns={[
                    { key: "created_at", label: "Thời điểm", render: (row) => stamp(row.created_at) },
                    { key: "level", label: "Mức" },
                    { key: "message", label: "Nội dung" },
                  ]}
                  empty={<EmptyState title="Chưa có nhật ký" reason="Không có dòng activity cho tập này." />}
                />
              </div>
            ) : null}
          </Panel>
        </>
      ) : null}
    </>
  );
}
