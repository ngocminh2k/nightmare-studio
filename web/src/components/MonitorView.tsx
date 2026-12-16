"use client";

import { useMemo, useState } from "react";

import { useQueryParam, useResource } from "../lib/api";
import { clockDelay, labelFor, labelForJob, shortStamp, stamp } from "../lib/format";
import type { AgentTasksPayload, ControlPayload, Job } from "../lib/types";
import { useEventStream } from "../lib/useEventStream";
import { DataTable, Meter } from "./ui/DataTable";
import { Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, LevelBadge, StateBadge, StatusBadge, UnavailableBlock } from "./ui/State";

/** Monitor (`/monitor`): live stage, job, queue, failure and agent-task view over SSE. */
export function MonitorView() {
  const initialEpisode = useQueryParam("episode");
  const [episodeId, setEpisodeId] = useState(initialEpisode);
  const stream = useEventStream({ episodeId: episodeId || null });
  const control = useResource<ControlPayload>("control", { pollMs: 5_000 });
  const tasks = useResource<AgentTasksPayload>("agent/tasks", { pollMs: 5_000 });

  const episodes = control.data?.episodes ?? [];
  const selected = episodes.find((episode) => episode.id === episodeId) ?? null;
  const allJobs = stream.jobs;
  const jobs = useMemo(
    () => (episodeId ? allJobs.filter((job) => job.episode_id === episodeId) : allJobs),
    [allJobs, episodeId],
  );
  const running = jobs.filter((job) => job.status === "running");
  const queued = jobs.filter((job) => job.status === "queued");
  const failed = jobs.filter((job) => job.status === "failed");
  const streamTone = stream.status === "open" ? "ok" : stream.status === "closed" ? "bad" : "warn";
  const streamLabel =
    stream.status === "open"
      ? "SSE đang nhận sự kiện"
      : stream.status === "connecting"
        ? "SSE đang kết nối"
        : stream.status === "unsupported"
          ? "Trình duyệt không hỗ trợ SSE"
          : "SSE đã ngắt";

  return (
    <>
      <ErrorNote message={control.error || stream.error} />

      <Panel className="block" ariaLabel="Chọn tập để theo dõi">
        <div className="monitor-head">
          <div>
            <p className="eyebrow">Monitor realtime</p>
            <h2>{selected ? selected.title : "Tất cả tập đang có job"}</h2>
            <p className="muted">
              Nguồn: <code>GET /api/events</code> (bảng <code>job_events</code> + <code>jobs</code>), khung
              cuối {stream.frames} · cập nhật tổng quan {clockDelay(control.loadedAt)}
            </p>
          </div>
          <div className="monitor-controls">
            <StateBadge tone={streamTone}>{streamLabel}</StateBadge>
            <label className="field inline">
              <span>Tập</span>
              <select value={episodeId} onChange={(event) => setEpisodeId(event.currentTarget.value)}>
                <option value="">Tất cả</option>
                {episodes.map((episode) => (
                  <option key={episode.id} value={episode.id}>
                    {episode.title} — {labelFor(episode.status)}
                  </option>
                ))}
              </select>
            </label>
          </div>
        </div>
        {selected ? (
          <div className="monitor-meta">
            <StatusBadge status={selected.status} />
            <span className="muted">Giai đoạn hiện tại: {labelFor(selected.status)}</span>
            <span className="muted">Mode media: {control.data?.providers.media?.mode ?? "chưa rõ"}</span>
            <span className="muted">Scene: {selected.scene_count}</span>
            <span className="muted">Job mở: {selected.open_jobs}</span>
            {selected.blocked_reason ? (
              <span className="job-error">Bị chặn: {selected.blocked_reason}</span>
            ) : null}
          </div>
        ) : null}
      </Panel>

      <div className="monitor-grid">
        <Panel className="block" ariaLabel="Job đang chạy">
          <PanelHead eyebrow="Đang chạy" title={`${running.length} job đang chạy`} />
          {running.length ? (
            <ul className="stage-list">
              {running.map((job) => (
                <li key={job.id}>
                  <div className="row">
                    <strong>{labelForJob(job.kind)}</strong>
                    <StatusBadge status={job.status} />
                  </div>
                  <Meter value={job.progress ?? 0} label={`Tiến độ ${labelForJob(job.kind)}`} />
                  <small className="muted">
                    {job.episode_title ?? job.episode_id} · bắt đầu {stamp(job.started_at)} · giữ bởi{" "}
                    {job.claimed_by || "chưa ghi"} · thử {job.attempts ?? 0} lần
                  </small>
                  {job.error ? <p className="job-error">{job.error}</p> : null}
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState
              title="Không có job nào đang chạy"
              reason="Luồng SSE hiện không có job ở trạng thái running."
              nextStep="Bấm “Bắt đầu” ở Control để agent chạy tập mới."
            />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Hàng đợi">
          <PanelHead eyebrow="Hàng đợi" title={`${queued.length} job chờ`} />
          {queued.length ? (
            <ul className="queue-list">
              {queued.map((job) => (
                <li key={job.id}>
                  <span>{labelForJob(job.kind)}</span>
                  <span className="muted">{job.episode_title ?? job.episode_id}</span>
                  <StatusBadge status={job.status} />
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState title="Hàng đợi trống" reason="Không job nào ở trạng thái queued." />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Lỗi">
          <PanelHead eyebrow="Lỗi" title={`${failed.length} job lỗi gần đây`} />
          {failed.length ? (
            <ul className="queue-list">
              {failed.map((job) => (
                <li key={job.id}>
                  <span>{labelForJob(job.kind)}</span>
                  <span className="muted">{job.episode_title ?? job.episode_id}</span>
                  <span className="job-error">{job.error || "không ghi nguyên nhân"}</span>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState title="Không có job lỗi" reason="Không job nào ở trạng thái failed." />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Ngân sách">
          <PanelHead eyebrow="Ngân sách" title="Hai dòng tách biệt" />
          <div className="stack">
            <UnavailableBlock
              label="Credit Mode A (Google Flow)"
              block={control.data?.credit}
              nextStep="Đọc credit từ flowkit (:8100) qua studio API rồi hiển thị ở đây."
            />
            <UnavailableBlock
              label="Quota ảnh (tách theo mode)"
              block={{
                state: "unavailable",
                detail:
                  "Chưa có nguồn quota ảnh: Mode A cần quota Flow theo Google account, Mode B cần quota "
                  + "Antigravity theo agent. Không endpoint nào trả hai số này.",
              }}
              nextStep="Thêm endpoint đọc quota ảnh theo mode; không gộp chung với credit."
            />
          </div>
        </Panel>

        <Panel className="block wide" ariaLabel="Khối agent">
          <PanelHead
            eyebrow="Agent"
            title={`${tasks.data?.pending_total ?? 0} việc đang chờ agent`}
            actions={
              <StateBadge tone={tasks.data?.pending_total ? "warn" : "idle"}>
                {tasks.data?.pending_total ? "có việc chờ" : "không có việc chờ"}
              </StateBadge>
            }
          />
          <p className="muted">{tasks.data?.detail ?? "Chưa đọc được agent_tasks."}</p>
          {tasks.data?.roles.length ? (
            <ul className="role-list">
              {tasks.data.roles.map((role) => (
                <li key={role}>
                  <strong>{role}</strong>
                  <span className="muted">{tasks.data?.by_role[role] ?? 0} việc chờ</span>
                </li>
              ))}
            </ul>
          ) : null}
          <p className="caution">
            Studio vẫn chạy tiếp khi agent ngoại tuyến: job đã xếp hàng không phụ thuộc agent, và màn này
            chỉ báo “có việc chờ” chứ không suy ra online/offline.
          </p>
        </Panel>
      </div>

      <Panel className="block" ariaLabel="Log agent">
        <PanelHead
          eyebrow="Log"
          title="Sự kiện job (live)"
          actions={
            <button className="button" onClick={stream.clearLogs}>
              Xoá log
            </button>
          }
        />
        {stream.logs.length ? (
          <ul className="log-list" aria-live="polite">
            {stream.logs
              .slice()
              .reverse()
              .map((entry) => (
                <li key={`${entry.id}-${entry.seq}`}>
                  <time>{shortStamp(entry.created_at)}</time>
                  <LevelBadge level={entry.level} />
                  <span>{entry.message}</span>
                  <small className="muted">{entry.job_id.slice(0, 8)}</small>
                </li>
              ))}
          </ul>
        ) : (
          <EmptyState
            title="Chưa có sự kiện nào trong phiên này"
            reason="Bảng job_events chưa trả về khung log mới kể từ khi kết nối."
            nextStep="Chạy một job; mỗi bước của job ghi một dòng vào job_events."
          />
        )}
      </Panel>

      <Panel className="block" ariaLabel="Toàn bộ job">
        <PanelHead eyebrow="Bảng jobs" title="Mọi job studio đã ghi" />
        <DataTable<Job>
          caption="Toàn bộ job trong studio"
          rows={jobs}
          rowKey={(job) => job.id}
          pageSize={20}
          columns={[
            { key: "kind", label: "Job", render: (job) => labelForJob(job.kind) },
            { key: "episode", label: "Tập", render: (job) => job.episode_title ?? job.episode_id ?? "—" },
            { key: "status", label: "Trạng thái", render: (job) => <StatusBadge status={job.status} /> },
            { key: "progress", label: "Tiến độ", render: (job) => `${job.progress ?? 0}%`, align: "end" },
            { key: "created_at", label: "Tạo", render: (job) => stamp(job.created_at) },
            {
              key: "error",
              label: "Lỗi",
              render: (job) => (job.error ? <span className="job-error">{job.error}</span> : "—"),
            },
          ]}
          empty={
            <EmptyState
              title="Chưa có job nào"
              reason="Luồng SSE chưa gửi khung jobs, hoặc bảng jobs trống."
              nextStep="Chạy một job từ Control."
            />
          }
        />
      </Panel>
    </>
  );
}
