"use client";

import Link from "next/link";
import { useState } from "react";

import { messageOf, request, useResource } from "../lib/api";
import { stamp } from "../lib/format";
import type { ScheduleItem, SchedulePayload } from "../lib/types";
import { Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge } from "./ui/State";

function formatVnSchedule(iso?: string | null): string {
  if (!iso) return "—";
  try {
    const dt = new Date(iso);
    if (Number.isNaN(dt.getTime())) return iso;
    return dt.toLocaleString("vi-VN", {
      timeZone: "Asia/Ho_Chi_Minh",
      hour: "2-digit",
      minute: "2-digit",
      day: "2-digit",
      month: "2-digit",
      year: "numeric",
    });
  } catch {
    return iso;
  }
}

/** Schedule (`/schedule`): empirical SEO evidence, A/B thumbnail selector, 1-click YouTube scheduling & live queue. */
export function ScheduleView() {
  const schedule = useResource<SchedulePayload>("schedule", { pollMs: 15_000 });
  const [busyId, setBusyId] = useState<string>("");
  const [seoBusy, setSeoBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [actionError, setActionError] = useState("");
  const [thumbChoice, setThumbChoice] = useState<Record<string, "a" | "b">>({});
  const [titleChoice, setTitleChoice] = useState<Record<string, "a" | "b">>({});

  const data = schedule.data;
  const readyItems: ScheduleItem[] = Array.isArray(data?.ready?.items) ? (data.ready.items as ScheduleItem[]) : [];
  const dueItems: ScheduleItem[] = Array.isArray(data?.due?.items) ? (data.due.items as ScheduleItem[]) : [];
  const publishedItems: ScheduleItem[] = data?.published?.items ?? [];
  const cadence = data?.cadence;
  const seo = data?.seo_evidence;

  async function handleRefreshSeo() {
    setSeoBusy(true);
    setActionError("");
    setNotice("");
    try {
      const res = await request<{ videos_analyzed: number; top_tags_count: number }>(
        "youtube/seo-evidence/refresh",
        { method: "POST" },
      );
      setNotice(`Đã cập nhật bằng chứng SEO từ ${res.videos_analyzed} video đối thủ (${res.top_tags_count} tags).`);
      await schedule.refresh();
    } catch (err) {
      setActionError(messageOf(err, "Không thể cập nhật bằng chứng SEO"));
    } finally {
      setSeoBusy(false);
    }
  }

  async function handlePrepare(episodeId: string, overwriteThumbs = false) {
    setBusyId(`prep:${episodeId}`);
    setActionError("");
    setNotice("");
    try {
      await request(`episodes/${episodeId}/youtube/prepare`, {
        method: "POST",
        body: JSON.stringify({
          schedule_vn_hour: cadence?.publish_hour_vn ?? 17,
          overwrite_thumbnails: overwriteThumbs,
        }),
      });
      setNotice("Đã sinh gói SEO có bằng chứng + phụ đề .srt + cặp Thumbnail A/B.");
      await schedule.refresh();
    } catch (err) {
      setActionError(messageOf(err, "Không thể tạo gói xuất bản YouTube"));
    } finally {
      setBusyId("");
    }
  }

  async function handlePublish(episodeId: string) {
    setBusyId(`pub:${episodeId}`);
    setActionError("");
    setNotice("");
    try {
      await request(`episodes/${episodeId}/youtube/publish`, {
        method: "POST",
        body: JSON.stringify({
          thumbnail_variant: thumbChoice[episodeId] ?? "a",
          title_variant: titleChoice[episodeId] ?? "a",
          privacy: "private",
          schedule_vn_hour: cadence?.publish_hour_vn ?? 17,
        }),
      });
      setNotice("Đã gửi lệnh upload & hẹn giờ 17:00 VN lên YouTube (đang chạy nền).");
      await schedule.refresh();
    } catch (err) {
      setActionError(messageOf(err, "Không thể đăng YouTube"));
    } finally {
      setBusyId("");
    }
  }

  return (
    <>
      <ErrorNote message={schedule.error || actionError} />
      {notice ? (
        <Panel className="block" ariaLabel="Thông báo">
          <div className="row wrap" style={{ gap: "0.5rem", alignItems: "center" }}>
            <StateBadge tone="ok">Thành công</StateBadge>
            <span>{notice}</span>
          </div>
        </Panel>
      ) : null}

      <Panel className="block" ariaLabel="Nhịp xuất bản & Bằng chứng SEO">
        <PanelHead eyebrow="Channel Manager Cadence" title="Lịch sản xuất, SEO bằng chứng & đăng tự động" level={2} />
        <div className="row wrap" style={{ gap: "0.75rem", alignItems: "center", justifyContent: "space-between" }}>
          <div className="row wrap" style={{ gap: "0.75rem", alignItems: "center" }}>
            <StateBadge tone={cadence?.enabled ? "ok" : "warn"}>
              {cadence?.enabled ? "Đang bật 1 tập / ngày" : "Tạm tắt"}
            </StateBadge>
            <strong>Giờ Public cố định: {String(cadence?.publish_hour_vn ?? 17).padStart(2, "0")}:00 GMT+7</strong>
            <StateBadge tone={seo?.available ? "ok" : "warn"}>
              {seo?.available
                ? `SEO bằng chứng: ${seo.videos_analyzed} video · ${seo.top_tags_count} tags`
                : "Chưa có bằng chứng SEO"}
            </StateBadge>
          </div>
          <button
            type="button"
            className="button"
            disabled={seoBusy}
            onClick={() => void handleRefreshSeo()}
          >
            {seoBusy ? "Đang quét YouTube..." : "Cập nhật bằng chứng SEO"}
          </button>
        </div>
        {data?.planned?.detail ? <p className="muted" style={{ marginTop: "0.5rem" }}>{data.planned.detail}</p> : null}
      </Panel>

      <Panel className="block" ariaLabel="Sẵn sàng đăng YouTube">
        <PanelHead
          eyebrow="Ready to Package & Publish"
          title={`Tập đã dựng xong — Chờ duyệt & Đăng YouTube (${readyItems.length})`}
          level={3}
        />
        {readyItems.length ? (
          <ul className="queue-list">
            {readyItems.map((item) => {
              const pkg = item.youtube_package;
              const selThumb = thumbChoice[item.id] ?? "a";
              const selTitle = titleChoice[item.id] ?? "a";
              const taskState = item.active_task?.state;
              const isPreparing = busyId === `prep:${item.id}`;
              const isUploading = busyId === `pub:${item.id}` || taskState === "running";
              const durMin = item.duration_seconds ? `${(item.duration_seconds / 60).toFixed(1)} phút` : "—";
              return (
                <li key={item.id} style={{ flexDirection: "column", alignItems: "stretch", gap: "0.65rem" }}>
                  <div className="row wrap" style={{ justifyContent: "space-between", gap: "0.5rem" }}>
                    <div>
                      <strong>{item.title}</strong>
                      <div className="muted" style={{ fontSize: "0.82rem", marginTop: "0.15rem" }}>
                        {durMin} · {item.size_mb ?? "—"} MB · {pkg?.tags?.length ?? 0} tags SEO
                        {item.subtitles_url ? " · có .srt" : ""}
                      </div>
                    </div>
                    <div className="row wrap" style={{ gap: "0.45rem" }}>
                      <button
                        type="button"
                        className="button"
                        disabled={isPreparing || isUploading}
                        onClick={() => void handlePrepare(item.id, Boolean(item.thumbnail_url))}
                      >
                        {isPreparing ? "Đang tạo gói..." : pkg ? "Tạo lại SEO + Thumb A/B" : "Tạo gói SEO + Thumb A/B"}
                      </button>
                      <button
                        type="button"
                        className="button primary"
                        disabled={isUploading || isPreparing || !pkg}
                        onClick={() => void handlePublish(item.id)}
                      >
                        {isUploading ? "Đang upload YouTube..." : "Lên lịch 17:00 VN & Đăng YouTube"}
                      </button>
                    </div>
                  </div>

                  {item.active_task?.error ? (
                    <div className="muted" style={{ color: "#f87171", fontSize: "0.85rem" }}>
                      Lỗi upload: {item.active_task.error}
                    </div>
                  ) : null}

                  {pkg ? (
                    <div className="row wrap" style={{ gap: "0.75rem", alignItems: "flex-start" }}>
                      <div style={{ flex: "1 1 260px", display: "grid", gap: "0.35rem" }}>
                        <label style={{ display: "flex", gap: "0.4rem", cursor: "pointer", fontSize: "0.88rem" }}>
                          <input
                            type="radio"
                            name={`title-${item.id}`}
                            checked={selTitle === "a"}
                            onChange={() => setTitleChoice((prev) => ({ ...prev, [item.id]: "a" }))}
                          />
                          <span><strong>Title A:</strong> {pkg.title_a}</span>
                        </label>
                        {pkg.title_b ? (
                          <label style={{ display: "flex", gap: "0.4rem", cursor: "pointer", fontSize: "0.88rem" }}>
                            <input
                              type="radio"
                              name={`title-${item.id}`}
                              checked={selTitle === "b"}
                              onChange={() => setTitleChoice((prev) => ({ ...prev, [item.id]: "b" }))}
                            />
                            <span><strong>Title B:</strong> {pkg.title_b}</span>
                          </label>
                        ) : null}
                      </div>

                      <div className="row wrap" style={{ gap: "0.6rem" }}>
                        {item.thumbnail_url ? (
                          <button
                            type="button"
                            onClick={() => setThumbChoice((prev) => ({ ...prev, [item.id]: "a" }))}
                            style={{
                              padding: "4px",
                              borderRadius: "8px",
                              border: selThumb === "a" ? "2px solid #ef4444" : "1px solid #334155",
                              background: "transparent",
                              cursor: "pointer",
                            }}
                          >
                            <img
                              src={item.thumbnail_url}
                              alt="Thumbnail A"
                              style={{ width: "160px", aspectRatio: "16/9", objectFit: "cover", borderRadius: "4px", display: "block" }}
                            />
                            <span className="muted" style={{ fontSize: "0.75rem" }}>Thumb A {selThumb === "a" ? "✓" : ""}</span>
                          </button>
                        ) : null}
                        {item.backup_thumbnail_url ? (
                          <button
                            type="button"
                            onClick={() => setThumbChoice((prev) => ({ ...prev, [item.id]: "b" }))}
                            style={{
                              padding: "4px",
                              borderRadius: "8px",
                              border: selThumb === "b" ? "2px solid #ef4444" : "1px solid #334155",
                              background: "transparent",
                              cursor: "pointer",
                            }}
                          >
                            <img
                              src={item.backup_thumbnail_url}
                              alt="Thumbnail B"
                              style={{ width: "160px", aspectRatio: "16/9", objectFit: "cover", borderRadius: "4px", display: "block" }}
                            />
                            <span className="muted" style={{ fontSize: "0.75rem" }}>Thumb B {selThumb === "b" ? "✓" : ""}</span>
                          </button>
                        ) : null}
                      </div>
                    </div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        ) : (
          <EmptyState
            title="Không còn tập nào chờ đăng"
            reason="Khi tập mới dựng xong master video, tập sẽ tự hiện ở đây để tạo gói SEO + duyệt Thumbnail A/B và bấm đăng 1 chạm."
          />
        )}
      </Panel>

      <div className="columns-2">
        <Panel className="block" ariaLabel="Đang xếp lịch">
          <PanelHead eyebrow="Scheduled Queue" title={`Chờ đến 17:00 VN (${dueItems.length})`} level={3} />
          {dueItems.length ? (
            <ul className="queue-list">
              {dueItems.map((item) => (
                <li key={item.id} style={{ flexDirection: "column", alignItems: "stretch", gap: "0.5rem" }}>
                  <div className="row" style={{ gap: "0.75rem", alignItems: "center" }}>
                    {item.thumbnail_url ? (
                      <img
                        src={item.thumbnail_url}
                        alt={item.title}
                        style={{ width: "136px", aspectRatio: "16/9", objectFit: "cover", borderRadius: "6px" }}
                      />
                    ) : null}
                    <div style={{ flex: 1 }}>
                      <strong>{item.title}</strong>
                      <div className="row wrap" style={{ gap: "0.45rem", marginTop: "0.3rem", alignItems: "center" }}>
                        <StateBadge tone="warn">Lên sóng: {formatVnSchedule(item.publish_at)}</StateBadge>
                        {item.youtube_video_id ? (
                          <span className="muted" style={{ fontSize: "0.8rem" }}><code>{item.youtube_video_id}</code></span>
                        ) : null}
                      </div>
                    </div>
                  </div>
                  <div className="row wrap" style={{ gap: "0.5rem" }}>
                    <Link className="button" href={`/review?episode=${item.id}`}>Xem chi tiết</Link>
                    {item.watch_url ? (
                      <a className="button primary" href={item.watch_url} target="_blank" rel="noreferrer">
                        Xem YouTube ↗
                      </a>
                    ) : null}
                    {item.studio_url ? (
                      <a className="button" href={item.studio_url} target="_blank" rel="noreferrer">
                        YouTube Studio ↗
                      </a>
                    ) : null}
                  </div>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState
              title="Chưa có video chờ hẹn giờ"
              reason="Bấm 'Lên lịch 17:00 VN & Đăng YouTube' ở danh sách trên để xếp lịch tự động."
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
