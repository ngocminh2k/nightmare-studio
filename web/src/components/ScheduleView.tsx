"use client";

import Link from "next/link";

import { useResource } from "../lib/api";
import { stamp } from "../lib/format";
import type { ScheduleItem, SchedulePayload } from "../lib/types";
import { Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge } from "./ui/State";

/** Schedule (`/schedule`): live daily 17:00 VN cadence + queued & published YouTube episodes. */
export function ScheduleView() {
  const schedule = useResource<SchedulePayload>("schedule", { pollMs: 30_000 });
  const data = schedule.data;
  const dueItems: ScheduleItem[] = Array.isArray(data?.due?.items) ? (data.due.items as ScheduleItem[]) : [];
  const publishedItems: ScheduleItem[] = data?.published?.items ?? [];
  const cadence = data?.cadence;

  return (
    <>
      <ErrorNote message={schedule.error} />

      <Panel className="block" ariaLabel="Nhịp xuất bản">
        <PanelHead eyebrow="Channel Manager Cadence" title="Lịch sản xuất & đăng tự động" level={2} />
        <div className="row wrap" style={{ gap: "0.75rem", alignItems: "center" }}>
          <StateBadge tone={cadence?.enabled ? "ok" : "warn"}>
            {cadence?.enabled ? "Đang bật 1 tập / ngày" : "Tạm tắt"}
          </StateBadge>
          <strong>Giờ Public cố định: {String(cadence?.publish_hour_vn ?? 17).padStart(2, "0")}:00 GMT+7 (10:00 UTC)</strong>
          <span className="muted">· Cron sản xuất đề xuất: <code>{cadence?.production_cron_local ?? "0 9 * * *"}</code></span>
        </div>
        {data?.planned?.detail ? <p className="muted" style={{ marginTop: "0.5rem" }}>{data.planned.detail}</p> : null}
      </Panel>

      <div className="columns-2">
        <Panel className="block" ariaLabel="Đang xếp lịch">
          <PanelHead eyebrow="Scheduled Queue" title={`Chờ đến 17:00 VN (${dueItems.length})`} level={3} />
          {dueItems.length ? (
            <ul className="queue-list">
              {dueItems.map((item) => (
                <li key={item.id} style={{ flexDirection: "column", alignItems: "flex-start", gap: "0.35rem" }}>
                  <strong>{item.title}</strong>
                  <div className="row wrap" style={{ gap: "0.5rem" }}>
                    <StateBadge tone="warn">Hẹn đăng: {item.publish_at}</StateBadge>
                    {item.studio_url ? (
                      <a className="button" href={item.studio_url} target="_blank" rel="noreferrer">
                        Studio ↗
                      </a>
                    ) : null}
                  </div>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState
              title="Chưa có video chờ hẹn giờ"
              reason="Tập tiếp theo sẽ tự xếp vào slot 17:00 VN trống kế tiếp qua --schedule-vn-hour 17."
            />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Đã phát hành">
          <PanelHead eyebrow="Published on YouTube" title={`Đã lên kênh (${publishedItems.length})`} level={3} />
          {publishedItems.length ? (
            <ul className="queue-list">
              {publishedItems.map((item) => (
                <li key={item.id} style={{ flexDirection: "column", alignItems: "stretch", gap: "0.5rem" }}>
                  <div className="row" style={{ gap: "0.75rem", alignItems: "center" }}>
                    {item.thumbnail_url ? (
                      <img
                        src={item.thumbnail_url}
                        alt={item.title}
                        style={{ width: "120px", aspectRatio: "16/9", objectFit: "cover", borderRadius: "6px" }}
                      />
                    ) : null}
                    <div style={{ flex: 1 }}>
                      <strong>{item.title}</strong>
                      <div className="muted" style={{ fontSize: "0.82rem", marginTop: "0.2rem" }}>
                        ID: <code>{item.youtube_video_id ?? "—"}</code> · {stamp(item.updated_at)}
                      </div>
                    </div>
                  </div>
                  <div className="row wrap" style={{ gap: "0.5rem" }}>
                    <Link className="button" href={`/review?episode=${item.id}`}>Xem chi tiết</Link>
                    {item.watch_url ? (
                      <a className="button primary" href={item.watch_url} target="_blank" rel="noreferrer">Xem YouTube ↗</a>
                    ) : null}
                    {item.studio_url ? (
                      <a className="button" href={item.studio_url} target="_blank" rel="noreferrer">YouTube Studio ↗</a>
                    ) : null}
                  </div>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState title="Chưa có tập đã đăng" reason="Upload một tập lên YouTube để hiện danh sách tại đây." />
          )}
        </Panel>
      </div>
    </>
  );
}
