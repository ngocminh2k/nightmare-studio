"use client";

import Link from "next/link";

import { useResource } from "../lib/api";
import { stamp } from "../lib/format";
import type { AnalyticsPayload } from "../lib/types";
import { DataTable } from "./ui/DataTable";
import { Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge } from "./ui/State";

/** Analytics (`/analytics`): live YouTube releases, 12h/24h/48h checkpoints, Retention feedback & Benchmarks. */
export function AnalyticsView() {
  const analytics = useResource<AnalyticsPayload>("analytics", { pollMs: 60_000 });
  const data = analytics.data;
  const published = data?.published_videos ?? [];
  const checkpoints = data?.checkpoints ?? [];
  const learnings = data?.learnings ?? [];
  const benchmarks = data?.benchmarks ?? [];
  const retentionFb = data?.retention?.feedback;

  return (
    <>
      <ErrorNote message={analytics.error} />

      <Panel className="block" ariaLabel="YouTube OAuth & Releases">
        <PanelHead eyebrow="Mr. Kane's Horror Stories" title={`Video trên YouTube (${published.length})`} level={2} />
        <div className="row wrap" style={{ gap: "0.75rem", marginBottom: "0.85rem" }}>
          <StateBadge tone={data?.youtube.configured ? "ok" : "warn"}>
            {data?.youtube.configured ? "YouTube OAuth + Analytics API: ĐÃ KẾT NỐI" : "Chưa cấu hình OAuth"}
          </StateBadge>
          <span className="muted">{checkpoints.length} checkpoint 12h/24h/48h · {learnings.length} bài học kênh</span>
        </div>
        {published.length ? (
          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill, minmax(340px, 1fr))", gap: "1rem" }}>
            {published.map((v) => (
              <div
                key={v.episode_id}
                style={{
                  border: "1px solid var(--line, rgba(255,255,255,0.12))",
                  borderRadius: "10px",
                  padding: "0.75rem",
                  display: "flex",
                  gap: "0.75rem",
                  alignItems: "center",
                }}
              >
                {v.thumbnail_url ? (
                  <img
                    src={v.thumbnail_url}
                    alt={v.title ?? v.episode_title}
                    style={{ width: "136px", aspectRatio: "16/9", objectFit: "cover", borderRadius: "6px" }}
                  />
                ) : null}
                <div style={{ flex: 1, minWidth: 0 }}>
                  <strong style={{ display: "block", marginBottom: "0.3rem" }}>{v.title ?? v.episode_title}</strong>
                  <div className="row wrap" style={{ gap: "0.45rem" }}>
                    <Link className="button" href={`/review?episode=${v.episode_id}`}>Hậu kiểm</Link>
                    {v.watch_url ? (
                      <a className="button primary" href={v.watch_url} target="_blank" rel="noreferrer">YouTube ↗</a>
                    ) : null}
                    {v.studio_url ? (
                      <a className="button" href={v.studio_url} target="_blank" rel="noreferrer">Studio ↗</a>
                    ) : null}
                  </div>
                </div>
              </div>
            ))}
          </div>
        ) : (
          <EmptyState title="Chưa có video nào đẩy lên YouTube" reason="Chưa có file youtube_publication.json." />
        )}
      </Panel>

      <div className="columns-2">
        <Panel className="block" ariaLabel="Checkpoints 12h/24h/48h">
          <PanelHead eyebrow="Channel Manager Watchdog" title={`Mốc 12h / 24h / 48h (${checkpoints.length})`} level={3} />
          {checkpoints.length ? (
            <DataTable
              caption="Checkpoint hậu kiểm"
              rows={checkpoints}
              rowKey={(row) => row.id}
              columns={[
                { key: "checkpoint_hours", label: "Mốc", render: (r) => `${r.checkpoint_hours}h` },
                { key: "video_id", label: "Video ID" },
                { key: "views", label: "Views", render: (r) => String(r.metrics?.views ?? "—") },
                { key: "health", label: "Chẩn đoán", render: (r) => r.diagnosis?.recommended_action ?? r.diagnosis?.health ?? "—" },
                { key: "captured_at", label: "Ghi lúc", render: (r) => stamp(r.captured_at) },
              ]}
              empty={<EmptyState title="Chưa có checkpoint" reason="Đang chờ mốc 12h đầu tiên." />}
            />
          ) : (
            <EmptyState
              title="Đang chờ mốc 12h đầu tiên"
              reason="Automation Watchdog (monitor_youtube_checkpoints.py) sẽ tự đổ dữ liệu ở mốc 12h, 24h và 48h sau khi Public."
            />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Retention Feedback">
          <PanelHead eyebrow="Retention -> Strategy (D-127)" title="Chỉ thị sửa kịch bản tự động" level={3} />
          {retentionFb?.content_directives?.length ? (
            <ul className="decision-list">
              {retentionFb.content_directives.map((dir, i) => (
                <li key={i}>
                  <div className="row">
                    <strong>{dir.target_role}</strong>
                    <StateBadge tone={dir.priority === "high" ? "warn" : "ok"}>{dir.priority}</StateBadge>
                  </div>
                  <p>{dir.instruction}</p>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState
              title="Chưa có điểm tụt Retention"
              reason={data?.retention?.detail ?? "YouTube Analytics cần ~24h sau khi Public để trả biểu đồ audienceWatchRatio."}
            />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Đối thủ benchmark">
          <PanelHead eyebrow="Benchmark Channels" title={`Đối thủ chuẩn ngách (${benchmarks.length})`} level={3} />
          <ul className="queue-list">
            {benchmarks.map((b) => (
              <li key={b.handle} style={{ flexDirection: "column", alignItems: "flex-start", gap: "0.2rem" }}>
                <strong>{b.handle}</strong>
                <span className="muted" style={{ fontSize: "0.86rem" }}>{b.focus}</span>
              </li>
            ))}
          </ul>
        </Panel>

        <Panel className="block" ariaLabel="Bài học kênh">
          <PanelHead eyebrow="Channel Learnings" title={`Bộ nhớ bài học (${learnings.length})`} level={3} />
          {learnings.length ? (
            <ul className="queue-list">
              {learnings.map((l) => (
                <li key={l.id} style={{ flexDirection: "column", alignItems: "flex-start", gap: "0.2rem" }}>
                  <div className="row">
                    <StateBadge tone="idle">{l.category}</StateBadge>
                    <span className="muted">{stamp(l.created_at)}</span>
                  </div>
                  <span>{l.lesson}</span>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState
              title="Bộ nhớ đang sẵn sàng"
              reason="Mỗi mốc 12h/24h/48h sẽ tự ghi bài học vào bảng channel_learnings cho tập tiếp theo."
            />
          )}
        </Panel>
      </div>
    </>
  );
}
